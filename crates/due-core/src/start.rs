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
//! The helpers that run beside providers (`ps`, `lsof`, `tmux`, `git`) take
//! the gate in [`due_session::spawn`] while they start. A provider takes the
//! same gate here, after its turn, so a provider cannot be started while a
//! helper's pipe is being created, and a helper cannot be started while a
//! provider's is. The gate is held only until the child exists.
//!
//! The wrapper retries a start that fails with a busy executable for up to
//! three seconds, and the turn and the gate are held across those waits. The
//! retry has no hook for Due to release the gate between attempts. A helper
//! waits at most [`due_session::spawn::PATIENCE`] for the gate and then
//! starts anyway.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use tokio::sync::{Mutex as Turn, MutexGuard};

static STARTING: Turn<()> = Turn::const_new(());

/// The right to start a provider process, held until the process exists.
#[derive(Clone)]
pub(crate) struct Start(Arc<Mutex<Option<Held>>>);

/// The turn among providers and the gate shared with the helpers.
struct Held {
    _turn: MutexGuard<'static, ()>,
    _gate: due_session::spawn::Entry,
}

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
        let mut ready = pin!(async {
            let turn = turn.lock().await;
            // A helper holds the gate only while its child starts, unless a
            // wrapper retry is under way, so poll for it rather than block
            // the runtime.
            loop {
                if let Some(gate) = due_session::spawn::try_enter() {
                    return Held {
                        _turn: turn,
                        _gate: gate,
                    };
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        poll_fn(|cx| {
            if cancel.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            ready.as_mut().poll(cx).map(|held| Some(Self::hold(held)))
        })
        .await
    }

    fn hold(held: Held) -> Self {
        Self(Arc::new(Mutex::new(Some(held))))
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

    // The gate is shared with other tests, so a free turn can still wait a
    // moment for it. Poll until the start is ready.
    async fn settle<F: Future<Output = Option<Start>>>(
        future: std::pin::Pin<&mut F>,
        cx: &mut Context<'_>,
    ) -> std::task::Poll<Option<Start>> {
        let mut future = future;
        for _ in 0..5000 {
            if let std::task::Poll::Ready(value) = future.as_mut().poll(cx) {
                return std::task::Poll::Ready(value);
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        std::task::Poll::Pending
    }

    #[tokio::test]
    async fn a_start_waits_until_the_one_before_it_has_spawned_or_gone() {
        let mut idle = Context::from_waker(Waker::noop());
        let mut never = pin!(pending());

        let mut first = pin!(Start::wait(&TURN, never.as_mut()));
        let first = match settle(first.as_mut(), &mut idle).await {
            std::task::Poll::Ready(Some(start)) => start,
            _ => panic!("a free turn is taken at once"),
        };
        let observer = first.clone();

        let mut never = pin!(pending());
        let mut second = pin!(Start::wait(&TURN, never.as_mut()));
        assert!(second.as_mut().poll(&mut idle).is_pending());
        // The wrapper's spawn callback holds a clone and reports the spawn.
        observer.done();
        let second = match settle(second.as_mut(), &mut idle).await {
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
        let third = match settle(third.as_mut(), &mut idle).await {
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
        assert!(settle(fifth.as_mut(), &mut idle).await.is_ready());
        drop((first, observer));
    }

    // A helper's pipe is created while it holds the gate. Starting a
    // provider meanwhile would let the provider inherit that pipe for its
    // whole life, so the start must wait until the helper has spawned.
    #[tokio::test]
    async fn a_provider_start_waits_while_a_helper_holds_an_inheritable_pipe() {
        use std::time::Duration;

        let mut fds = [0; 2];
        let helper = loop {
            if let Some(entry) = due_session::spawn::try_enter() {
                break entry;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        // SAFETY: `fds` has room for the two descriptors. Plain `pipe` leaves
        // them inheritable, as the window on Darwin does.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);

        let turn: &'static Turn<()> = Box::leak(Box::new(Turn::const_new(())));
        let start = tokio::spawn(async move {
            let mut never = pin!(pending());
            Start::wait(turn, never.as_mut()).await.is_some()
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !start.is_finished(),
            "the start ran inside the helper's window"
        );

        // The helper has spawned and closed its pipe; the start proceeds.
        // SAFETY: both descriptors were opened above and are closed once.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        drop(helper);
        assert!(start.await.unwrap());
    }

    // The reverse direction: a helper waits while a provider is starting.
    #[tokio::test]
    async fn a_helper_waits_while_a_provider_is_starting() {
        use std::time::{Duration, Instant};

        let turn: &'static Turn<()> = Box::leak(Box::new(Turn::const_new(())));
        let mut never = pin!(pending());
        let start = Start::wait(turn, never.as_mut()).await.unwrap();
        let reporter = start.clone();
        let helper = std::thread::spawn(|| {
            let began = Instant::now();
            drop(due_session::spawn::enter());
            began.elapsed()
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        reporter.done();
        drop(start);
        let waited = helper.join().unwrap();
        assert!(waited >= Duration::from_millis(80), "waited {waited:?}");
    }
}
