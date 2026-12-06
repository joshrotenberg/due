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
//! - [`agent`]: what one kind of TUI agent looks like: how to launch it,
//!   what its screen means, and where a turn's events come from. Agents
//!   perceive; the layers above act.
//!
//! - [`session`]: one agent program in one pane. Anyone may observe it;
//!   typing needs a [`Driver`], which holds a lease other processes see.
//! - [`turn`]: one submitted prompt and its events.
//!
//! - [`fleet`]: many sessions on one server, found from any process,
//!   selected by name, label or agent, and prompted together.

pub mod agent;
pub mod fleet;
pub mod pane;
pub mod server;
pub mod session;
pub mod transport;
pub mod turn;

pub use agent::{Agent, Shell, TurnSource};
pub use fleet::{Batch, Fleet, Query, Registry};
pub use pane::{Pane, PaneError, Spawn};
pub use server::{Server, ServerError};
pub use session::{AnySession, Driver, Refusal, Session, SessionError};
pub use turn::{Turn, TurnError, TurnRef};
