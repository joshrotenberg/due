//! What one kind of TUI agent looks like from the outside.
//!
//! An [`Agent`] is a plugin that perceives: it says how to launch the
//! program, reads a captured screen and says what state the program is
//! in, and names the keys that interrupt, clear or quit it. It never
//! sends anything itself. The session layer does the acting, so every
//! agent gets the same checks before a key is pressed.
//!
//! A [`TurnSource`] reports what happens during one turn. It reads
//! whatever the agent leaves behind, such as a transcript file or marker
//! lines in the output, and turns it into [`Event`]s.

mod shell;

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

use crate::pane::{Capture, Keys, Pane, PaneError, Screen, Spawn};

pub use shell::Shell;

/// One kind of TUI agent, such as a coding agent or a plain shell.
pub trait Agent: Send + Sync + 'static {
    /// A short name for logs and errors, such as `shell`.
    fn name(&self) -> &str;

    /// The program to run for a new or resumed session.
    fn launch(&self, ctx: &LaunchCtx) -> Result<Launch, AgentError>;

    /// How to capture the screen that [`Agent::classify`] and
    /// [`Agent::draft`] read. The default is the visible screen as text.
    /// An agent that tells text apart by its attributes, such as a dim
    /// placeholder in an empty input area, asks for [`Capture::ansi`].
    /// Errors that carry a screen report it without escape sequences.
    fn capture(&self) -> Capture {
        Capture::visible()
    }

    /// What the program is doing, judged from its screen. Never returns
    /// [`Status::Exited`]: the session layer reports that from the pane.
    fn classify(&self, screen: &Screen) -> Status;

    /// How much of `typed` is in the program's input area. `typed` is the
    /// text as it was typed, that is the result of [`Agent::input`].
    fn draft(&self, screen: &Screen, typed: &str) -> Draft;

    /// The text to type for a prompt. The default types the prompt as it
    /// is. An agent whose turns are found by markers wraps the prompt in
    /// them here.
    fn input(&self, prompt: &str, mark: &Mark) -> String {
        let _ = mark;
        prompt.to_owned()
    }

    /// Keys that submit the typed prompt. The default is Enter.
    fn submit(&self) -> Keys {
        Keys::from(["Enter"])
    }

    /// Keys that stop the current turn.
    fn interrupt(&self) -> Keys;

    /// Keys that empty the input area.
    fn clear(&self) -> Keys;

    /// Keys that make the program exit, if it has a way to.
    fn quit(&self) -> Option<Keys>;

    /// The turn source for a launched session.
    fn turns(&self, launched: &Launched) -> Box<dyn TurnSource>;

    /// Who else is using an agent session id, if anyone. The default
    /// reports no one.
    fn in_use(&self, session_id: &str) -> Result<Option<Holder>, AgentError> {
        let _ = session_id;
        Ok(None)
    }
}

/// Reports the events of turns in one session.
pub trait TurnSource: Send {
    /// Note where the session is now, before `prompt` is submitted. The
    /// events of the turn that prompt starts are read from this point. A
    /// source that finds its record by the prompt, such as a transcript
    /// that only appears with the first prompt, keeps it here.
    fn mark(&mut self, prompt: &str) -> BoxFuture<'_, Result<Mark, AgentError>>;

    /// The events of the turn that started after `mark`, ending with
    /// [`Event::Ended`]. The stream may end without it if the session goes
    /// away.
    fn events(&mut self, mark: &Mark) -> BoxStream<'static, Result<Event, AgentError>>;

    /// The agent's own id for the session, once it is known.
    fn session_id(&self) -> Option<String> {
        None
    }
}

/// What a program is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The program has not drawn its input area yet.
    Starting,
    /// Waiting for input, with nothing typed.
    Ready,
    /// Waiting for input, with this text typed.
    Drafting(String),
    /// Working on a turn.
    Busy,
    /// Asking a question that needs an answer before it goes on.
    Dialog(Dialog),
    /// The program has exited, with its status if tmux knows it.
    Exited(Option<i32>),
}

/// A question the program is asking, such as a permission prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    /// The agent's name for this kind of question.
    pub kind: String,
    /// The question as shown.
    pub text: String,
    pub choices: Vec<Choice>,
}

/// One answer to a [`Dialog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    /// Keys that pick this answer.
    pub keys: Keys,
}

/// How much of the typed text is in the input area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Draft {
    /// The input area is empty.
    Absent,
    /// The input area holds exactly the typed text.
    Exact,
    /// The input area holds the start of the typed text.
    Partial,
    /// The input area holds something else, or cannot be read.
    Other,
}

/// Who holds an agent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    /// A person is attached to it.
    Person,
    /// A regia process holds its lease.
    Lease { pid: u32, since: SystemTime },
    /// Another process has it open, such as the agent run by hand.
    Process { pid: u32, kind: String },
}

/// What a launch is for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LaunchCtx {
    /// The directory the program starts in.
    pub cwd: PathBuf,
    /// An agent session id to resume, instead of starting a new one.
    pub resume: Option<String>,
}

impl LaunchCtx {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            resume: None,
        }
    }

    pub fn resume(mut self, session_id: impl Into<String>) -> Self {
        self.resume = Some(session_id.into());
        self
    }
}

/// How to start an agent's program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    /// Variables the agent needs, added to the ones the session passes.
    pub env: BTreeMap<String, String>,
    /// The agent session id, when the agent picks it before starting.
    pub session_id: Option<String>,
}

impl Launch {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            session_id: None,
        }
    }

    /// A pane spawn for this launch, with only the launch's own
    /// variables. The caller adds the rest, such as `PATH`.
    pub fn spawn(&self, name: impl Into<String>, cwd: &Path) -> Spawn {
        Spawn::new(name, self.program.clone())
            .args(self.args.iter().cloned())
            .envs(self.env.clone())
            .cwd(cwd)
    }
}

/// A started agent program.
#[derive(Debug, Clone)]
pub struct Launched {
    pub session_id: Option<String>,
    pub cwd: PathBuf,
    pub pane: Pane,
    /// When the program's session was started, to the second. A source
    /// opened later by another process gets the original start time.
    pub created: SystemTime,
}

/// A point in a session that a turn's events are read from. What it
/// holds depends on the agent, such as a transcript offset or a marker.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct Mark(String);

impl Mark {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Something that happened during a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// The agent took the prompt. Carries the prompt as the agent
    /// recorded it, when it records one.
    Accepted { prompt: Option<String> },
    /// The agent started working on it.
    Started,
    /// A piece of the reply.
    Text(String),
    /// The agent called a tool.
    Tool {
        id: String,
        name: String,
        input: String,
    },
    /// A tool call finished.
    ToolResult {
        id: String,
        output: String,
        error: bool,
    },
    /// The turn is over. Always the last event.
    Ended(Outcome),
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub end: End,
    /// The whole reply.
    pub text: String,
    /// Time from the mark to the end.
    pub took: Duration,
    pub session_id: Option<String>,
    /// An exit code, for agents that have one per turn.
    pub code: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The agent finished the turn.
    Ended,
    /// The turn was stopped before it finished.
    Interrupted,
    /// The record of the turn ended before the turn did.
    Lost,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("{agent} cannot {what}")]
    Unsupported { agent: String, what: String },
    #[error("unknown mark {0:?}")]
    UnknownMark(String),
    #[error(transparent)]
    Pane(#[from] PaneError),
    #[error(transparent)]
    Io(#[from] io::Error),
}
