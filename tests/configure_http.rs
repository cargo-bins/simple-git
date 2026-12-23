use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    thread,
};

use simple_git::{ConfigureHttpClient, GitError, GitReference, GitUrl, Repository};

/// Run `f` with an HTTP client that uses a proxy, and assert that the proxy
/// got the request for a host that doesn't exist.
fn assert_uses_the_proxy(f: impl FnOnce(GitUrl, ConfigureHttpClient) -> Result<(), GitError>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let request_line = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
        let request_line = lines.next().unwrap();
        lines.find(|line| line.is_empty());
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        request_line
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

    assert_eq!(
        request_line.join().unwrap(),
        "GET http://git.invalid/repo/info/refs?service=git-upload-pack HTTP/1.1"
    );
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
