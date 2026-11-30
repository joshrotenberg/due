//! One provider process is started at a time.
//!
//! Where there is no `pipe2` (macOS), the standard library creates a child's
//! pipes and marks them close-on-exec in two steps. A process that another
//! thread forks between those steps inherits the pipe and keeps it open for
//! as long as it lives. A provider whose stdin leaked this way does not see
//! the end of its prompt until the other provider exits, and one whose
//! stdout leaked does not look finished until then. Starting providers one
//! at a time closes that window between them. A short-lived child started
//! elsewhere can still hold a pipe, but only until it exits.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Mutex as Turn, MutexGuard};

static STARTING: Turn<()> = Turn::const_new(());

/// The right to start a provider process, held until the process exists.
#[derive(Clone)]
pub(crate) struct Start(Arc<Mutex<Option<MutexGuard<'static, ()>>>>);

impl Start {
    /// Wait until no other provider is being started.
    pub(crate) async fn begin() -> Self {
        Self(Arc::new(Mutex::new(Some(STARTING.lock().await))))
    }

    /// The process has been spawned, so its pipes are close-on-exec. Dropping
    /// every clone has the same effect, which covers a start that fails.
    pub(crate) fn done(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Waker};

    use super::Start;

    #[test]
    fn a_start_waits_until_the_one_before_it_has_spawned_or_gone() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut idle = Context::from_waker(Waker::noop());

            let first = Start::begin().await;
            let observer = first.clone();
            let mut second = pin!(Start::begin());
            assert!(second.as_mut().poll(&mut idle).is_pending());
            // The wrapper's spawn callback holds a clone and reports the spawn.
            observer.done();
            let second = second.await;

            // A start that fails never reports: dropping every clone releases it.
            let mut third = pin!(Start::begin());
            assert!(third.as_mut().poll(&mut idle).is_pending());
            drop(second);
            third.await;
            drop((first, observer));
        });
    }
}
