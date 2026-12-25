use std::{
    error::Error,
    fmt,
    panic::{self, Location},
};

use gix::{
    error::{ClassificationMarker, Message},
    Error as GixError, Exn,
};
use thiserror::Error as ThisError;

use crate::redact_message;

#[derive(Debug, ThisError)]
#[error(transparent)]
pub struct GitError(Box<GixError>);

impl GitError {
    pub(crate) fn new(err: GixError) -> Self {
        Self(Box::new(err))
    }

    /// Find the first error of type `T` in the tree, also in an [`io::Error`](std::io::Error),
    /// e.g. what an [`HttpClient`](crate::HttpClient) put in the one it returned.
    pub fn downcast_any_ref<T: Error + 'static>(&self) -> Option<&T> {
        self.0.downcast_any_ref()
    }

    /// Convert the tree of errors, e.g. into that of another error library:
    /// `f` gets each error with what it returned for those that caused it, and
    /// what it returns for the root is returned.
    pub fn fold<T>(self, mut f: impl FnMut(GitErrorFrame, Vec<T>) -> T) -> T {
        fn inner<T>(mut exn: Exn, f: &mut impl FnMut(GitErrorFrame, Vec<T>) -> T) -> T {
            let children = exn.drain_children().map(|exn| inner(exn, f)).collect();
            f(GitErrorFrame(exn), children)
        }

        inner(self.0.into_exn(), &mut f)
    }
}

/// An error in the tree of a [`GitError`], without those that caused it, except
/// for its own [`source`](Error::source).
pub struct GitErrorFrame(Exn);

impl GitErrorFrame {
    /// The error itself, to downcast it.
    pub fn error(&self) -> &(dyn Error + 'static) {
        let err = self.0.frame().error();
        // Only a tag on its source, with the same message.
        err.downcast_ref::<ClassificationMarker>()
            .and_then(Error::source)
            .unwrap_or(err)
    }

    /// Where the error was raised.
    pub fn location(&self) -> &'static Location<'static> {
        self.0.frame().location()
    }
}

impl fmt::Debug for GitErrorFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for GitErrorFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let err = self.error();
        // It shows the rest of the config, which may have credentials.
        if let Some(err) = err.downcast_ref::<gix::config::parse::Error>() {
            return write!(f, "cannot parse line {}", err.line_number());
        }
        // Its `input` may be a value of the config, and its message have a url
        // of it.
        if let Some(err) = err.downcast_ref::<Message>() {
            let message = &*err.message;
            f.write_str(redact_message(message).as_deref().unwrap_or(message))?;
            return err
                .values
                .iter()
                .filter(|(key, _)| &***key != "input")
                .try_for_each(|(key, value)| write!(f, ", {key}={value}"));
        }
        fmt::Display::fmt(err, f)
    }
}

impl Error for GitErrorFrame {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // gix doesn't show these either, they only classify the error.
        self.error()
            .source()
            .filter(|err| !err.is::<ClassificationMarker>())
    }
}

// GixError contains Box<dyn ...> without these bounds
// Error type doesn't have any state that can break anything
impl panic::UnwindSafe for GitError {}
impl panic::RefUnwindSafe for GitError {}

pub type GitUrlParseError = GitError;

#[cfg(test)]
mod tests {
    use std::io;

    use gix::error::{message, tag, Class};

    use super::*;

    #[derive(Debug)]
    struct Classified;

    impl fmt::Display for Classified {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("b")
        }
    }

    impl Error for Classified {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(const { &ClassificationMarker::NOT_FOUND })
        }
    }

    #[test]
    fn folds_the_whole_tree() {
        let io_err = io::Error::from(io::ErrorKind::NotFound);
        // As gix does for a lock file, which must not show the error twice.
        let a = Exn::new(tag(io_err, Class::Retryable))
            .raise(message("a"))
            .erased();
        let b = Exn::new(Classified).erased();
        let err = GitError::new(Exn::raise_all([a, b], message("root")).into());

        let mut io_errors = 0;
        let tree = err.fold(|frame, children: Vec<String>| {
            assert_eq!(frame.location().file(), file!());
            assert!(frame.source().is_none());
            io_errors += usize::from(frame.error().is::<io::Error>());
            format!("{frame}{children:?}").replace('"', "")
        });
        assert_eq!(tree, "root[a[entity not found[]], b[]]");
        assert_eq!(io_errors, 1);
    }

    #[test]
    fn fold_hides_the_content_of_a_broken_config() {
        let dir = tempfile::tempdir().unwrap();
        crate::Repository::init(dir.path()).unwrap();
        // gix shows only 10 characters of the rest if it is UTF-8.
        let config = b"[core]\n[remote \"a\"\nurl = https://user:pass@example.com\n# \xff";
        std::fs::write(dir.path().join(".git/config"), config).unwrap();

        let err = crate::Repository::open(dir.path()).unwrap_err();
        let mut messages = Vec::new();
        err.fold(|frame, _: Vec<()>| messages.push(format!("{frame} {frame:?}")));
        assert_eq!(messages[0], "cannot parse line 2 cannot parse line 2");
        assert!(!messages.concat().contains("pass"), "{messages:?}");
    }

    #[test]
    fn fold_hides_the_values_of_the_config() {
        let fold =
            |err| GitError::new(err).fold(|frame, _: Vec<String>| format!("{frame} {frame:?}"));
        let err = message!("The url \"https://user:pa/ss@example.com\" failed to parse")
            .with_input("Authorization: token");
        let expected = "The url \"https://<redacted>@example.com\" failed to parse";
        assert_eq!(
            fold(err.validation_error()),
            format!("{expected} {expected}")
        );
        let err = message(
            "Credentials provided for \"https://a.b/c?token\" were not accepted by the remote",
        );
        let expected =
            "Credentials provided for \"https://a.b/c?<redacted>\" were not accepted by the remote";
        assert_eq!(
            fold(err.validation_error()),
            format!("{expected} {expected}")
        );
        let err = message(
            "Credentials provided for \"https://a.b/c?user=a@b&sig=token\" were not accepted by the remote",
        );
        let expected =
            "Credentials provided for \"https://<redacted>\" were not accepted by the remote";
        assert_eq!(
            fold(err.validation_error()),
            format!("{expected} {expected}")
        );
        let err = message("No commit matches v1@2").with("count", 1);
        assert_eq!(
            fold(err.validation_error()),
            "No commit matches v1@2, count=1 No commit matches v1@2, count=1"
        );
    }
}
