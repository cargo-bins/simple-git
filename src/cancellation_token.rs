use std::sync::{
    atomic::{AtomicBool, Ordering::Relaxed},
    Arc, RwLock, RwLockReadGuard,
};

use derive_destructure2::destructure;

/// Token that can be used to cancel git operation.
#[derive(Clone, Debug, Default)]
pub struct GitCancellationToken(Arc<Inner>);

#[derive(Debug, Default)]
struct Inner {
    cancelled: AtomicBool,
    /// Held while the body of a response is polled.
    polling: RwLock<()>,
}

impl GitCancellationToken {
    /// Create a guard that cancel the git operation on drop.
    #[must_use = "You must assign the guard to a variable, \
otherwise it is equivalent to `GitCancellationToken::cancel()`"]
    pub fn cancel_on_drop(self) -> GitCancelOnDrop {
        GitCancelOnDrop(self)
    }

    /// Cancel the git operation.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Relaxed);
        // Wait for a poll that began before that.
        drop(self.0.polling.write());
    }

    /// Whether it has been cancelled, for blocking work around the git operation
    /// that should stop too.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Relaxed)
    }

    pub(super) fn get_atomic(&self) -> &AtomicBool {
        &self.0.cancelled
    }

    /// Hold the guard while polling, or stop if there is none, then it is
    /// cancelled. [`Self::cancel`] returns after the poll.
    pub(super) fn start_poll(&self) -> Option<RwLockReadGuard<'_, ()>> {
        let guard = self.0.polling.read().ok()?;
        (!self.is_cancelled()).then_some(guard)
    }
}

/// Guard used to cancel git operation on drop
#[derive(Debug, destructure)]
pub struct GitCancelOnDrop(GitCancellationToken);

impl Drop for GitCancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel()
    }
}
impl GitCancelOnDrop {
    /// Disarm the guard, return the token.
    pub fn disarm(self) -> GitCancellationToken {
        self.destructure().0
    }
}
