//! Start, drive and orchestrate TUI agent sessions through tmux.
//!
//! The crate is layered. Each layer is a handle over the one below it:
//!
//! - [`transport`]: one tmux control-mode client per server. Commands get
//!   framed replies, and tmux pushes notifications such as pane output.
//! - [`server`]: a private tmux server regia owns, opened again by name
//!   from any process.
//!
//! Pane, agent, session and fleet layers build on these.

pub mod server;
pub mod transport;

pub use server::{Server, ServerError};
