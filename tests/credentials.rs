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
