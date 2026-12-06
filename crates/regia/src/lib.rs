//! Start, drive and orchestrate TUI agent sessions through tmux.
//!
//! The crate is layered. Each layer is a handle over the one below it:
//!
//! - [`transport`]: one tmux control-mode client per server. Commands get
//!   framed replies, and tmux pushes notifications such as pane output.
//!
//! Server, pane, agent, session and fleet layers build on the transport.

pub mod transport;
