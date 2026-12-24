use std::{
    any::Any,
    future::Future,
    io::{self, BufReader, Cursor, Read},
    mem,
    pin::Pin,
    sync::Arc,
};

use gix::{
    bstr::ByteSlice,
    protocol::transport::client::{
        blocking_io::{
            http::{self as gix_http, GetResponse, Http, PostBodyDataKind, PostResponse},
            Transport,
        },
        AuthenticationRequired, Credentials, TransportWithoutIO,
    },
    remote::{Connection, Direction},
    url::Scheme,
    Url,
};
use http::{
    header::{HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE},
    Method, Request, Response, StatusCode,
};
use tokio::{
    io::{duplex, AsyncRead, AsyncReadExt, DuplexStream},
    runtime::Handle,
    sync::oneshot,
};
use tokio_util::io::SyncIoBridge;
use tracing::Instrument;

use crate::GitUrl;

/// Sends the requests of an HTTP(S) remote, instead of the client gix makes.
///
/// Of git's `http.*` config only `http.extraHeader` is used, all else, e.g.
/// the proxy, is up to the client.
pub trait HttpClient: Send + Sync {
    /// Send `request` and wait for the headers of the response. Also returns
    /// the url that answered, after redirects.
    ///
    /// Return a 401 as a response, then the credential helper of git is asked for
    /// credentials. Any other failure can also be an error.
    ///
    /// Redirects are to be followed, except from HTTPS to HTTP, and without
    /// sending the headers of `request` to another host, at least not
    /// `Authorization`. A redirect of a POST, to HTTP, or to another host if
    /// there is a `http.extraHeader`, is refused afterwards, so no other
    /// request goes there, but `request` already did.
    ///
    /// The headers of `request` are marked sensitive, since any of them may
    /// have credentials, while its url only does if a redirect put them in the
    /// query.
    ///
    /// The future and the body run in tasks on the tokio runtime that the git
    /// operation is called on.
    ///
    /// The error of either is part of the [`GitError`](crate::GitError).
    fn send(&self, request: Request<Vec<u8>>) -> HttpResponseFuture<'_>;
}

/// The future of [`HttpClient::send`].
pub type HttpResponseFuture<'a> =
    Pin<Box<dyn Future<Output = io::Result<(String, Response<HttpBody>)>> + Send + 'a>>;

/// The body of a response.
pub type HttpBody = Pin<Box<dyn AsyncRead + Send>>;

/// Fetch from the remote of `connection` with `client`, if it is an HTTP(S)
/// one.
pub(crate) fn use_client(
    connection: &mut Connection<'_, '_, '_, Box<dyn Transport + Send>>,
    client: Arc<dyn HttpClient>,
) -> Result<(), gix::Error> {
    let (mut url, version) = connection
        .remote()
        .sanitized_url_and_version(Direction::Fetch)?;
    if !matches!(url.scheme, Scheme::Http | Scheme::Https) {
        return Ok(());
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
        extra_headers: Vec::new(),
        redirected_base_url: None,
    };
    let mut http = gix_http::Transport::new_http(backend, url, version, false);
    if let Some(credentials) = credentials {
        http.set_credentials(credentials)
            .map_err(gix::Error::from_error)?;
    }
    *connection.transport_mut() = Box::new(http);
    Ok(())
}

struct Backend {
    client: Arc<dyn HttpClient>,
    runtime: Handle,
    /// `http.extraHeader`
    extra_headers: Vec<String>,
    /// Where a redirect moved the repository to.
    redirected_base_url: Option<String>,
}

type BodyReader = BufReader<Body>;
type HttpResponse = PostResponse<BodyReader, BodyReader, SyncIoBridge<DuplexStream>>;

impl Backend {
    /// Send the request in a task: gix writes the body of the request after this
    /// returned.
    fn request(
        &self,
        method: Method,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        redirect_tx: Option<oneshot::Sender<String>>,
    ) -> HttpResponse {
        let mut header_map = HeaderMap::new();
        for line in headers {
            append_header(&mut header_map, line.as_ref());
        }
        for line in &self.extra_headers {
            append_header(&mut header_map, line);
        }

        let mut request = Request::new(Vec::new());
        *request.method_mut() = method;
        *request.headers_mut() = header_map;
        let exchange = Exchange {
            client: self.client.clone(),
            request,
            url: url.to_owned(),
            base_url: base_url.to_owned(),
            has_extra_headers: !self.extra_headers.is_empty(),
            redirect_tx,
        };
        let (post_body, request_body) = duplex(8 * 1024);
        let (headers_tx, headers) = Body::new(&self.runtime);
        let (body_tx, body) = Body::new(&self.runtime);
        let task = async move {
            // An error to send means that gix doesn't want the rest.
            let _ = match exchange.send(request_body).await {
                Ok(response) => {
                    let (response, body) = response.into_parts();
                    let headers = Cursor::new(header_lines(&response.headers));
                    let _ = headers_tx.send(Ok(Box::pin(headers)));
                    body_tx.send(Ok(body))
                }
                Err(err) => headers_tx.send(Err(err)),
            };
        };
        self.runtime.spawn(task.in_current_span());
        PostResponse {
            post_body: SyncIoBridge::new_with_handle(post_body, self.runtime.clone()),
            headers,
            body,
        }
    }
}

impl Http for Backend {
    type Headers = BodyReader;
    type ResponseBody = BodyReader;
    type PostBody = SyncIoBridge<DuplexStream>;

    fn get(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::error::Result<GetResponse<BodyReader, BodyReader>> {
        // As in git, only this first request may be redirected.
        let (redirect_tx, redirect) = oneshot::channel();
        // This drops the body of the request, so that it is sent.
        let response = self
            .request(Method::GET, url, base_url, headers, Some(redirect_tx))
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
    ) -> gix::error::Result<HttpResponse> {
        Ok(self.request(Method::POST, url, base_url, headers, None))
    }

    fn configure(&mut self, config: &dyn Any) -> gix::error::Result {
        if let Some(options) = config.downcast_ref::<gix_http::Options>() {
            self.extra_headers.clone_from(&options.extra_headers);
        }
        Ok(())
    }

    fn redirected_base_url(&self) -> Option<String> {
        self.redirected_base_url.clone()
    }
}

/// Reads what a task sends, blocking.
struct Body {
    runtime: Handle,
    source: Option<oneshot::Receiver<io::Result<HttpBody>>>,
    /// `None` until it is received, and after its end or an error.
    body: Option<HttpBody>,
    buf: Vec<u8>,
}

impl Body {
    fn new(runtime: &Handle) -> (oneshot::Sender<io::Result<HttpBody>>, BodyReader) {
        let (tx, rx) = oneshot::channel();
        let body = Self {
            runtime: runtime.clone(),
            source: Some(rx),
            body: None,
            buf: Vec::new(),
        };
        (tx, BufReader::with_capacity(32 * 1024, body))
    }
}

impl Read for Body {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if let Some(source) = self.source.take() {
            self.body = Some(source.blocking_recv().map_err(|_| cancelled())??);
        }
        let Some(mut body) = self.body.take() else {
            return Ok(0);
        };
        let mut buf = mem::take(&mut self.buf);
        buf.resize(out.len(), 0);
        // In a task, as polling a timer of the client here panics once the runtime
        // has shut down.
        let read = self.runtime.spawn(async move {
            let len = body.read(&mut buf).await.map_err(hide_kind)?;
            Ok::<_, io::Error>((len, buf, body))
        });
        let (len, buf, body) = self.runtime.block_on(read).map_err(|_| cancelled())??;
        out[..len].copy_from_slice(&buf[..len]);
        self.buf = buf;
        self.body = (len != 0).then_some(body);
        Ok(len)
    }
}

fn cancelled() -> io::Error {
    io::Error::other("request cancelled: runtime was shut down, or HTTP client panicked")
}

/// A request to send.
struct Exchange {
    client: Arc<dyn HttpClient>,
    request: Request<Vec<u8>>,
    url: String,
    base_url: String,
    has_extra_headers: bool,
    /// Gets the new base url after a redirect, `None` if there may be none.
    redirect_tx: Option<oneshot::Sender<String>>,
}

impl Exchange {
    /// Any status but a success is an error, as gix expects.
    async fn send(self, mut body: DuplexStream) -> io::Result<Response<HttpBody>> {
        let mut request = self.request;
        // It ends once gix drops the writer.
        body.read_to_end(request.body_mut()).await?;
        *request.uri_mut() = self.url.parse().map_err(io::Error::other)?;

        let (new_url, response) = self.client.send(request).await.map_err(hide_kind)?;
        let mut base_url = parse_url(&self.base_url)?;
        if new_url != self.url {
            let tail = self
                .url
                .strip_prefix(&*self.base_url)
                .expect("`base_url` is a prefix of `url`");
            let new_base_url = new_url.strip_suffix(tail);
            // A redirect may have put a secret in the query.
            let mut to = parse_url(new_base_url.unwrap_or(&new_url))?;
            // Clients move them to a header, then the url of the next response
            // would look like a redirect. They would also end up in logs.
            to.set_user(None);
            to.set_password(None);
            let Some(redirect_tx) = new_base_url
                .and(self.redirect_tx)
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

        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            // gix asks for credentials and tries again.
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                AuthenticationRequired {
                    www_authenticate: response
                        .headers()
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

/// Hide the kind of an error of the client, as gix acts on some instead of
/// returning the error: it takes `PermissionDenied` for a 401, reads on after
/// `Interrupted` and may take `UnexpectedEof` for a response without a pack.
fn hide_kind(err: io::Error) -> io::Error {
    io::Error::other(err)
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

/// Like gix, skip a line of `http.extraHeader` that isn't a header.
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
