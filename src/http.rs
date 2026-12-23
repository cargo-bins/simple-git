use std::{
    any::Any,
    io::{self, BufRead, BufReader, Cursor, Read, Write},
    mem,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use gix::{
    bstr::ByteSlice,
    protocol::transport::{
        client::{
            blocking_io::{
                http::{self as gix_http, GetResponse, Http, PostBodyDataKind, PostResponse},
                Transport,
            },
            AuthenticationRequired, Credentials, TransportWithoutIO,
        },
        Protocol,
    },
    remote::Connection,
    url::Scheme,
};
use http::{
    header::{HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE},
    response::Parts,
    Method, Request, Response, StatusCode, Uri,
};

/// Sends the requests of an HTTP(S) remote, instead of the client gix makes.
///
/// Of git's `http.*` config only `http.extraHeader` is used, all else, e.g.
/// the proxy, is up to the client. Version 2 of git's protocol is asked for,
/// whatever `protocol.version` is.
pub trait HttpClient: Send + Sync {
    /// Send `request` and wait for the headers of the response, whatever its
    /// status is. Also returns the url that answered, after redirects.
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
    /// This blocks, so it is only called where the function that was given
    /// the client may block.
    fn send(&self, request: Request<Vec<u8>>) -> io::Result<(String, Response<HttpBody>)>;
}

/// The body of a response, read as it arrives.
pub type HttpBody = Box<dyn Read + Send>;

/// Send the requests of `connection` with `client`, if it is an HTTP(S) one.
pub(crate) fn use_client(
    connection: &mut Connection<'_, '_, '_, Box<dyn Transport + Send>>,
    client: Arc<dyn HttpClient>,
) -> Result<(), gix::Error> {
    let transport = connection.transport_mut();
    let mut url = gix::url::parse(transport.to_url().as_bstr())?;
    if matches!(url.scheme, Scheme::Http | Scheme::Https) {
        // Sent in a header, so that no url of a request has them, which could
        // end up in an error or a log.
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
        let mut http = gix_http::Transport::new_http(backend, url, Protocol::V2, false);
        if let Some(credentials) = credentials {
            http.set_credentials(credentials)
                .map_err(gix::Error::from_error)?;
        }
        *transport = Box::new(http);
    }
    Ok(())
}

struct Backend {
    client: Arc<dyn HttpClient>,
    /// `http.extraHeader`
    extra_headers: Vec<String>,
    /// Where a redirect moved the repository to.
    base_url: Arc<Mutex<Option<String>>>,
}

impl Backend {
    /// gix writes the body of the request, then reads the headers of the
    /// response, then its body, so the request is sent when the headers are
    /// first read.
    fn request(
        &self,
        method: Method,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> PostResponse<Lazy, Lazy, PostBody> {
        let tail = url
            .strip_prefix(base_url)
            .expect("`base_url` is a prefix of `url`")
            .to_owned();
        let url = match &*lock(&self.base_url) {
            Some(base_url) => format!("{base_url}{tail}"),
            None => url.to_owned(),
        };

        let mut header_map = HeaderMap::new();
        for line in headers {
            append_header(&mut header_map, line.as_ref());
        }
        for line in &self.extra_headers {
            append_header(&mut header_map, line);
        }

        let post_body = PostBody::default();
        let request_body = post_body.0.clone();
        let response_body = Arc::new(Mutex::new(None));
        let body = response_body.clone();
        let client = self.client.clone();
        let redirected = self.base_url.clone();
        let has_extra_headers = !self.extra_headers.is_empty();
        PostResponse {
            post_body,
            headers: Lazy::new(move || {
                let mut request = Request::new(mem::take(&mut *lock(&request_body)));
                *request.uri_mut() = url.parse().map_err(io::Error::other)?;
                *request.headers_mut() = header_map;
                // As in git, only the first request may be redirected.
                let may_redirect = method == Method::GET;
                *request.method_mut() = method;

                let (new_url, response) = client.send(request)?;
                if new_url != url {
                    let base_url = new_url
                        .strip_suffix(&*tail)
                        .filter(|_| {
                            may_redirect && is_safe_redirect(&url, &new_url, has_extra_headers)
                        })
                        .ok_or_else(|| {
                            // Without its credentials or query, if it has any.
                            let to = new_url.parse::<Uri>().unwrap_or_default();
                            io::Error::other(format!(
                                "refusing to follow the redirect of the repository to {}://{}",
                                to.scheme_str().unwrap_or("<invalid>"),
                                to.host().unwrap_or("<invalid>")
                            ))
                        })?;
                    *lock(&redirected) = Some(base_url.to_owned());
                }

                let (parts, body) = response.into_parts();
                let lines = header_lines(&url, &parts)?;
                *lock(&response_body) = Some(body);
                Ok(Box::new(Cursor::new(lines)))
            }),
            body: Lazy::new(move || {
                Ok(match lock(&body).take() {
                    Some(body) => Box::new(BufReader::new(body)),
                    None => Box::new(io::empty()),
                })
            }),
        }
    }
}

impl Http for Backend {
    type Headers = Lazy;
    type ResponseBody = Lazy;
    type PostBody = PostBody;

    fn get(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::error::Result<GetResponse<Lazy, Lazy>> {
        Ok(self.request(Method::GET, url, base_url, headers).into())
    }

    fn post(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        // What a fetch sends always fits into memory.
        _: PostBodyDataKind,
    ) -> gix::error::Result<PostResponse<Lazy, Lazy, PostBody>> {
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

/// The headers of a response as lines, or the error gix expects for its status.
fn header_lines(url: &str, parts: &Parts) -> io::Result<Vec<u8>> {
    if parts.status == StatusCode::UNAUTHORIZED {
        // gix asks for credentials and tries again.
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            AuthenticationRequired {
                www_authenticate: parts
                    .headers
                    .get_all(WWW_AUTHENTICATE)
                    .iter()
                    .map(|value| value.as_bytes().into())
                    .collect(),
            },
        ));
    }
    if !parts.status.is_success() {
        // A redirect may have put credentials in it.
        let url = url.parse::<Uri>().unwrap_or_default();
        let host = url.authority().map_or("", |authority| {
            authority.as_str().rsplit('@').next().unwrap_or_default()
        });
        return Err(io::Error::other(format!(
            "Received HTTP status {} for {}://{host}{}",
            parts.status,
            url.scheme_str().unwrap_or_default(),
            url.path()
        )));
    }
    let mut lines = Vec::new();
    for (name, value) in &parts.headers {
        lines.extend_from_slice(name.as_str().as_bytes());
        lines.push(b':');
        lines.extend_from_slice(value.as_bytes());
        lines.push(b'\n');
    }
    Ok(lines)
}

/// Not from HTTPS to HTTP. `http.extraHeader` is for one origin only, while gix
/// drops the credentials itself for another one.
fn is_safe_redirect(from: &str, to: &str, has_extra_headers: bool) -> bool {
    let (Ok(from), Ok(to)) = (
        gix::url::parse(from.as_bytes().as_bstr()),
        gix::url::parse(to.as_bytes().as_bstr()),
    ) else {
        return false;
    };
    let same_origin = from.scheme == to.scheme
        && from.host() == to.host()
        && from.port_or_default() == to.port_or_default();
    same_origin
        || (!has_extra_headers && (to.scheme == Scheme::Https || from.scheme == Scheme::Http))
}

#[derive(Default)]
struct PostBody(Arc<Mutex<Vec<u8>>>);

impl Write for PostBody {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Reader = Box<dyn BufRead + Send>;

/// A reader that is opened when it is first read, and empty if that fails.
struct Lazy {
    open: Option<Box<dyn FnOnce() -> io::Result<Reader> + Send>>,
    reader: Reader,
}

impl Lazy {
    fn new(open: impl FnOnce() -> io::Result<Reader> + Send + 'static) -> Self {
        Self {
            open: Some(Box::new(open)),
            reader: Box::new(io::empty()),
        }
    }
}

impl BufRead for Lazy {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if let Some(open) = self.open.take() {
            self.reader = open()?;
        }
        self.reader.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.reader.consume(amt);
    }
}

impl Read for Lazy {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.fill_buf()?.read(buf)?;
        self.consume(read);
        Ok(read)
    }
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
