use std::{
    any::Any,
    future::Future,
    io::{self, BufReader, Cursor, Read, Write},
    mem::{self, DropGuard},
    pin::Pin,
    sync::{Arc, RwLock},
    task::{Context, Poll},
};

use gix::{
    bstr::{BStr, ByteSlice},
    config::{self, section::is_trusted},
    error::ResultExt,
    protocol::transport::client::{
        blocking_io::{
            http::{self as gix_http, GetResponse, Http, PostBodyDataKind, PostResponse},
            Transport,
        },
        AuthenticationRequired, Credentials, TransportWithoutIO,
    },
    remote::{Connection, Direction},
    url::{matching, Scheme},
    Remote, Url,
};
use http::{
    header::{HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE},
    StatusCode,
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    runtime::Handle,
    sync::oneshot,
};
use tokio_util::io::SyncIoBridge;
use tracing::Instrument;

use crate::GitUrl;

/// Sends the requests of an HTTP(S) remote, instead of the client gix makes.
///
/// Of git's `http.*` config only `http.extraHeader` and `http.<url>.extraHeader`
/// are used, all else, e.g. the proxy, is up to the client.
///
/// The client must not add credentials of its own, e.g. as default headers:
/// after a redirect to another host, the next requests go there directly.
pub trait HttpClient: Send + Sync {
    /// Send a POST of `body`, or a GET without one, and wait for the headers of
    /// the response.
    ///
    /// Return a 401 as a response, then the credential helper of git is asked for
    /// credentials. Any other failure can also be an error.
    ///
    /// Redirects are to be followed, except from HTTPS to HTTP, and without
    /// sending `headers` to another host, at least not `Authorization`. A
    /// redirect of a POST, to HTTP, or to another host if there is an
    /// `http.extraHeader` for `url`, is refused afterwards, so no other request
    /// goes there, but this one already did.
    ///
    /// `headers` are marked sensitive, since any of them may have credentials,
    /// while `url` only does if a redirect put them in the query.
    ///
    /// The future runs in a task on the tokio runtime that the git operation is
    /// called on, while the thread of the operation reads the body. If the runtime
    /// shuts down, both are dropped, and the operation fails.
    ///
    /// The error of either is part of the [`GitError`](crate::GitError), found with
    /// [`downcast_any_ref`](crate::GitError::downcast_any_ref).
    fn send(
        &self,
        url: String,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> HttpResponseFuture<'_>;
}

/// The future of [`HttpClient::send`].
pub type HttpResponseFuture<'a> =
    Pin<Box<dyn Future<Output = io::Result<HttpResponse>> + Send + 'a>>;

/// A response to [`HttpClient::send`].
pub struct HttpResponse {
    /// The url that answered, after redirects.
    pub url: String,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: HttpBody,
}

/// The body of a response.
pub type HttpBody = Pin<Box<dyn AsyncRead + Send>>;

/// Connect to `remote`, with `client` if there is one and it is an HTTP(S) one.
pub(crate) fn connect<'a, 'repo>(
    remote: &'a Remote<'repo>,
    client: Option<Arc<dyn HttpClient>>,
) -> Result<Connection<'a, 'static, 'repo, Box<dyn Transport + Send>>, gix::Error> {
    let Some(client) = client else {
        return remote.connect(Direction::Fetch);
    };
    let (mut url, version) = remote.sanitized_url_and_version(Direction::Fetch)?;
    if !matches!(url.scheme, Scheme::Http | Scheme::Https) {
        return remote.connect(Direction::Fetch);
    }

    // Sent in a header, so that no url of a request has them, which could end
    // up in an error or a log.
    let password = url.set_password(None).unwrap_or_default();
    let credentials = url
        .set_user(None)
        .map(|username| Credentials::UsernamePassword {
            username,
            password,
            oauth_refresh_token: None,
        });

    let backend = Backend {
        client,
        runtime: Handle::try_current().map_err(gix::Error::from_error)?,
        extra_headers: extra_headers(remote.repo(), url.to_bstring().as_ref())?,
        redirected_base_url: None,
    };
    let mut http = gix_http::Transport::new_http(backend, url, version, false);
    if let Some(credentials) = credentials {
        http.set_credentials(credentials)
            .map_err(gix::Error::from_error)?;
    }
    Ok(remote.to_connection_with_transport(Box::new(http)))
}

/// The values of `http.extraHeader` and `http.<url>.extraHeader` for `url`, which
/// gix only reads for its own HTTP client.
///
/// Like in git, a section is ignored after one that matches the url better.
fn extra_headers(repo: &gix::Repository, url: &BStr) -> Result<Vec<String>, gix::Error> {
    const KEY: &str = "extraHeader";

    let url = matching::Url::parse(url).or_error()?;
    let config = repo.config_snapshot();
    let mut best = None;
    let mut values = Vec::new();
    for section in config
        .plumbing()
        .sections_by_name_and_filter("http", is_trusted)
        .into_iter()
        .flatten()
        .filter(|section| section.contains_value_name(KEY))
    {
        let score = match section.header().subsection_name() {
            Some(pattern) => {
                let pattern = matching::Pattern::parse(pattern).ok();
                match pattern.and_then(|pattern| pattern.match_score(&url)) {
                    Some(score) => Some(score),
                    None => continue,
                }
            }
            None => None,
        };
        if score >= best {
            best = score;
            values.extend(section.values(KEY));
        }
    }
    config::tree::Http::EXTRA_HEADER.try_into_extra_header(values)
}

struct Backend {
    client: Arc<dyn HttpClient>,
    runtime: Handle,
    /// `http.extraHeader`
    extra_headers: Vec<String>,
    /// Where a redirect moved the repository to.
    redirected_base_url: Option<String>,
}

type Response = PostResponse<BufReader<Reader>, BufReader<Reader>, PostBody>;

impl Backend {
    /// The request is sent once the returned `post_body` is dropped.
    fn request(
        &self,
        url: &str,
        base_url: &str,
        lines: impl IntoIterator<Item = impl AsRef<str>>,
        body: Option<Vec<u8>>,
        redirect_tx: Option<oneshot::Sender<String>>,
    ) -> Response {
        let mut headers = HeaderMap::new();
        for line in lines {
            append_header(&mut headers, line.as_ref());
        }
        for line in &self.extra_headers {
            append_header(&mut headers, line);
        }

        let (headers_tx, headers_reader) = Reader::new();
        let (body_tx, body_reader) = Reader::new();
        let request = Request {
            client: self.client.clone(),
            runtime: self.runtime.clone(),
            url: url.to_owned(),
            base_url: base_url.to_owned(),
            headers,
            has_extra_headers: !self.extra_headers.is_empty(),
            body,
            redirect_tx,
            headers_tx,
            body_tx,
        };
        PostResponse {
            post_body: PostBody(Some(request)),
            headers: headers_reader,
            body: body_reader,
        }
    }
}

impl Http for Backend {
    type Headers = BufReader<Reader>;
    type ResponseBody = BufReader<Reader>;
    type PostBody = PostBody;

    fn get(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::error::Result<GetResponse<BufReader<Reader>, BufReader<Reader>>> {
        // As in git, only this first request may be redirected.
        let (redirect_tx, redirect) = oneshot::channel();
        // This drops `post_body`.
        let response = self
            .request(url, base_url, headers, None, Some(redirect_tx))
            .into();
        self.redirected_base_url = redirect.blocking_recv().ok();
        Ok(response)
    }

    fn post(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        // What a fetch sends always fits into memory.
        _: PostBodyDataKind,
    ) -> gix::error::Result<Response> {
        Ok(self.request(url, base_url, headers, Some(Vec::new()), None))
    }

    fn configure(&mut self, _: &dyn Any) -> gix::error::Result {
        Ok(())
    }

    fn redirected_base_url(&self) -> Option<String> {
        self.redirected_base_url.clone()
    }
}

/// The writer gix gets for the body of a request, which is sent on drop.
struct PostBody(Option<Request>);

impl Write for PostBody {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let body = self.0.as_mut().and_then(|request| request.body.as_mut());
        body.expect("only a POST is written to").write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PostBody {
    fn drop(&mut self) {
        if let Some(request) = self.0.take() {
            let runtime = request.runtime.clone();
            runtime.spawn(request.send().in_current_span());
        }
    }
}

/// Reads the headers or the body of a response, and waits for it at first.
struct Reader {
    response: Option<oneshot::Receiver<io::Result<Part>>>,
    /// `None` until there is a response.
    part: Option<Part>,
}

type Part = Box<dyn Read + Send>;

impl Reader {
    fn new() -> (oneshot::Sender<io::Result<Part>>, BufReader<Self>) {
        let (tx, rx) = oneshot::channel();
        let reader = Self {
            response: Some(rx),
            part: None,
        };
        (tx, BufReader::with_capacity(32 * 1024, reader))
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(response) = self.response.take() {
            self.part = Some(response.blocking_recv().map_err(|_| cancelled())??);
        }
        let part = self
            .part
            .as_mut()
            .ok_or_else(|| io::Error::other("request already failed"))?;
        part.read(buf)
    }
}

/// The body of a response, until the runtime shuts down.
struct Body {
    inner: HttpBody,
    /// Whether the task of the request is gone. Locked while `inner` is polled.
    cancelled: Arc<RwLock<bool>>,
    /// Wakes the thread that reads when the task of the request is dropped.
    task: oneshot::Receiver<!>,
}

impl AsyncRead for Body {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let is_cancelled = this.cancelled.read().unwrap();
        if *is_cancelled {
            return Poll::Ready(Err(cancelled()));
        }
        // Only to be woken: it is pending until `cancelled` is set.
        let _ = Pin::new(&mut this.task).poll(cx);
        this.inner
            .as_mut()
            .poll_read(cx, buf)
            .map_err(hide_kind_from_gix)
    }
}

fn cancelled() -> io::Error {
    io::Error::other("request cancelled: runtime was shut down, or HTTP client panicked")
}

struct Request {
    client: Arc<dyn HttpClient>,
    runtime: Handle,
    url: String,
    base_url: String,
    headers: HeaderMap,
    has_extra_headers: bool,
    /// `None` for a GET.
    body: Option<Vec<u8>>,
    /// Gets the new base url after a redirect, `None` if there may be none.
    redirect_tx: Option<oneshot::Sender<String>>,
    headers_tx: oneshot::Sender<io::Result<Part>>,
    body_tx: oneshot::Sender<io::Result<Part>>,
}

impl Request {
    async fn send(mut self) {
        // An error to send means that gix doesn't want the rest.
        match self.response().await {
            Ok(response) => {
                let headers = Cursor::new(header_lines(&response.headers));
                let _ = self.headers_tx.send(Ok(Box::new(headers)));

                // Dropped after the guard, to wake the thread once it is cancelled.
                let (mut tx, task) = oneshot::channel();
                // A runtime drops its tasks, and so cancels this, before it stops
                // its timers. They panic when polled after that, e.g. the one for
                // the read timeout of reqwest.
                let is_cancelled = Arc::<RwLock<bool>>::default();
                let _cancel_on_drop = DropGuard::new(is_cancelled.clone(), |is_cancelled| {
                    // This waits for a poll that is running.
                    *is_cancelled.write().unwrap() = true;
                });
                let body = SyncIoBridge::new(Body {
                    inner: response.body,
                    cancelled: is_cancelled,
                    task,
                });
                let _ = self.body_tx.send(Ok(Box::new(body)));
                // Until gix is done with the body.
                tx.closed().await;
            }
            Err(err) => {
                let _ = self.headers_tx.send(Err(err));
            }
        }
    }

    /// Any status but a success is an error, as gix expects.
    async fn response(&mut self) -> io::Result<HttpResponse> {
        let headers = mem::take(&mut self.headers);
        // gix waits until it is dropped.
        let redirect_tx = self.redirect_tx.take();
        let response = self
            .client
            .send(self.url.clone(), headers, self.body.take())
            .await
            .map_err(hide_kind_from_gix)?;
        let new_url = &response.url;
        let mut base_url = parse_url(&self.base_url)?;
        if *new_url != self.url {
            let tail = self
                .url
                .strip_prefix(&*self.base_url)
                .expect("`base_url` is a prefix of `url`");
            let new_base_url = new_url.strip_suffix(tail);
            // A redirect may have put a secret in the query.
            let mut to = parse_url(new_base_url.unwrap_or(new_url))?;
            // Clients move them to a header, then the url of the next response
            // would look like a redirect. They would also end up in logs.
            to.set_user(None);
            to.set_password(None);
            let Some(redirect_tx) = new_base_url
                .and(redirect_tx)
                .filter(|_| is_safe_redirect(&base_url, &to, self.has_extra_headers))
            else {
                return Err(io::Error::other(format!(
                    "refusing to follow the redirect of the repository to {}://{}",
                    to.scheme,
                    to.host().unwrap_or_default()
                )));
            };
            let _ = redirect_tx.send(to.to_string());
            base_url = to;
        }

        let status = response.status;
        if status == StatusCode::UNAUTHORIZED {
            // gix asks for credentials and tries again.
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                AuthenticationRequired {
                    www_authenticate: response
                        .headers
                        .get_all(WWW_AUTHENTICATE)
                        .iter()
                        .map(|value| value.as_bytes().into())
                        .collect(),
                },
            ));
        }
        if !status.is_success() {
            return Err(io::Error::other(format!(
                "Received HTTP status {status} for {}",
                GitUrl(base_url)
            )));
        }
        Ok(response)
    }
}

/// Keep the kind of an error of the client, unless gix would act on it and lose
/// the error: it takes `PermissionDenied` for a 401 and asks for credentials,
/// reads on after `Interrupted`, and may take `UnexpectedEof` for the end of a
/// response without a pack.
fn hide_kind_from_gix(err: io::Error) -> io::Error {
    match err.kind() {
        io::ErrorKind::PermissionDenied
        | io::ErrorKind::Interrupted
        | io::ErrorKind::UnexpectedEof => {}
        _ => return err,
    }
    if err.get_ref().is_none() {
        // An OS error, or only a kind.
        return io::Error::other(err);
    }
    io::Error::other(err.into_inner().unwrap())
}

fn parse_url(url: &str) -> io::Result<Url> {
    // The error has the url.
    gix::url::parse(url.as_bytes().as_bstr()).map_err(|_| io::Error::other("invalid url"))
}

/// Not from HTTPS to HTTP. `http.extraHeader` is for one origin only, while gix
/// drops the credentials itself for another one.
fn is_safe_redirect(from: &Url, to: &Url, has_extra_headers: bool) -> bool {
    let same_origin = from.scheme == to.scheme
        && from.host() == to.host()
        && from.port_or_default() == to.port_or_default();
    same_origin
        || (!has_extra_headers && (to.scheme == Scheme::Https || from.scheme == Scheme::Http))
}

/// As gix reads them.
fn header_lines(headers: &HeaderMap) -> Vec<u8> {
    let mut lines = Vec::new();
    for (name, value) in headers {
        lines.extend_from_slice(name.as_ref());
        lines.push(b':');
        lines.extend_from_slice(value.as_bytes());
        lines.push(b'\n');
    }
    lines
}

/// Like gix, skip a line of `http.extraHeader` that isn't a header. Only the
/// value may have spaces around it.
fn append_header(headers: &mut HeaderMap, line: &str) {
    if let Some((name, value)) = line.split_once(':') {
        if let (Ok(name), Ok(mut value)) = (
            HeaderName::try_from(name),
            HeaderValue::try_from(value.trim()),
        ) {
            value.set_sensitive(true);
            headers.append(name, value);
        }
    }
}
