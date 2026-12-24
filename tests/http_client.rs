use std::{
    fs, io,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

use http::{
    header::{AUTHORIZATION, CONTENT_TYPE},
    HeaderMap, Request, Response, StatusCode,
};
use simple_git::{GitReference, GitUrl, HttpBody, HttpClient, Repository};

/// Answers for the repository at `dir` like a git server would, without any
/// network.
struct Server {
    dir: PathBuf,
    /// Where the first request is redirected to.
    redirect: Option<&'static str>,
    /// The status of each response.
    status: StatusCode,
    /// Redirect the second request, which is a POST, instead.
    redirect_post: bool,
    /// The url and headers of each request.
    requests: Mutex<Vec<(String, HeaderMap)>>,
}

impl HttpClient for Server {
    fn send(&self, request: Request<Vec<u8>>) -> io::Result<(String, Response<HttpBody>)> {
        let mut url = request.uri().to_string();
        let mut requests = self.requests.lock().unwrap();
        requests.push((url.clone(), request.headers().clone()));

        let protocol = request.headers()["git-protocol"].to_str().unwrap();
        let mut command = Command::new("git");
        command
            .args(["upload-pack", "--stateless-rpc"])
            .env("GIT_PROTOCOL", protocol)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let (kind, mut body) = if url.ends_with("/info/refs?service=git-upload-pack") {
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
        child.stdin.take().unwrap().write_all(request.body())?;
        body.extend(child.wait_with_output()?.stdout);

        let body: HttpBody = Box::new(Cursor::new(body));
        let response = Response::builder()
            .status(self.status)
            .header(
                CONTENT_TYPE,
                format!("application/x-git-upload-pack-{kind}"),
            )
            .body(body)
            .unwrap();
        Ok((url, response))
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
    for reference in [GitReference::DefaultBranch, GitReference::Tag("v1")] {
        let (_upstream, server) = server(None);
        let dest = tempfile::tempdir().unwrap();
        Repository::shallow_clone_reference_with_http_client(
            url(),
            dest.path(),
            reference,
            server.clone(),
            None,
        )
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
    let (_upstream, server) = server(None);
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(server.clone());
    for received_pack in [true, false] {
        assert_eq!(repo.fetch_head(url(), true, None).unwrap(), received_pack);
    }
}

#[test]
fn keeps_extra_headers_of_the_git_config() {
    let (_upstream, server) = server(None);
    let dir = tempfile::tempdir().unwrap();
    Repository::init(dir.path()).unwrap();
    git(dir.path(), &["config", "http.extraHeader", "X-Test: 1"]);
    Repository::open(dir.path())
        .unwrap()
        .with_http_client(server.clone())
        .fetch_head(url(), true, None)
        .unwrap();
    for (_, headers) in &*server.requests.lock().unwrap() {
        assert_eq!(headers["x-test"], "1");
    }
}

#[test]
fn sends_the_password_of_the_url() {
    let (_upstream, server) = server(None);
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(server.clone());
    let url = "https://user:pass@git.invalid/repo".parse().unwrap();
    repo.fetch_head(url, true, None).unwrap();
    for (url, headers) in &*server.requests.lock().unwrap() {
        assert!(url.starts_with(URL), "{url}");
        assert_eq!(headers[AUTHORIZATION], "Basic dXNlcjpwYXNz");
        assert!(headers[AUTHORIZATION].is_sensitive());
    }
}

#[test]
fn follows_a_redirect_of_the_repository() {
    let (_upstream, server) = server(Some("https://moved.invalid/new"));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(server.clone());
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
    let (_upstream, server) = server(Some("http://user:pass@git.invalid/repo"));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(server.clone());
    let err = repo.fetch_head(url(), true, None).unwrap_err();
    let err = format!("{err:?}");
    assert!(err.ends_with("to http://git.invalid)"), "{err}");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

/// The client may spell the same url in another way, which isn't a redirect.
#[test]
fn keeps_the_password_for_the_same_host() {
    let (_upstream, server) = server(Some(URL));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(server.clone());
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
    let (_upstream, mut server) = server(Some("https://moved.invalid/new"));
    Arc::get_mut(&mut server).unwrap().redirect_post = true;
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(server.clone());
    let url = "https://user:pass@git.invalid/repo".parse().unwrap();
    repo.fetch_head(url, true, None).unwrap_err();
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

/// `http.extraHeader` often has a token.
#[test]
fn does_not_send_extra_headers_to_another_host() {
    for (redirect, requests) in [
        ("https://moved.invalid/new", 1),
        ("https://git.invalid/new", 3),
    ] {
        let (_upstream, server) = server(Some(redirect));
        let dir = tempfile::tempdir().unwrap();
        Repository::init(dir.path()).unwrap();
        git(
            dir.path(),
            &["config", "http.extraHeader", "Authorization: Bearer token"],
        );
        let result = Repository::open(dir.path())
            .unwrap()
            .with_http_client(server.clone())
            .fetch_head(url(), true, None);
        assert_eq!(result.is_ok(), requests == 3);
        assert_eq!(server.requests.lock().unwrap().len(), requests);
    }
}

#[test]
fn names_the_url_of_a_failed_request() {
    let (_upstream, mut server) = server(None);
    Arc::get_mut(&mut server).unwrap().status = StatusCode::NOT_FOUND;
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(server.clone());
    let err = repo.fetch_head(url(), true, None).unwrap_err();
    // It is not from the client.
    let err = err.into_http_client_error().unwrap_err();
    let err = format!("{err:?}");
    assert!(
        err.ends_with("Received HTTP status 404 Not Found for https://git.invalid/repo)"),
        "{err}"
    );
}

/// Fails to send a request, or to read the body of the response.
#[derive(Clone, Copy)]
struct Fails {
    send: bool,
    kind: io::ErrorKind,
}

impl Fails {
    fn error(&self) -> io::Error {
        io::Error::new(self.kind, "expected by this test")
    }
}

impl HttpClient for Fails {
    fn send(&self, request: Request<Vec<u8>>) -> io::Result<(String, Response<HttpBody>)> {
        if self.send {
            return Err(self.error());
        }
        let response = Response::builder()
            .header(CONTENT_TYPE, "application/x-git-upload-pack-advertisement")
            .body(Box::new(*self) as HttpBody)
            .unwrap();
        Ok((request.uri().to_string(), response))
    }
}

impl io::Read for Fails {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(self.error())
    }
}

#[test]
fn gives_back_the_error_of_the_client() {
    for kind in [
        io::ErrorKind::TimedOut,
        // gix acts on these.
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::Interrupted,
        io::ErrorKind::UnexpectedEof,
    ] {
        for send in [true, false] {
            // `Read` retries after this one.
            if !send && kind == io::ErrorKind::Interrupted {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let repo = Repository::init(dir.path())
                .unwrap()
                .with_http_client(Arc::new(Fails { send, kind }));
            let err = repo.fetch_head(url(), true, None).unwrap_err();
            let msg = format!("{err:?}");
            assert!(msg.contains("expected by this test"), "{kind}: {msg}");
            let err = err.into_http_client_error().unwrap();
            assert_eq!(err.kind(), kind);
            assert_eq!(err.to_string(), "expected by this test");
        }
    }
}

#[test]
fn reports_a_panic_of_the_client() {
    struct Panics;
    impl HttpClient for Panics {
        fn send(&self, _: Request<Vec<u8>>) -> io::Result<(String, Response<HttpBody>)> {
            panic!("expected by this test")
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path())
        .unwrap()
        .with_http_client(Arc::new(Panics));
    let err = repo.fetch_head(url(), true, None).unwrap_err();
    let err = format!("{err:?}");
    assert!(err.ends_with("the HTTP client panicked)"), "{err}");
}
