use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread,
};

use simple_git::{ConfigureHttpClient, GitError, GitReference, GitUrl, Repository};

/// Run `f` with an HTTP client that uses a proxy, and assert that the proxy
/// got the request for a host that doesn't exist.
fn assert_uses_the_proxy(
    f: impl FnOnce(GitUrl, ConfigureHttpClient) -> Result<(), GitError>,
) -> Vec<String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let request_line = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
        let request_line = lines.next().unwrap();
        let headers: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        (request_line, headers)
    });

    let url = "http://git.invalid/repo".parse().unwrap();
    f(
        url,
        Arc::new(move |builder| {
            builder.proxy(reqwest::Proxy::all(format!("http://{addr}")).unwrap())
        }),
    )
    .unwrap_err();
    // Don't wait forever if the proxy was not used.
    drop(TcpStream::connect(addr));

    let (request_line, headers) = request_line.join().unwrap();
    assert_eq!(
        request_line,
        "GET http://git.invalid/repo/info/refs?service=git-upload-pack HTTP/1.1"
    );
    headers
}

#[test]
fn shallow_clone_reference_uses_it() {
    let dir = tempfile::tempdir().unwrap();
    assert_uses_the_proxy(|url, configure_http| {
        Repository::shallow_clone_reference(
            url,
            dir.path(),
            GitReference::Tag("v1"),
            Some(configure_http),
            None,
        )
        .map(drop)
    });
}

#[test]
fn fetch_head_uses_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    assert_uses_the_proxy(|url, configure_http| {
        repo.fetch_head(url, true, Some(configure_http), None)
            .map(drop)
    });
}

#[test]
fn keeps_the_git_config() {
    let dir = tempfile::tempdir().unwrap();
    Repository::init(dir.path()).unwrap();
    let config = dir.path().join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("[http]\n\textraHeader = X-Test: 1\n");
    std::fs::write(&config, text).unwrap();
    let repo = Repository::open(dir.path()).unwrap();
    let headers = assert_uses_the_proxy(|url, configure_http| {
        repo.fetch_head(url, true, Some(configure_http), None)
            .map(drop)
    });
    assert!(
        headers.iter().any(|h| h.eq_ignore_ascii_case("x-test: 1")),
        "{headers:?}"
    );
}
