use std::{error::Error, fmt, io, panic, sync::Arc};

use gix::Error as GixError;
use thiserror::Error as ThisError;

#[derive(Debug, ThisError)]
#[error(transparent)]
pub struct GitError(Box<GixError>);

impl GitError {
    pub(crate) fn new(err: GixError) -> Self {
        Self(Box::new(err))
    }

    /// Take back the error of the [`HttpClient`](crate::HttpClient) that caused
    /// this one, as the client returned it, or `Err(self)` if there is none.
    pub fn into_http_client_error(self) -> Result<io::Error, Self> {
        let Some(HttpClientError(err)) = self.0.downcast_any_ref() else {
            return Err(self);
        };
        let err = err.clone();
        // It has the only other reference.
        drop(self);
        Ok(Arc::into_inner(err).unwrap())
    }
}

/// Carries the error of an [`HttpClient`](crate::HttpClient) through gix, which
/// only lends out the errors it has.
#[derive(Debug)]
pub(crate) struct HttpClientError(Arc<io::Error>);

impl HttpClientError {
    pub(crate) fn new(err: io::Error) -> Self {
        Self(Arc::new(err))
    }
}

impl fmt::Display for HttpClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Error for HttpClientError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.source()
    }
}

// GixError contains Box<dyn ...> without these bounds
// Error type doesn't have any state that can break anything
impl panic::UnwindSafe for GitError {}
impl panic::RefUnwindSafe for GitError {}

pub type GitUrlParseError = GitError;
