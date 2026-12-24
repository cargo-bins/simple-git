use std::{
    any::Any,
    io::{self, Read, Write},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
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
    trace::in_thread,
    url::Scheme,
    utils::io::pipe,
    Url,
};
use http::{
    header::{HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE},
    Method, Request, Response, StatusCode,
};

use crate::{error::HttpClientError, GitUrl};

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
    /// have credentials, while its url only does if a redirect put them there.
    ///
    /// This may block: each call is made on a thread of its own, which also
    /// reads the body.
    ///
    /// The error of either is part of the [`GitError`](crate::GitError), and can
    /// be taken back with
    /// [`into_http_client_error`](crate::GitError::into_http_client_error).
    fn send(&self, request: Request<Vec<u8>>) -> io::Result<(String, Response<HttpBody>)>;
}

/// The body of a response, read as it arrives.
pub type HttpBody = Box<dyn Read + Send>;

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
        extra_headers: Vec::new(),
        base_url: Arc::default(),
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
    /// `http.extraHeader`
    extra_headers: Vec<String>,
    /// Where a redirect moved the repository to.
    base_url: Arc<Mutex<Option<String>>>,
}

type PipedResponse = PostResponse<pipe::Reader, pipe::Reader, pipe::Writer>;

impl Backend {
    /// Send the request on a thread, connected with pipes like gix's own
    /// backends: gix writes the body of the request after this returned.
    fn request(
        &self,
        method: Method,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> PipedResponse {
        let mut header_map = HeaderMap::new();
        for line in headers {
            append_header(&mut header_map, line.as_ref());
        }
        for line in &self.extra_headers {
            append_header(&mut header_map, line);
        }

        let exchange = Exchange {
            client: self.client.clone(),
            method,
            base_url: lock(&self.base_url)
                .clone()
                .unwrap_or_else(|| base_url.to_owned()),
            tail: url
                .strip_prefix(base_url)
                .expect("`base_url` is a prefix of `url`")
                .to_owned(),
            headers: header_map,
            has_extra_headers: !self.extra_headers.is_empty(),
            redirected_base_url: self.base_url.clone(),
        };
        let (post_body, request_body) = pipe::unidirectional(0);
        let (headers_tx, headers) = pipe::unidirectional(0);
        let (body_tx, body) = pipe::unidirectional(0);
        thread::spawn(in_thread(move || {
            exchange.run(request_body, headers_tx, body_tx)
        }));
        PostResponse {
            post_body,
            headers,
            body,
        }
    }
}

impl Http for Backend {
    type Headers = pipe::Reader;
    type ResponseBody = pipe::Reader;
    type PostBody = pipe::Writer;

    fn get(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::error::Result<GetResponse<pipe::Reader, pipe::Reader>> {
        Ok(self.request(Method::GET, url, base_url, headers).into())
    }

    fn post(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        // What a fetch sends always fits into memory.
        _: PostBodyDataKind,
    ) -> gix::error::Result<PipedResponse> {
        Ok(self.request(Method::POST, url, base_url, headers))
    }

    fn configure(&mut self, config: &dyn Any) -> gix::error::Result {
        if let Some(options) = config.downcast_ref::<gix_http::Options>() {
            self.extra_headers.clone_from(&options.extra_headers);
        }
        Ok(())
    }

    fn redirected_base_url(&self) -> Option<String> {
        lock(&self.base_url).clone()
    }
}

/// A request to send.
struct Exchange {
    client: Arc<dyn HttpClient>,
    method: Method,
    base_url: String,
    /// What is after the base url in the url.
    tail: String,
    headers: HeaderMap,
    has_extra_headers: bool,
    /// [`Backend::base_url`]
    redirected_base_url: Arc<Mutex<Option<String>>>,
}

impl Exchange {
    /// An error to write means that gix doesn't want the rest.
    fn run(
        self,
        mut request_body: pipe::Reader,
        mut headers_tx: pipe::Writer,
        mut body_tx: pipe::Writer,
    ) {
        let mut response = match self.send(&mut request_body) {
            Ok(response) => response,
            Err(err) => return drop(headers_tx.channel.send(Err(err))),
        };
        for (name, value) in response.headers() {
            let line = [name.as_str().as_bytes(), b":", value.as_bytes(), b"\n"].concat();
            if headers_tx.write_all(&line).is_err() {
                return;
            }
        }
        drop(headers_tx);
        if let Err(err) = call_client(|| io::copy(response.body_mut(), &mut body_tx)) {
            let _ = body_tx.channel.send(Err(err));
        }
    }

    /// Any status but a success is an error, as gix expects.
    fn send(self, request_body: &mut pipe::Reader) -> io::Result<Response<HttpBody>> {
        let url = format!("{}{}", self.base_url, self.tail);
        let mut request = Request::new(Vec::new());
        request_body.read_to_end(request.body_mut())?;
        // As in git, only the first request may be redirected.
        let may_redirect = self.method == Method::GET;
        *request.method_mut() = self.method;
        *request.uri_mut() = url.parse().map_err(io::Error::other)?;
        *request.headers_mut() = self.headers;

        let (new_url, response) = call_client(|| self.client.send(request))?;
        let mut base_url = parse_url(&self.base_url)?;
        if new_url != url {
            // A redirect may have put a secret in the query.
            let new_base_url = new_url.strip_suffix(&*self.tail);
            let to = parse_url(new_base_url.unwrap_or(&new_url))?;
            if new_base_url.is_none()
                || !may_redirect
                || !is_safe_redirect(&base_url, &to, self.has_extra_headers)
            {
                return Err(io::Error::other(format!(
                    "refusing to follow the redirect of the repository to {}://{}",
                    to.scheme,
                    to.host().unwrap_or_default()
                )));
            }
            *lock(&self.redirected_base_url) = new_base_url.map(ToOwned::to_owned);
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

/// Report a panic, and hide the kind of an error, as gix acts on some instead of
/// returning the error: it takes `PermissionDenied` for a 401, reads on after
/// `Interrupted` and may take `UnexpectedEof` for a response without a pack.
fn call_client<T>(f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(|err| io::Error::other(HttpClientError::new(err))),
        Err(_) => Err(io::Error::other("the HTTP client panicked")),
    }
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
