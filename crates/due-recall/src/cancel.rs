//! Cooperative cancellation for synchronous Recall operations. CLI calls have no stop signal.

use std::{cell::RefCell, sync::Arc, time::Duration};

use crate::index::IndexError;

pub(crate) type Stop = Arc<dyn Fn() -> bool + Send + Sync>;
pub(crate) const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

thread_local! {
    static STOP: RefCell<Option<Stop>> = const { RefCell::new(None) };
}

pub(crate) fn current() -> Option<Stop> {
    STOP.with(|slot| slot.borrow().clone())
}

/// Scope the signal to one synchronous call, including any SQLite callbacks on this thread.
/// Projection workers install the same signal on their own threads.
pub(crate) fn with_stop<T>(stop: Option<Stop>, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Stop>);
    impl Drop for Restore {
        fn drop(&mut self) {
            STOP.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(STOP.with(|slot| slot.replace(stop)));
    work()
}

pub(crate) fn stopped() -> bool {
    STOP.with(|slot| slot.borrow().as_ref().is_some_and(|stop| stop()))
}

pub(crate) fn check() -> Result<(), IndexError> {
    if stopped() {
        return Err(IndexError::Cancelled);
    }
    Ok(())
}

/// Keep SQLite's ordinary timeout for CLI calls. An MCP call can also interrupt a
/// lock wait or a long statement while it still owns the connection.
pub(crate) fn configure_sqlite(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    #[cfg(feature = "mcp")]
    if let Some(stop) = current() {
        conn.busy_handler(Some(retry_busy))?;
        return conn.progress_handler(1_000, Some(move || stop()));
    }
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT)
}

#[cfg(feature = "mcp")]
fn retry_busy(attempt: i32) -> bool {
    use std::{cell::Cell, time::Instant};

    thread_local! {
        static STARTED: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    if attempt == 0 {
        STARTED.set(Some(Instant::now()));
        tracing::debug!(target: "due_recall::mcp", "waiting for recall index lock");
    }
    let elapsed = STARTED
        .get()
        .map_or(Duration::ZERO, |start| start.elapsed());
    if stopped() || elapsed >= SQLITE_BUSY_TIMEOUT {
        return false;
    }
    std::thread::sleep(Duration::from_millis(10).min(SQLITE_BUSY_TIMEOUT - elapsed));
    !stopped()
}
