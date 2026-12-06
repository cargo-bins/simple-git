use std::process::Command;

use simple_git::{GitUrl, Repository};

/// gix puts the URL in the error for an invalid `http.*` git config value,
/// which must not include the password.
#[test]
fn transport_config_error_hides_credentials() {
    let local = tempfile::tempdir().unwrap();
    Repository::init(local.path()).unwrap();
    let status = Command::new("git")
        .args(["config", "http.version", "HTTP/9"])
        .current_dir(local.path())
        .status()
        .expect("failed to run git");
    assert!(status.success());
    let repo = Repository::open(local.path()).unwrap();

    for url in [
        "https://user:secret@127.0.0.1:9/repo.git",
        "https://secret@127.0.0.1:9/repo.git",
    ] {
        let url: GitUrl = url.parse().unwrap();
        let err = repo.fetch_head(url, true, None).unwrap_err();
        for msg in [err.to_string(), format!("{err:?}"), format!("{err:#}")] {
            assert!(!msg.contains("secret"), "{msg}");
            assert!(msg.contains("https://127.0.0.1:9/repo.git"), "{msg}");
        }
    }
}

/// gix refuses to send credentials over plain http before it connects, which
/// shows that the user name and password from the URL reached the transport.
#[test]
fn credentials_reach_the_transport() {
    for url in [
        "http://user:secret@127.0.0.1:9/repo.git",
        "http://secret@127.0.0.1:9/repo.git",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let err =
            Repository::shallow_clone_bare(url.parse().unwrap(), &dir.path().join("clone"), None)
                .unwrap_err();
        assert!(format!("{err:?}").contains("clear text"), "{err:?}");

        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let err = repo
            .fetch_head(url.parse().unwrap(), true, None)
            .unwrap_err();
        assert!(format!("{err:?}").contains("clear text"), "{err:?}");
    }
}

/// `url.<base>.insteadOf` never matched a URL with a user name before, and
/// must not send its credentials to another host now.
#[test]
fn rewritten_url_gets_no_credentials() {
    let dir = tempfile::tempdir().unwrap();
    Repository::init(dir.path()).unwrap();
    let status = Command::new("git")
        .args([
            "config",
            "url.http://127.0.0.1:9/.insteadOf",
            "http://example.com/",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let repo = Repository::open(dir.path()).unwrap();
    let err = repo
        .fetch_head(
            "http://user:secret@example.com/repo.git".parse().unwrap(),
            true,
            None,
        )
        .unwrap_err();
    let err = format!("{err:?}");
    assert!(err.contains("127.0.0.1:9"), "{err}");
    assert!(!err.contains("clear text"), "{err}");
}
