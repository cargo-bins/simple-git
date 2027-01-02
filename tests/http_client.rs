use std::{
    error::Error,
    fmt, fs,
    future::{self, Future},
    io,
    io::{Cursor, Write},
    iter,
    path::{Path, PathBuf},
    pin::Pin,
    process::{Command, Stdio},
    sync::{mpsc, Arc, LazyLock, Mutex},
    task::{Context, Poll},
    thread,
    time::Duration,
};

use http::{
    header::{AUTHORIZATION, CONTENT_TYPE},
    HeaderMap, StatusCode,
};
use simple_git::{
    GitReference, GitUrl, HttpBody, HttpClient, HttpResponse, HttpResponseFuture, Repository,
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    runtime::Runtime,
    time::{sleep, Sleep},
};

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

/// Answers for the repository at `dir` like a git server would, without any
/// network.
struct Server {
    dir: PathBuf,
    /// Where the first request is redirected to.
    redirect: Option<&'static str>,
    /// The status of each response.
    status: StatusCode,
    /// Answer with a 401 without this header.
    authorization: Option<&'static str>,
    /// Redirect the second request, which is a POST, instead.
    redirect_post: bool,
    /// The url and headers of each request.
    requests: Mutex<Vec<(String, HeaderMap)>>,
}

impl HttpClient for Server {
    fn send(
        self: Arc<Self>,
        url: String,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> HttpResponseFuture {
        Box::pin(future::ready(self.answer(url, headers, body)))
    }
}

impl Server {
    fn answer(
        &self,
        mut url: String,
        headers: HeaderMap,
        request_body: Option<Vec<u8>>,
    ) -> io::Result<HttpResponse> {
        let mut requests = self.requests.lock().unwrap();
        requests.push((url.clone(), headers.clone()));

        let protocol = headers["git-protocol"].to_str().unwrap();
        let mut command = Command::new("git");
        command
            .args(["upload-pack", "--stateless-rpc"])
            .env("GIT_PROTOCOL", protocol)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let (kind, mut body) = if url.ends_with("/info/refs?service=git-upload-pack") {
            assert!(request_body.is_none());
            if let (Some(base), 1, false) = (self.redirect, requests.len(), self.redirect_post) {
                url = format!("{base}/info/refs?service=git-upload-pack");
            }
            command.arg("--http-backend-info-refs");
            (
                "advertisement",
                b"001e# service=git-upload-pack\n0000".to_vec(),
            )
        } else {
            assert!(url.ends_with("/git-upload-pack"), "{url}");
            if let (Some(base), 2, true) = (self.redirect, requests.len(), self.redirect_post) {
                url = format!("{base}/git-upload-pack");
            }
            ("result", Vec::new())
        };

        let mut child = command.arg(&self.dir).spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&request_body.unwrap_or_default())?;
        drop(stdin);
        body.extend(child.wait_with_output()?.stdout);

        let authorized = self
            .authorization
            .is_none_or(|value| headers.get(AUTHORIZATION).is_some_and(|v| v == value));
        let mut response = response(url, kind, Box::pin(Cursor::new(body)));
        response.status = if authorized {
            self.status
        } else {
            StatusCode::UNAUTHORIZED
        };
        Ok(response)
    }
}

fn response(url: String, kind: &str, body: HttpBody) -> HttpResponse {
    let content_type = format!("application/x-git-upload-pack-{kind}");
    HttpResponse {
        url,
        status: StatusCode::OK,
        headers: HeaderMap::from_iter([(CONTENT_TYPE, content_type.parse().unwrap())]),
        body,
    }
}

fn git(dir: &Path, args: &[&str]) {
    assert!(Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
}

fn server(redirect: Option<&'static str>) -> (tempfile::TempDir, Arc<Server>) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    fs::write(dir.path().join("file"), "content").unwrap();
    git(dir.path(), &["add", "file"]);
    git(dir.path(), &["commit", "-q", "-m", "commit"]);
    git(dir.path(), &["tag", "v1"]);
    let server = Server {
        dir: dir.path().join(".git"),
        redirect,
        status: StatusCode::OK,
        authorization: None,
        redirect_post: false,
        requests: Mutex::default(),
    };
    (dir, Arc::new(server))
}

const URL: &str = "https://git.invalid/repo";

fn url() -> GitUrl {
    URL.parse().unwrap()
}

#[test]
fn clones_with_the_client() {
    let _guard = RUNTIME.enter();
    for reference in [GitReference::DefaultBranch, GitReference::Tag("v1")] {
        let (_upstream, server) = server(None);
        let dest = tempfile::tempdir().unwrap();
        Repository::builder()
            .http_client(server.clone())
            .shallow_clone_reference(url(), dest.path(), reference)
            .unwrap();
        assert_eq!(
            fs::read_to_string(dest.path().join("file")).unwrap(),
            "content"
        );
        for (url, _) in &*server.requests.lock().unwrap() {
            assert!(url.starts_with(URL), "{url}");
        }
    }
}

#[test]
fn fetches_with_the_client() {
    let _guard = RUNTIME.enter();
    let (_upstream, server) = server(None);
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    for received_pack in [true, false] {
        assert_eq!(repo.fetch_head(url(), true, None).unwrap(), received_pack);
    }
}

#[test]
fn keeps_extra_headers_of_the_git_config() {
    let _guard = RUNTIME.enter();
    let (_upstream, server) = server(None);
    let dir = tempfile::tempdir().unwrap();
    Repository::init(dir.path()).unwrap();
    git(dir.path(), &["config", "http.extraHeader", "X-Test: 1"]);
    for (url, header) in [(URL, "X-Url: 1"), ("https://other.invalid", "X-Other: 1")] {
        let key = format!("http.{url}.extraHeader");
        git(dir.path(), &["config", &key, header]);
    }
    Repository::builder()
        .http_client(server.clone())
        .open(dir.path())
        .unwrap()
        .fetch_head(url(), true, None)
        .unwrap();
    for (_, headers) in &*server.requests.lock().unwrap() {
        assert_eq!(headers["x-test"], "1");
        assert_eq!(headers["x-url"], "1");
        assert!(!headers.contains_key("x-other"));
    }
}

#[test]
fn sends_the_password_of_the_url() {
    let _guard = RUNTIME.enter();
    let (_upstream, server) = server(None);
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    let url = "https://user:pass@git.invalid/repo".parse().unwrap();
    repo.fetch_head(url, true, None).unwrap();
    for (url, headers) in &*server.requests.lock().unwrap() {
        assert!(url.starts_with(URL), "{url}");
        assert_eq!(headers[AUTHORIZATION], "Basic dXNlcjpwYXNz");
        assert!(headers[AUTHORIZATION].is_sensitive());
    }
}

#[test]
fn asks_the_credential_helper_after_a_401() {
    let _guard = RUNTIME.enter();
    // The credentials are for where it moved to.
    for redirect in [None, Some("https://moved.invalid/new")] {
        let (_upstream, mut server) = server(redirect);
        Arc::get_mut(&mut server).unwrap().authorization = Some("Basic dXNlcjpwYXNz");
        let dir = tempfile::tempdir().unwrap();
        Repository::init(dir.path()).unwrap();
        let helper = "!f() { cat >/dev/null; test $1 = get && echo username=user && echo password=pass; }; f";
        git(dir.path(), &["config", "credential.helper", helper]);
        Repository::builder()
            .http_client(server.clone())
            .open(dir.path())
            .unwrap()
            .fetch_head(url(), true, None)
            .unwrap();
        let requests = server.requests.lock().unwrap();
        assert!(!requests[0].1.contains_key(AUTHORIZATION));
        for (url, headers) in &requests[1..] {
            assert!(url.starts_with(redirect.unwrap_or(URL)), "{url}");
            assert_eq!(headers[AUTHORIZATION], "Basic dXNlcjpwYXNz");
        }
    }
}

#[test]
fn drops_the_password_of_a_redirect() {
    let _guard = RUNTIME.enter();
    let (_upstream, server) = server(Some("https://user:pass@moved.invalid/a%20%2Fb"));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    repo.fetch_head(url(), true, None).unwrap();
    for (url, _) in &server.requests.lock().unwrap()[1..] {
        assert_eq!(url, "https://moved.invalid/a%20%2Fb/git-upload-pack");
    }
}

#[test]
fn follows_a_redirect_of_the_repository() {
    let _guard = RUNTIME.enter();
    let (_upstream, server) = server(Some("https://moved.invalid/new"));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    let url = "https://user:pass@git.invalid/repo".parse().unwrap();
    repo.fetch_head(url, true, None).unwrap();
    let requests = server.requests.lock().unwrap();
    assert!(requests.len() > 1);
    for (url, headers) in &requests[1..] {
        assert_eq!(url, "https://moved.invalid/new/git-upload-pack");
        // Not for another host.
        assert!(!headers.contains_key(AUTHORIZATION));
    }
}

#[test]
fn refuses_a_redirect_to_http() {
    let _guard = RUNTIME.enter();
    let (_upstream, server) = server(Some("http://user:pass@git.invalid/repo"));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    let err = repo.fetch_head(url(), true, None).unwrap_err();
    let err = format!("{err:?}");
    assert!(err.ends_with("to http://git.invalid)"), "{err}");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

/// The client may spell the same url in another way, which isn't a redirect.
#[test]
fn keeps_the_password_for_the_same_host() {
    let _guard = RUNTIME.enter();
    let (_upstream, server) = server(Some(URL));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    let url = "https://user:pass@git.invalid:443/repo".parse().unwrap();
    repo.fetch_head(url, true, None).unwrap();
    let requests = server.requests.lock().unwrap();
    assert!(requests.len() > 1);
    for (_, headers) in &*requests {
        assert_eq!(headers[AUTHORIZATION], "Basic dXNlcjpwYXNz");
    }
}

/// Else the next request would have the password, for another host.
#[test]
fn refuses_a_redirect_of_a_later_request() {
    let _guard = RUNTIME.enter();
    let (_upstream, mut server) = server(Some("https://moved.invalid/new"));
    Arc::get_mut(&mut server).unwrap().redirect_post = true;
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    let url = "https://user:pass@git.invalid/repo".parse().unwrap();
    repo.fetch_head(url, true, None).unwrap_err();
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

/// `http.extraHeader` often has a token.
#[test]
fn does_not_send_extra_headers_to_another_host() {
    let _guard = RUNTIME.enter();
    for (key, redirect, requests) in [
        ("http.extraHeader", "https://moved.invalid/new", 1),
        ("http.extraHeader", "https://git.invalid/new", 3),
        (
            "http.https://git.invalid.extraHeader",
            "https://moved.invalid/new",
            1,
        ),
    ] {
        let (_upstream, server) = server(Some(redirect));
        let dir = tempfile::tempdir().unwrap();
        Repository::init(dir.path()).unwrap();
        git(dir.path(), &["config", key, "Authorization: Bearer token"]);
        let result = Repository::builder()
            .http_client(server.clone())
            .open(dir.path())
            .unwrap()
            .fetch_head(url(), true, None);
        assert_eq!(result.is_ok(), requests == 3);
        assert_eq!(server.requests.lock().unwrap().len(), requests);
    }
}

#[test]
fn names_the_url_of_a_failed_request() {
    let _guard = RUNTIME.enter();
    let (_upstream, mut server) = server(None);
    Arc::get_mut(&mut server).unwrap().status = StatusCode::NOT_FOUND;
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(server.clone())
        .init(dir.path())
        .unwrap();
    let err = repo.fetch_head(url(), true, None).unwrap_err();
    let err = format!("{err:?}");
    assert!(
        err.ends_with("Received HTTP status 404 Not Found for https://git.invalid/repo)"),
        "{err}"
    );
}

#[derive(Debug, PartialEq)]
struct Expected(io::ErrorKind);

impl fmt::Display for Expected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected by this test")
    }
}

impl Error for Expected {}

/// Fails to send a request, or to read the body of the response.
#[derive(Clone, Copy)]
struct Fails {
    send: bool,
    kind: io::ErrorKind,
}

impl Fails {
    fn error(&self) -> io::Error {
        io::Error::new(self.kind, Expected(self.kind))
    }
}

impl HttpClient for Fails {
    fn send(self: Arc<Self>, url: String, _: HeaderMap, _: Option<Vec<u8>>) -> HttpResponseFuture {
        Box::pin(async move {
            if self.send {
                return Err(self.error());
            }
            Ok(response(url, "advertisement", Box::pin(*self)))
        })
    }
}

impl AsyncRead for Fails {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(self.error()))
    }
}

#[test]
fn reports_an_error_of_the_client() {
    let _guard = RUNTIME.enter();
    for kind in [
        io::ErrorKind::TimedOut,
        // gix acts on these.
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::Interrupted,
        io::ErrorKind::UnexpectedEof,
    ] {
        for send in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let repo = Repository::builder()
                .http_client(Arc::new(Fails { send, kind }))
                .init(dir.path())
                .unwrap();
            let err = repo.fetch_head(url(), true, None).unwrap_err();
            if kind == io::ErrorKind::TimedOut {
                let root: &(dyn Error + 'static) = &err;
                let mut errs = iter::successors(Some(root), |err| (*err).source());
                assert!(errs.any(|err| err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|err| err.kind() == kind)));
            }
            assert_eq!(err.downcast_any_ref(), Some(&Expected(kind)));
            let io_err: &io::Error = err.downcast_any_ref().unwrap();
            assert!(io_err.get_ref().unwrap().is::<Expected>(), "{kind}");
            let err = format!("{err:?}");
            assert!(err.contains("expected by this test"), "{kind}: {err}");
        }
    }
}

#[test]
fn reports_a_panic_of_the_client() {
    let _guard = RUNTIME.enter();
    struct Panics;
    impl HttpClient for Panics {
        fn send(
            self: Arc<Self>,
            _: String,
            _: HeaderMap,
            _: Option<Vec<u8>>,
        ) -> HttpResponseFuture {
            Box::pin(async { panic!("expected by this test") })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::builder()
        .http_client(Arc::new(Panics))
        .init(dir.path())
        .unwrap();
    let err = repo.fetch_head(url(), true, None).unwrap_err();
    let err = format!("{err:?}");
    assert!(err.contains("HTTP client panicked"), "{err}");
}

/// Otherwise a program that shuts down waits for it, or a timer panics.
#[test]
fn stops_when_the_runtime_shuts_down() {
    struct Hangs {
        send: bool,
        tx: mpsc::Sender<()>,
    }
    struct HangingBody {
        timer: Pin<Box<Sleep>>,
        tx: mpsc::Sender<()>,
    }
    impl HttpClient for Hangs {
        fn send(
            self: Arc<Self>,
            url: String,
            _: HeaderMap,
            _: Option<Vec<u8>>,
        ) -> HttpResponseFuture {
            let tx = self.tx.clone();
            Box::pin(async move {
                if self.send {
                    tx.send(()).unwrap();
                    future::pending::<()>().await;
                }
                let timer = Box::pin(sleep(Duration::from_secs(3600)));
                let body = Box::pin(HangingBody { timer, tx });
                Ok(response(url, "advertisement", body))
            })
        }
    }
    impl AsyncRead for HangingBody {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.tx.send(()).unwrap();
            // The runtime starts to shut down now, but has to wait for the timer.
            thread::sleep(Duration::from_millis(100));
            self.timer.as_mut().poll(cx).map(Ok)
        }
    }

    for send in [true, false] {
        let runtime = Runtime::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let fetch = runtime.spawn_blocking(move || {
            let dir = tempfile::tempdir().unwrap();
            let repo = Repository::builder()
                .http_client(Arc::new(Hangs { send, tx }))
                .init(dir.path())
                .unwrap();
            let err = repo.fetch_head(url(), true, None).unwrap_err();
            let err = format!("{err:?}");
            assert!(err.contains("runtime was shut down"), "{err}");
        });
        rx.recv().unwrap();
        // This waits for `fetch`.
        drop(runtime);
        RUNTIME.block_on(fetch).unwrap();
    }
}
