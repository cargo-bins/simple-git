use std::mem::DropGuard;

use tokio_util::sync::CancellationToken;

/// Token that can be used to cancel git operation.
///
/// It is a [`CancellationToken`] of tokio-util: a clone of one, or a
/// [child](CancellationToken::child_token), can be turned into it, so that the
/// git operation is cancelled together with other work. Cancelling this also
/// cancels every clone of it, so use a child to cancel only the git operation.
#[derive(Clone, Debug, Default)]
pub struct GitCancellationToken(CancellationToken);

impl GitCancellationToken {
    /// Create a guard that cancel the git operation on drop.
    #[must_use = "You must assign the guard to a variable, \
otherwise it is equivalent to `GitCancellationToken::cancel()`"]
    pub fn cancel_on_drop(self) -> GitCancelOnDrop {
        GitCancelOnDrop(DropGuard::new(self, |token| token.cancel()))
    }

    /// Cancel the git operation.
    pub fn cancel(&self) {
        self.0.cancel();
    }

    /// Whether it has been cancelled, for blocking work around the git operation
    /// that should stop too.
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// What gix asks whether to stop.
    pub(super) fn should_interrupt(self) -> impl Fn() -> bool + Sync {
        move || self.is_cancelled()
    }
}

impl From<CancellationToken> for GitCancellationToken {
    fn from(token: CancellationToken) -> Self {
        Self(token)
    }
}

impl From<GitCancellationToken> for CancellationToken {
    fn from(token: GitCancellationToken) -> Self {
        token.0
    }
}

/// Guard used to cancel git operation on drop
#[derive(Debug)]
pub struct GitCancelOnDrop(DropGuard<GitCancellationToken, fn(GitCancellationToken)>);

impl GitCancelOnDrop {
    /// Disarm the guard, return the token.
    pub fn disarm(self) -> GitCancellationToken {
        DropGuard::dismiss(self.0)
    }
}
