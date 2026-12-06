//! MCP tools for a regia fleet.
//!
//! [`Tools`] makes [tower-mcp](tower_mcp) tools out of a
//! [`Fleet`]. Serve them on their own with
//! [`Tools::router`], or add them to a host's router with
//! [`Tools::build`]. [`Plugins`] holds the agents a `start` call may name.
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use regia::{Fleet, Server, Shell};
//! use regia_mcp::{Plugins, Tools};
//!
//! let plugins = Plugins::new().with(Shell::new());
//! let server = Server::builder("agents").start().await?;
//! let fleet = Fleet::builder(server, plugins.registry()).build();
//! let router = Tools::new(fleet, plugins).router();
//! # let _ = router;
//! # Ok(())
//! # }
//! ```
//!
//! # Tools
//!
//! | tool | arguments | answers with |
//! |---|---|---|
//! | `start` | `name`, `plugin`, `cwd`, `labels`, `resume`, `timeout_ms` | the session |
//! | `list` | `names`, `labels`, `plugin`, `alive`, `ready` | `sessions` |
//! | `status` | `name` | the session, `keyboard`, `last_turn` |
//! | `capture` | `name`, `history` | the screen, as plain text |
//! | `stop` | `name`, `timeout_ms` | `name`, `session_id`, `exit`, `killed` |
//! | `kill` | `name` | `name`, `killed` |
//!
//! A session is an object with `name`, `plugin`, `cwd`, `labels`,
//! `session_id`, `alive`, `created` and `status`. A status has a `state`,
//! one of `starting`, `ready`, `drafting`, `busy`, `dialog` and `exited`,
//! and with it `draft`, `dialog` (`kind`, `text`, `choices`) or `exit`.
//!
//! # Results
//!
//! Every tool but `capture` answers with one JSON object, as structured
//! content and as text. A failed call sets `isError` and answers with
//! `{"error": {"kind": ..., "message": ...}}`, plus fields that depend on
//! the kind:
//!
//! | kind | meaning | fields |
//! |---|---|---|
//! | `invalid_input` | the arguments are wrong | |
//! | `not_found` | no session has that name | |
//! | `name_taken` | a session already has that name | |
//! | `unknown_plugin` | the session runs a plugin this server lacks | `plugin` |
//! | `program_not_found` | the plugin's program is not installed | |
//! | `exited_at_startup` | the program exited before drawing a screen | `exit`, `screen` |
//! | `timeout` | the wait ran out, and the work goes on | |
//! | `limit` | the server has its limit of sessions | `max` |
//! | `not_ready` | the program is not waiting for input | `status` |
//! | `held` | someone else has the keyboard or the session | `holder` |
//! | `draft_conflict` | the input area holds other text | `screen` |
//! | `unsupported` | the plugin cannot do this | |
//! | `failed` | tmux or the system failed | |

mod error;
mod plugins;
mod tools;
mod view;

use std::sync::Arc;

use regia::Fleet;
use tower_mcp::{McpRouter, Tool};

pub use plugins::Plugins;

use tools::App;

/// The regia tools for one fleet.
#[derive(Clone)]
pub struct Tools {
    app: Arc<App>,
    prefix: String,
}

impl Tools {
    /// Tools for `fleet`, whose `start` offers `plugins`. The fleet's
    /// registry should hold the same agents: build it from
    /// [`Plugins::registry`].
    pub fn new(fleet: Fleet, plugins: Plugins) -> Self {
        Self {
            app: Arc::new(App { fleet, plugins }),
            prefix: String::new(),
        }
    }

    /// Put `prefix` in front of every tool name, such as `regia_`, for a
    /// host whose router has tools of its own.
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// The tools, to add to a host's router with `McpRouter::tools`.
    ///
    /// # Panics
    ///
    /// If the prefix makes a name that is not a valid tool name.
    pub fn build(&self) -> Vec<Tool> {
        tools::tools(&self.app, &self.prefix)
    }

    /// How to use the tools, for a server's instructions.
    pub fn instructions(&self) -> String {
        let p = &self.prefix;
        format!(
            "regia starts and drives terminal programs, such as coding agents, in tmux sessions. \
             Start one with {p}start, naming a plugin. {p}list and {p}status say what each \
             session's program is doing: starting, ready, drafting, busy, dialog or exited. \
             {p}capture returns a session's screen. {p}stop asks the program to exit and \
             {p}kill ends it at once. A session keeps running when this server or its client \
             goes away. A failed call answers with an error that has a kind and a message."
        )
    }

    /// A server with these tools and nothing else.
    pub fn router(&self) -> McpRouter {
        McpRouter::new()
            .server_info("regia", env!("CARGO_PKG_VERSION"))
            .instructions(self.instructions())
            .tools(self.build())
    }
}
