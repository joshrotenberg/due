//! Claude Code and Codex agents for [`regia`].
//!
//! regia drives a TUI agent through tmux and leaves perception to an
//! [`Agent`](regia::Agent) plugin. This crate holds the plugins for the
//! two coding agents, built on `due-session`, which reads their screens,
//! transcripts and process records.
//!
//! The building blocks are public for agents of the same family:
//!
//! - [`screen`] reads a screen with its attributes: the composer, the
//!   draft, dialogs, and whether the program is busy.
//! - [`transcript`] follows a transcript file as a turn's events.

mod claude;
mod codex;
pub mod screen;
pub mod transcript;

pub use claude::Claude;
pub use codex::Codex;
