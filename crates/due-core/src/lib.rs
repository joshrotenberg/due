//! Scoped, multi-provider delegation over native Claude and Codex wrappers.
//!
//! The default `resident` feature provides an asynchronous engine. Disabling it
//! leaves the shared provider and result types available. Enable `oneshot` to
//! execute individual foreground turns through the native wrappers.
//!
//! Start one-shot and resident workers on a long-lived Tokio runtime thread.
//! When a wrapper arms the Linux parent-death signal, the kernel kills the
//! provider if the thread that spawned it exits, even while the host process
//! is still running. Keep that thread alive for the worker's lifetime.
//!
//! Run a single turn on a Tokio runtime with I/O and time enabled.
//!
//! ```no_run
//! # #[cfg(feature = "oneshot")]
//! # {
//! use std::{future::pending, sync::Arc};
//! use due_core::{Provider, oneshot::{RunOptions, execute}};
//!
//! # async fn run() {
//! let options = RunOptions::new(Provider::Claude);
//! let result = execute(&options, "Summarize the project.", Arc::new(()), pending()).await;
//! println!("{:?}: {}", result.status, result.text);
//! # }
//! # }
//! ```
//!
//! Keep a resident worker under an engine, then shut down to settle it.
//!
//! ```no_run
//! # #[cfg(feature = "resident")]
//! # {
//! use due_core::{Assignment, Engine, Limits, Provider, WaitOptions, WorkerOptions};
//!
//! # async fn run() -> Result<(), due_core::Error> {
//! let engine = Engine::new(Limits::default())?;
//! let worker = WorkerOptions::new(Provider::Codex, ".");
//! let run = engine.spawn(Assignment::new(worker, "Summarize the project.")).await?;
//! let done = engine.wait(&[run], WaitOptions::default()).await?;
//! if let Some(result) = &done.runs[0].result {
//!     println!("{}", result.text);
//! }
//! engine.shutdown().await?;
//! # Ok(())
//! # }
//! # }
//! ```

#![warn(missing_docs)]

#[doc(hidden)]
pub mod diagnostics;
#[doc(hidden)]
pub mod provenance;
pub mod result;
pub mod types;

pub use types::{Access, Effort, Provider};

#[cfg(any(feature = "oneshot", feature = "resident"))]
#[path = "oneshot/access.rs"]
mod access;
#[cfg(any(feature = "oneshot", feature = "resident"))]
#[path = "oneshot/deny.rs"]
mod deny;
#[cfg(any(feature = "oneshot", feature = "resident"))]
mod environment;
#[cfg(any(feature = "oneshot", feature = "resident"))]
pub use environment::{max_worker_depth, worker_depth};
#[cfg(feature = "oneshot")]
pub mod oneshot;
#[cfg(any(feature = "oneshot", feature = "resident"))]
mod start;

#[cfg(any(feature = "oneshot", feature = "resident"))]
fn require_utf8_path(path: &std::path::Path, label: &str) -> Result<(), result::RunError> {
    if path.to_str().is_none() {
        return Err(result::RunError::invalid(format!(
            "{label} path must contain valid UTF-8; choose a UTF-8 path"
        )));
    }
    Ok(())
}

#[cfg(feature = "resident")]
mod core;
#[cfg(feature = "resident")]
pub use core::*;

// Temporary source-level bridge for Due's existing single-session RPC adapter.
#[cfg(feature = "resident")]
mod session;
#[cfg(feature = "resident")]
#[doc(hidden)]
pub mod legacy {
    pub use crate::session::{Manager, OpenOptions, PushQueue};
}
