//! Start, drive and orchestrate TUI agent sessions through tmux.
//!
//! The crate is layered. Each layer is a handle over the one below it:
//!
//! - [`transport`]: one tmux control-mode client per server. Commands get
//!   framed replies, and tmux pushes notifications such as pane output.
//! - [`server`]: a private tmux server regia owns, opened again by name
//!   from any process.
//! - [`pane`]: raw terminal I/O on one pane: keys, text, paste, capture,
//!   state, and streams of output and changes.
//!
//! Agent, session and fleet layers build on these.

pub mod pane;
pub mod server;
pub mod transport;

pub use pane::{Pane, PaneError, Spawn};
pub use server::{Server, ServerError};
