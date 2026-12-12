//! A gate around starting a child process.
//!
//! Where there is no `pipe2` (macOS), the standard library creates a child's
//! pipes with `pipe` and marks them close-on-exec in a second step. A process
//! that another thread starts between those steps inherits the pipe and
//! holds it for as long as it lives, so the first child's caller does not see
//! end-of-output until the second child exits.
//!
//! Every child this process starts that has a pipe takes this gate while it
//! is being started: the helpers in this crate through [`output`], and the
//! provider processes in `due-core` through [`try_enter`]. The gate is held
//! only until the child exists, never while it runs.
//!
//! The gate is synchronous so that a blocking caller can use it. A caller
//! on an async runtime must not block on it for long, so [`enter`] gives up
//! after [`PATIENCE`] and goes ahead without the gate, which is the
//! behaviour before the gate existed.

use std::io;
use std::process::{Command, Output, Stdio};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long [`enter`] waits for the gate before it gives up.
pub const PATIENCE: Duration = Duration::from_secs(2);

static BUSY: Mutex<bool> = Mutex::new(false);
static FREE: Condvar = Condvar::new();

/// The right to start one child process. Dropping it releases the gate.
/// A value from [`enter`] that timed out holds nothing.
#[derive(Debug)]
pub struct Entry(bool);

impl Drop for Entry {
    fn drop(&mut self) {
        if self.0 {
            *BUSY.lock().unwrap_or_else(PoisonError::into_inner) = false;
            FREE.notify_one();
        }
    }
}

/// Take the gate if no child is being started now.
pub fn try_enter() -> Option<Entry> {
    let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    if *busy {
        return None;
    }
    *busy = true;
    Some(Entry(true))
}

/// Wait up to `patience` for the gate. After that the entry holds nothing.
pub fn enter_within(patience: Duration) -> Entry {
    let end = Instant::now() + patience;
    let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    while *busy {
        let Some(left) = end.checked_duration_since(Instant::now()) else {
            return Entry(false);
        };
        busy = FREE
            .wait_timeout(busy, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    *busy = true;
    Entry(true)
}

/// Wait up to [`PATIENCE`] for the gate.
pub fn enter() -> Entry {
    enter_within(PATIENCE)
}

/// Run `command` to completion and collect its output, as
/// [`Command::output`] does, holding the gate only while it starts.
pub fn output(command: &mut Command) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let entry = enter();
    let child = command.spawn();
    drop(entry);
    child?.wait_with_output()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;

    // The gate is process-wide, and these tests run beside others that use
    // it, so each waits for it rather than assuming it is free.
    fn take() -> Entry {
        loop {
            if let Some(entry) = try_enter() {
                return entry;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn the_gate_admits_one_start_at_a_time() {
        let held = take();
        assert!(try_enter().is_none());
        let (sent, received) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let entry = enter_within(Duration::from_secs(10));
            sent.send(()).unwrap();
            drop(entry);
        });
        assert!(received.recv_timeout(Duration::from_millis(100)).is_err());
        drop(held);
        received.recv_timeout(Duration::from_secs(10)).unwrap();
        waiter.join().unwrap();
    }

    #[test]
    fn a_wait_that_runs_out_holds_nothing() {
        let held = take();
        let late = enter_within(Duration::from_millis(10));
        drop(late);
        // Dropping the entry that timed out did not free the gate.
        assert!(try_enter().is_none());
        drop(held);
    }

    #[test]
    fn output_collects_what_the_child_printed() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf out; printf err >&2; exit 3"]);
        let output = output(&mut command).unwrap();
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
        assert_eq!(output.status.code(), Some(3));
    }
}
