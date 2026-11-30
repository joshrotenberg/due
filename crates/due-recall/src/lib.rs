//! Search and read local Claude Code and Codex session history.
//!
//! `due recall` and the optional MCP router use the functions in [`sessions`].
//!
//! ```no_run
//! use due_recall::{Ctx, index::SearchOpts, sessions};
//!
//! let ctx = Ctx::from_env();
//! let results = sessions::search(&ctx, &SearchOpts {
//!     query: "connection reset".into(),
//!     ..SearchOpts::default()
//! })?;
//! println!("{} matching sessions", results.sessions_matched);
//! # Ok::<(), due_recall::sessions::Error>(())
//! ```

pub mod archive;
mod cancel;
mod codex;
pub mod doctor;
mod env;
mod find;
pub mod index;
pub mod limits;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod output;
pub mod paths;
mod private;
mod provider;
pub mod revision;
pub mod sessions;
pub mod text;
pub mod timespec;
pub mod transcript;

/// The tracing target for indexing progress. The CLI prints it as plain lines on
/// stderr at a terminal or when enabled by `DUE_RECALL_PROGRESS`. The target
/// retains its original name so existing filters still match.
pub const PROGRESS: &str = "trovador::progress";

pub use archive::Provider;
pub use due_session::redact;
pub use env::env_var;
pub use limits::Limits;
pub use paths::Paths;
pub use sessions::Ctx;
