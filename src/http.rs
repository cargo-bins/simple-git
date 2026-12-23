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
    Method, Request, Response, StatusCode,
};

/// Sends the requests of an HTTP(S) remote, instead of the client gix makes.
///
/// Of git's `http.*` config only `http.extraHeader` is used, all else, e.g.
/// the proxy, is up to the client.
pub trait HttpClient: Send + Sync {
    /// Send `request` and wait for the headers of the response, whatever its
    /// status is. Also returns the url that answered, after redirects.
    ///
    /// Redirects are to be followed, without sending `Authorization` to
    /// another host.
    ///
    /// The headers of `request` are marked sensitive, since any of them may
    /// have credentials, while its url never does.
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
    fn request(
        &self,
        method: Method,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> PostResponse<Headers, Body, PostBody> {
        let tail = url
            .strip_prefix(base_url)
            .expect("`base_url` is a prefix of `url`");
        let url = lock(&self.base_url)
            .as_deref()
            .map_or_else(|| url.to_owned(), |base_url| format!("{base_url}{tail}"));

        let mut header_map = HeaderMap::new();
        for line in headers {
            append_header(&mut header_map, line.as_ref());
        }
        for line in &self.extra_headers {
            append_header(&mut header_map, line);
        }

        let exchange = Arc::new(Mutex::new(Exchange {
            client: self.client.clone(),
            method,
            url,
            tail: tail.to_owned(),
            headers: header_map,
            request_body: Vec::new(),
            base_url: self.base_url.clone(),
            response_body: None,
        }));
        PostResponse {
            post_body: PostBody(exchange.clone()),
            headers: Headers {
                exchange: exchange.clone(),
                lines: None,
            },
            body: Body {
                exchange,
                reader: None,
            },
        }
    }
}

impl Http for Backend {
    type Headers = Headers;
    type ResponseBody = Body;
    type PostBody = PostBody;

    fn get(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::error::Result<GetResponse<Headers, Body>> {
        Ok(self.request(Method::GET, url, base_url, headers).into())
    }

    fn post(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        // What a fetch sends always fits into memory.
        _: PostBodyDataKind,
    ) -> gix::error::Result<PostResponse<Headers, Body, PostBody>> {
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

/// A request and its response, shared by the handles gix wants for each part.
///
/// gix writes the body of the request, then reads the headers of the response,
/// then its body, so the request is sent when the headers are first read.
struct Exchange {
    client: Arc<dyn HttpClient>,
    method: Method,
    url: String,
    /// What is after the base url in `url`.
    tail: String,
    headers: HeaderMap,
    request_body: Vec<u8>,
    base_url: Arc<Mutex<Option<String>>>,
    response_body: Option<HttpBody>,
}

impl Exchange {
    /// Send the request, and return the headers of the response as lines.
    fn send(&mut self) -> io::Result<Vec<u8>> {
        let mut request = Request::new(mem::take(&mut self.request_body));
        *request.method_mut() = self.method.clone();
        *request.uri_mut() = self.url.parse().map_err(io::Error::other)?;
        *request.headers_mut() = mem::take(&mut self.headers);

        let (url, response) = self.client.send(request)?;
        if url != self.url {
            *lock(&self.base_url) = Some(self.redirected_base_url(&url)?);
        }

        let (parts, body) = response.into_parts();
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
            return Err(io::Error::other(format!(
                "Received HTTP status {}",
                parts.status
            )));
        }
        self.response_body = Some(body);

        let mut lines = Vec::new();
        for (name, value) in &parts.headers {
            lines.extend_from_slice(name.as_str().as_bytes());
            lines.push(b':');
            lines.extend_from_slice(value.as_bytes());
            lines.push(b'\n');
        }
        Ok(lines)
    }

    /// As in git, a repository can only be redirected as a whole, and not from
    /// HTTPS to HTTP.
    fn redirected_base_url(&self, url: &str) -> io::Result<String> {
        url.strip_suffix(&*self.tail)
            .filter(|_| url.starts_with("https://") || self.url.starts_with("http://"))
            .map(ToOwned::to_owned)
            .ok_or_else(|| io::Error::other("refusing to follow the redirect of the repository"))
    }
}

struct PostBody(Arc<Mutex<Exchange>>);

impl Write for PostBody {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.0).request_body.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Headers {
    exchange: Arc<Mutex<Exchange>>,
    lines: Option<Cursor<Vec<u8>>>,
}

impl BufRead for Headers {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.lines.is_none() {
            // Not sent again if it fails.
            self.lines = Some(Cursor::default());
            self.lines = Some(Cursor::new(lock(&self.exchange).send()?));
        }
        self.lines.as_mut().unwrap().fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        if let Some(lines) = &mut self.lines {
            lines.consume(amt);
        }
    }
}

impl Read for Headers {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_buffered(self, buf)
    }
}

struct Body {
    exchange: Arc<Mutex<Exchange>>,
    reader: Option<BufReader<HttpBody>>,
}

impl BufRead for Body {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.reader.is_none() {
            self.reader = lock(&self.exchange)
                .response_body
                .take()
                .map(BufReader::new);
        }
        match &mut self.reader {
            Some(reader) => reader.fill_buf(),
            None => Ok(&[]),
        }
    }

    fn consume(&mut self, amt: usize) {
        if let Some(reader) = &mut self.reader {
            reader.consume(amt);
        }
    }
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_buffered(self, buf)
    }
}

fn read_buffered(reader: &mut impl BufRead, buf: &mut [u8]) -> io::Result<usize> {
    let read = reader.fill_buf()?.read(buf)?;
    reader.consume(read);
    Ok(read)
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
