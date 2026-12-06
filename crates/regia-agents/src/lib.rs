//! Claude Code, Codex and shell agents for [`regia`].
//!
//! regia drives TUI agents through tmux and leaves perception to an
//! [`Agent`](regia::Agent) plugin: how to launch the program, what its
//! screen says, and where its turns are recorded. This crate holds the
//! plugins for Claude Code ([`Claude`]) and Codex ([`Codex`]), built on
//! `due-session`, which reads their screens, transcripts and process
//! records, and on `due-core`, which gives their access policy. Each
//! plugin carries its own options on its builder.
//!
//! ```no_run
//! use regia::{Fleet, Query, Server};
//! use regia_agents::{Claude, Codex, registry};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let server = Server::builder("agents").start().await?;
//! let fleet = Fleet::builder(server, registry()).build();
//! fleet.session("claude", Claude::new().effort("low")).cwd(".").start().await?;
//! fleet.session("codex", Codex::new()).cwd(".").start().await?;
//! // A new folder may show a trust dialog first; see screen::trust_choice.
//! let batch = fleet.submit(&Query::all().ready(), "Summarize the README.").await?;
//! for (name, outcome) in batch.all().await {
//!     println!("{name}: {:?}", outcome.map(|o| o.text));
//! }
//! fleet.shutdown().await?;
//! # Ok(())
//! # }
//! ```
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
pub use regia::agent::Shell;

/// A registry with [`Claude`], [`Codex`] and [`Shell`] at their defaults,
/// so that a fleet can open sessions of each kind that any process
/// started. A session opened through it uses the registered plugin's
/// options; a session the same fleet handle started keeps its own.
pub fn registry() -> regia::Registry {
    regia::Registry::new()
        .with(Claude::new())
        .with(Codex::new())
        .with(Shell::new())
}
