//! One provider process is started at a time.
//!
//! On Darwin the standard library creates a child's pipes with `pipe` and
//! marks them close-on-exec in a second step. A process that another thread
//! starts between those steps, by `fork` or `posix_spawn`, inherits the pipe
//! and keeps it open for as long as it lives. A provider whose stdin leaked
//! this way does not see the end of its prompt until the other provider
//! exits, and one whose stdout leaked does not look finished until then.
//! Starting providers one at a time closes that window between them.
//!
//! It does not cover children started elsewhere in the process. A short
//! helper can still inherit a provider's pipe, but only until it exits.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;

use tokio::sync::{Mutex as Turn, MutexGuard};

static STARTING: Turn<()> = Turn::const_new(());

/// The right to start a provider process, held until the process exists.
#[derive(Clone)]
pub(crate) struct Start(Arc<Mutex<Option<MutexGuard<'static, ()>>>>);

impl Start {
    /// Wait until no other provider is being started.
    #[cfg(feature = "resident")]
    pub(crate) async fn begin() -> Self {
        let mut never = pin!(std::future::pending());
        match Self::wait(&STARTING, never.as_mut()).await {
            Some(start) => start,
            None => unreachable!("a pending future never cancels the wait"),
        }
    }

    /// As [`Start::begin`], giving up with `None` once `cancel` resolves, so
    /// a run cancelled while it waits never starts a provider.
    #[cfg(feature = "oneshot")]
    pub(crate) async fn begin_unless<C>(cancel: Pin<&mut C>) -> Option<Self>
    where
        C: Future<Output = ()>,
    {
        Self::wait(&STARTING, cancel).await
    }

    async fn wait<C>(turn: &'static Turn<()>, mut cancel: Pin<&mut C>) -> Option<Self>
    where
        C: Future<Output = ()>,
    {
        let mut lock = pin!(turn.lock());
        poll_fn(|cx| {
            if cancel.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            lock.as_mut().poll(cx).map(|guard| Some(Self::hold(guard)))
        })
        .await
    }

    fn hold(guard: MutexGuard<'static, ()>) -> Self {
        Self(Arc::new(Mutex::new(Some(guard))))
    }

    /// The process has been spawned, so its pipes are close-on-exec. Dropping
    /// every clone has the same effect, which covers a start that fails.
    pub(crate) fn done(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

#[cfg(test)]
mod tests {
    use std::future::{Future, pending, ready};
    use std::pin::pin;
    use std::task::{Context, Waker};

    use super::{Start, Turn};

    // Its own lock, so other tests in this binary that start providers
    // cannot hold it.
    static TURN: Turn<()> = Turn::const_new(());

    #[test]
    fn a_start_waits_until_the_one_before_it_has_spawned_or_gone() {
        let mut idle = Context::from_waker(Waker::noop());
        let mut never = pin!(pending());

        let mut first = pin!(Start::wait(&TURN, never.as_mut()));
        let first = match first.as_mut().poll(&mut idle) {
            std::task::Poll::Ready(Some(start)) => start,
            _ => panic!("a free turn is taken at once"),
        };
        let observer = first.clone();

        let mut never = pin!(pending());
        let mut second = pin!(Start::wait(&TURN, never.as_mut()));
        assert!(second.as_mut().poll(&mut idle).is_pending());
        // The wrapper's spawn callback holds a clone and reports the spawn.
        observer.done();
        let second = match second.as_mut().poll(&mut idle) {
            std::task::Poll::Ready(Some(start)) => start,
            _ => panic!("reporting the spawn frees the turn"),
        };

        // A start that fails never reports. Only the last clone to go frees
        // the turn.
        let clone = second.clone();
        let mut never = pin!(pending());
        let mut third = pin!(Start::wait(&TURN, never.as_mut()));
        assert!(third.as_mut().poll(&mut idle).is_pending());
        drop(second);
        assert!(third.as_mut().poll(&mut idle).is_pending());
        drop(clone);
        let third = match third.as_mut().poll(&mut idle) {
            std::task::Poll::Ready(Some(start)) => start,
            _ => panic!("dropping every clone frees the turn"),
        };

        // A cancelled wait gives up and does not take the turn later.
        let mut cancelled = pin!(ready(()));
        let mut fourth = pin!(Start::wait(&TURN, cancelled.as_mut()));
        assert!(matches!(
            fourth.as_mut().poll(&mut idle),
            std::task::Poll::Ready(None)
        ));
        drop(third);
        let mut never = pin!(pending());
        let mut fifth = pin!(Start::wait(&TURN, never.as_mut()));
        assert!(fifth.as_mut().poll(&mut idle).is_ready());
        drop((first, observer));
    }
}
