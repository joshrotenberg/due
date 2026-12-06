//! One agent program in one pane: observed by anyone, typed into by one
//! [`Driver`] at a time.
//!
//! A [`Session`] only observes. Typing needs a [`Driver`] from
//! [`Session::drive`], which holds a lease that other processes see.
//! Before each write the driver checks that no person has the keyboard
//! and that the program is alive; [`Driver::submit`] also checks the
//! program's status and the input area. A [`Refusal`] means nothing of
//! the prompt was typed.
//!
//! What a session needs to be opened again lives in options on its tmux
//! session, so [`Session::open`] works from any process.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use futures_util::stream::{BoxStream, StreamExt};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::Server;
use crate::agent::{
    Agent, AgentError, Choice, Draft, Event, Holder, LaunchCtx, Launched, Outcome, Status,
    TurnSource,
};
use crate::pane::{Attach, Capture, Keys, Pane, PaneError, Screen, Spawn};
use crate::server::SERVER_ENV;
use crate::turn::{Cancel, Turn, TurnError, TurnRef, WeakTurn};

pub(crate) const LEASE_DIR: &str = "leases";
pub(crate) const AGENT_OPTION: &str = "@regia-agent";
pub(crate) const CWD_OPTION: &str = "@regia-cwd";
pub(crate) const SESSION_ID_OPTION: &str = "@regia-session-id";
const HOLDER_OPTION: &str = "@regia-holder";
/// Labels as `name=value` pairs joined by commas, each part escaped.
pub(crate) const LABELS_OPTION: &str = "@regia-labels";
/// The last submitted turn, as a [`TurnRef`].
const TURN_OPTION: &str = "@regia-turn";
/// The prompt of a paste that no turn has accepted yet.
const PROMPT_OPTION: &str = "@regia-draft-prompt";
/// The text typed for that prompt.
const DRAFT_OPTION: &str = "@regia-draft";
/// Waits re-check the pane this often even without a notification.
const RECHECK: Duration = Duration::from_secs(1);
/// A lease that was just released can still look held for a moment.
const LEASE_WAIT: Duration = Duration::from_millis(250);
/// After an interrupt, how long a program that stopped working gets to
/// end the turn itself before it is ended as interrupted.
const CANCEL_GRACE: Duration = Duration::from_millis(300);
/// How long [`Turn::cancel`] waits before pressing the interrupt keys
/// again.
const INTERRUPT_AGAIN: Duration = Duration::from_secs(2);

/// How long the steps inside one action may take. Waits that the caller
/// controls, such as [`Turn::wait`], have no limit of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// For typed text to show in the input area, or for it to empty.
    pub draft: Duration,
    /// For the agent to accept a submitted prompt.
    pub accept: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            draft: Duration::from_secs(5),
            accept: Duration::from_secs(30),
        }
    }
}

/// Why nothing of the prompt was typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The program is not waiting for a prompt.
    NotReady(Status),
    /// Someone else has the keyboard or the lease.
    Held(Holder),
    /// The input area holds text regia did not type for this prompt.
    DraftConflict { screen: Screen },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotReady(status) => write!(f, "the program is not ready: {status:?}"),
            Self::Held(Holder::Person) => write!(f, "a person has the keyboard"),
            Self::Held(Holder::Lease { pid, .. }) => {
                write!(f, "process {pid} is driving the session")
            }
            Self::Held(Holder::Process { pid, kind }) => {
                write!(f, "{kind} process {pid} has the session open")
            }
            Self::DraftConflict { .. } => write!(f, "the input area holds other text"),
        }
    }
}

/// The step of a submit that failed after input may have arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Paste,
    Submit,
    Accept,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// Nothing of the prompt was typed.
    #[error("{0}")]
    Refused(Refusal),
    /// The prompt was typed and recorded, but not submitted. The next
    /// submit of the same prompt clears it and types it again.
    #[error("the prompt was typed but not submitted: {reason}")]
    NotSubmitted { reason: Refusal },
    /// The prompt was submitted, but the agent did not accept it in time.
    #[error("the agent did not accept the prompt")]
    NotAccepted { screen: Screen },
    /// Input may have arrived. Check the session before trying again.
    #[error("the {step:?} step failed; input may have arrived")]
    Indeterminate { step: Step },
    #[error("{0:?} was not found")]
    NotFound(String),
    #[error("the program exited at startup with status {code:?}")]
    ExitedAtStartup { code: Option<i32>, screen: Screen },
    #[error("a session named {0:?} already exists")]
    NameTaken(String),
    #[error("the session is for agent {found:?}, not {expected:?}")]
    WrongAgent {
        expected: String,
        found: Option<String>,
    },
    #[error("the turn belongs to session {found:?}, not {expected:?}")]
    OtherSession { expected: String, found: String },
    #[error(transparent)]
    Turn(#[from] TurnError),
    #[error("the fleet already has its limit of {max} sessions")]
    Limit { max: usize },
    #[error(transparent)]
    Server(#[from] crate::ServerError),
    #[error("the server has no state directory to keep leases in")]
    NoStateDir,
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error(transparent)]
    Pane(#[from] PaneError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<Refusal> for SessionError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// Who is at the keyboard besides regia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keyboard {
    /// A person is attached and can type.
    pub person: bool,
    /// People attached read-only.
    pub watchers: usize,
}

/// What [`Session::stop`] left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub session_id: Option<String>,
    pub exit: Option<i32>,
}

/// One agent session. `Session<A>` knows its agent's type; [`AnySession`]
/// does not. Clones share the same session.
pub struct Session<A: ?Sized + Agent = dyn Agent> {
    agent: Arc<A>,
    shared: Arc<Shared>,
    timing: Timing,
}

/// A session whose agent type is not known.
pub type AnySession = Session<dyn Agent>;

struct Shared {
    pane: Pane,
    cwd: PathBuf,
    session_id: StdMutex<Option<String>>,
    turns: Mutex<Box<dyn TurnSource>>,
    /// Weak, since a turn holds its session for [`Turn::cancel`].
    current: StdMutex<WeakTurn>,
}

impl<A: ?Sized + Agent> Clone for Session<A> {
    fn clone(&self) -> Self {
        Self {
            agent: self.agent.clone(),
            shared: self.shared.clone(),
            timing: self.timing,
        }
    }
}

impl<A: ?Sized + Agent> fmt::Debug for Session<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("agent", &self.agent.name())
            .field("name", &self.name())
            .field("pane", &self.shared.pane.id())
            .finish()
    }
}

impl Server {
    /// Start building a session named `name` that runs `agent`.
    pub fn session<A: Agent>(&self, name: impl Into<String>, agent: A) -> Starter<A> {
        Starter {
            server: self.clone(),
            agent,
            name: name.into(),
            cwd: None,
            resume: None,
            env: BTreeMap::new(),
            pass: SERVER_ENV.iter().map(|s| (*s).to_owned()).collect(),
            size: None,
            timing: Timing::default(),
            labels: BTreeMap::new(),
            fleet: None,
        }
    }
}

/// Settings for a new session.
pub struct Starter<A: Agent> {
    server: Server,
    agent: A,
    name: String,
    cwd: Option<PathBuf>,
    resume: Option<String>,
    env: BTreeMap<String, String>,
    pass: Vec<String>,
    size: Option<(u16, u16)>,
    timing: Timing,
    labels: BTreeMap<String, String>,
    fleet: Option<Arc<crate::fleet::Shared>>,
}

impl<A: Agent> Starter<A> {
    /// Attach a label, such as `role=review`. Labels are stored with the
    /// session and used to select sessions in a fleet.
    pub fn label(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(name.into(), value.into());
        self
    }

    pub(crate) fn in_fleet(mut self, fleet: Arc<crate::fleet::Shared>) -> Self {
        self.fleet = Some(fleet);
        self
    }

    /// The directory to start in. The default is the current directory.
    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Resume this agent session instead of starting a new one.
    pub fn resume(mut self, session_id: impl Into<String>) -> Self {
        self.resume = Some(session_id.into());
        self
    }

    /// Set a variable for the program. Wins over passed variables and
    /// the agent's own.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(name.into(), value.into());
        self
    }

    /// Pass these variables from this process, instead of the default
    /// set: `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE`, `LOGNAME`, `PATH`,
    /// `SHELL`, `TMPDIR` and `USER`.
    pub fn pass<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.pass = names.into_iter().map(Into::into).collect();
        self
    }

    pub fn size(mut self, columns: u16, rows: u16) -> Self {
        self.size = Some((columns, rows));
        self
    }

    pub fn timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// Start the program and wait until it has drawn its screen. A
    /// program that shows a dialog first is started: its status says so.
    /// One that exits first fails with
    /// [`SessionError::ExitedAtStartup`], and its session is ended.
    pub async fn start(self) -> Result<Session<A>, SessionError> {
        let (session, agent, fleet) = self.launch().await?;
        if let Status::Exited(code) = session.started().await? {
            let screen = session.capture().await.unwrap_or_default();
            let _ = session.shared.pane.kill().await;
            return Err(SessionError::ExitedAtStartup { code, screen });
        }
        if let Some(fleet) = &fleet {
            crate::fleet::register(fleet, session.clone().erase(), agent);
        }
        Ok(session)
    }

    /// Start the program without waiting for it to draw its screen. Its
    /// status is [`Status::Starting`] until it has: wait for that with
    /// [`Session::started`]. A program that exits first stays as an
    /// exited session until it is stopped or killed.
    pub async fn spawn(self) -> Result<Session<A>, SessionError> {
        let (session, agent, fleet) = self.launch().await?;
        if let Some(fleet) = &fleet {
            crate::fleet::register(fleet, session.clone().erase(), agent);
        }
        Ok(session)
    }

    /// Run the program in a new pane and record what opens the session
    /// again.
    async fn launch(self) -> Result<Launching<A>, SessionError> {
        let cwd = match self.cwd {
            Some(dir) => dir,
            None => std::env::current_dir()?,
        };
        let mut ctx = LaunchCtx::new(&cwd);
        if let Some(id) = &self.resume {
            if let Some(holder) = self.agent.in_use(id)? {
                return Err(Refusal::Held(holder).into());
            }
            ctx = ctx.resume(id.clone());
        }
        let launch = self.agent.launch(&ctx)?;

        let mut vars = BTreeMap::new();
        for name in &self.pass {
            if let Ok(value) = std::env::var(name) {
                vars.insert(name.clone(), value);
            }
        }
        vars.extend(launch.env.clone());
        vars.extend(self.env);
        if !found(&launch.program, vars.get("PATH").map(String::as_str)) {
            return Err(SessionError::NotFound(launch.program));
        }

        let mut spawn = Spawn::new(self.name.clone(), launch.program.clone())
            .args(launch.args.iter().cloned())
            .envs(vars)
            .cwd(&cwd);
        if let Some((columns, rows)) = self.size {
            spawn = spawn.size(columns, rows);
        }
        let reservation = match &self.fleet {
            Some(fleet) => Some(crate::fleet::reserve(fleet).await?),
            None => None,
        };
        let pane = self
            .server
            .spawn(spawn)
            .await
            .map_err(|error| match error {
                PaneError::NameTaken(name) => SessionError::NameTaken(name),
                other => other.into(),
            })?;
        drop(reservation);

        let created = match pane.state().await {
            Ok(state) => state.created,
            Err(error) => {
                let _ = pane.kill().await;
                return Err(error.into());
            }
        };
        let agent = Arc::new(self.agent);
        let session = Session::assemble(
            agent.clone(),
            pane,
            cwd,
            launch.session_id,
            created,
            self.timing,
        );
        if let Err(error) = session.record(&self.labels).await {
            let _ = session.shared.pane.kill().await;
            return Err(error);
        }
        Ok((session, agent, self.fleet))
    }
}

/// A launched session, its agent, and the fleet it starts in.
type Launching<A> = (Session<A>, Arc<A>, Option<Arc<crate::fleet::Shared>>);

impl<A: Agent> Session<A> {
    /// Open a session started earlier, by any process.
    pub async fn open(server: &Server, name: &str, agent: A) -> Result<Self, SessionError> {
        Self::open_arc(server, name, Arc::new(agent)).await
    }

    /// The same session, with its agent type forgotten.
    pub fn erase(self) -> AnySession {
        Session {
            agent: self.agent,
            shared: self.shared,
            timing: self.timing,
        }
    }
}

impl<A: ?Sized + Agent> Session<A> {
    pub(crate) async fn open_arc(
        server: &Server,
        name: &str,
        agent: Arc<A>,
    ) -> Result<Self, SessionError> {
        let pane = server.pane(name).await?;
        let found = pane.option(AGENT_OPTION).await?.map(|v| unescape(&v));
        if found.as_deref() != Some(agent.name()) {
            return Err(SessionError::WrongAgent {
                expected: agent.name().to_owned(),
                found,
            });
        }
        let cwd = pane
            .option(CWD_OPTION)
            .await?
            .map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let session_id = pane.option(SESSION_ID_OPTION).await?.map(|v| unescape(&v));
        let created = pane.state().await?.created;
        Ok(Self::assemble(
            agent,
            pane,
            cwd,
            session_id,
            created,
            Timing::default(),
        ))
    }

    fn assemble(
        agent: Arc<A>,
        pane: Pane,
        cwd: PathBuf,
        session_id: Option<String>,
        created: SystemTime,
        timing: Timing,
    ) -> Self {
        let turns = agent.turns(&Launched {
            session_id: session_id.clone(),
            cwd: cwd.clone(),
            pane: pane.clone(),
            created,
        });
        Self {
            agent,
            shared: Arc::new(Shared {
                pane,
                cwd,
                session_id: StdMutex::new(session_id),
                turns: Mutex::new(turns),
                current: StdMutex::new(WeakTurn::default()),
            }),
            timing,
        }
    }

    /// Store what [`Session::open`] needs in the tmux session.
    async fn record(&self, labels: &BTreeMap<String, String>) -> Result<(), SessionError> {
        let pane = &self.shared.pane;
        pane.set_option(AGENT_OPTION, &field(self.agent.name()))
            .await?;
        if !labels.is_empty() {
            pane.set_option(LABELS_OPTION, &format_labels(labels))
                .await?;
        }
        pane.set_option(CWD_OPTION, &self.shared.cwd.to_string_lossy())
            .await?;
        if let Some(id) = self.session_id() {
            pane.set_option(SESSION_ID_OPTION, &field(&id)).await?;
        }
        Ok(())
    }

    /// Use these step limits from now on, on this handle.
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// The tmux session name.
    pub fn name(&self) -> &str {
        self.shared.pane.session()
    }

    pub fn agent(&self) -> &A {
        &self.agent
    }

    pub fn cwd(&self) -> &Path {
        &self.shared.cwd
    }

    /// The labels the session was started with.
    pub async fn labels(&self) -> Result<BTreeMap<String, String>, SessionError> {
        let value = self.shared.pane.option(LABELS_OPTION).await?;
        Ok(value.map(|v| parse_labels(&v)).unwrap_or_default())
    }

    /// The same session with another handle on its agent.
    pub(crate) fn share<B: ?Sized + Agent>(&self, agent: Arc<B>) -> Session<B> {
        Session {
            agent,
            shared: self.shared.clone(),
            timing: self.timing,
        }
    }

    pub(crate) fn pane_id(&self) -> &str {
        self.shared.pane.id()
    }

    /// The agent's own id for the session, once it is known.
    pub fn session_id(&self) -> Option<String> {
        lock(&self.shared.session_id).clone()
    }

    /// What the program is doing now.
    pub async fn status(&self) -> Result<Status, SessionError> {
        let state = self.shared.pane.state().await?;
        if !state.alive {
            return Ok(Status::Exited(state.exit));
        }
        let screen = self.observe().await?;
        Ok(self.agent.classify(&screen))
    }

    /// The visible screen as text, without colors or attributes.
    pub async fn capture(&self) -> Result<Screen, SessionError> {
        Ok(self.shared.pane.capture(Capture::visible()).await?)
    }

    /// The screen as the agent reads it, which may keep attributes.
    async fn observe(&self) -> Result<Screen, SessionError> {
        Ok(self.shared.pane.capture(self.agent.capture()).await?)
    }

    /// Who besides regia is attached.
    pub async fn keyboard(&self) -> Result<Keyboard, SessionError> {
        let clients = self.shared.pane.clients().await?;
        let people = clients.iter().filter(|c| !c.control);
        Ok(Keyboard {
            person: people.clone().any(|c| !c.readonly),
            watchers: people.filter(|c| c.readonly).count(),
        })
    }

    /// The last turn submitted to this session, by this process or any
    /// other. It may be over. A turn from another process is read again
    /// as [`Session::turn`] reads it.
    pub async fn current_turn(&self) -> Result<Option<Turn>, SessionError> {
        if let Some(turn) = self.local_turn() {
            return Ok(Some(turn));
        }
        match self.last_turn().await? {
            Some(turn_ref) => Ok(Some(self.turn(&turn_ref).await?)),
            None => Ok(None),
        }
    }

    /// The name of the last turn submitted to this session.
    pub async fn last_turn(&self) -> Result<Option<TurnRef>, SessionError> {
        let value = self.shared.pane.option(TURN_OPTION).await?;
        Ok(value.and_then(|value| value.parse().ok()))
    }

    /// Get a turn back by name, such as one submitted before a restart or
    /// by another process. Its events are read again from its mark, as
    /// far as the agent's records allow.
    pub async fn turn(&self, turn_ref: &TurnRef) -> Result<Turn, SessionError> {
        if turn_ref.session() != self.name() {
            return Err(SessionError::OtherSession {
                expected: self.name().to_owned(),
                found: turn_ref.session().to_owned(),
            });
        }
        if let Some(turn) = self.local_turn()
            && turn.mark() == turn_ref.mark()
        {
            return Ok(turn);
        }
        let events = self.shared.turns.lock().await.events(turn_ref.mark());
        let turn = Turn::spawn(turn_ref.clone(), Vec::new(), events, Some(self.canceller()));
        *lock(&self.shared.current) = turn.downgrade();
        Ok(turn)
    }

    fn local_turn(&self) -> Option<Turn> {
        lock(&self.shared.current).upgrade()
    }

    fn canceller(&self) -> Arc<dyn Cancel> {
        Arc::new(self.clone())
    }

    /// Interrupt `turn` and wait for it to end, ending it as interrupted
    /// if the program stops working without ending it.
    async fn cancel_turn(&self, turn: &Turn) -> Result<Outcome, SessionError> {
        let driver = self.drive().await?;
        if let Some(outcome) = turn.outcome() {
            return Ok(outcome);
        }
        // An interrupt that lands between two commands can be lost, so it
        // is pressed again while the program keeps working.
        loop {
            driver.interrupt().await?;
            tokio::select! {
                result = turn.wait() => return Ok(result?),
                status = self.wait_status(Some(INTERRUPT_AGAIN), |s| !working(s)) => {
                    if !working(&status?) {
                        break;
                    }
                }
            }
        }
        if let Ok(result) = tokio::time::timeout(CANCEL_GRACE, turn.wait()).await {
            return Ok(result?);
        }
        turn.stop();
        Ok(turn.wait().await?)
    }

    /// Hand this terminal to the session until the person detaches.
    /// Blocks. While a person is attached writable, regia types nothing.
    pub fn attach(&self, mode: Attach) -> Result<(), SessionError> {
        Ok(self.shared.pane.attach(mode)?)
    }

    /// Wait until the program has drawn its screen, and return its
    /// status then: the first one that is not [`Status::Starting`]. A
    /// program that exited instead gives [`Status::Exited`].
    pub async fn started(&self) -> Result<Status, SessionError> {
        self.wait_status(None, |s| !matches!(s, Status::Starting))
            .await
    }

    /// Wait until the program is ready for a prompt. Fails with
    /// [`Refusal::NotReady`] if it shows a dialog, holds a draft or exits.
    pub async fn ready(&self) -> Result<(), SessionError> {
        let status = self
            .wait_status(None, |s| !matches!(s, Status::Starting | Status::Busy))
            .await?;
        match status {
            Status::Ready => Ok(()),
            other => Err(Refusal::NotReady(other).into()),
        }
    }

    /// Take the lease. Fails with [`Refusal::Held`] if another driver, in
    /// this process or another, has it.
    pub async fn drive(&self) -> Result<Driver<A>, SessionError> {
        let lease = self.lease().await?;
        Ok(Driver {
            session: self.clone(),
            _lease: lease,
        })
    }

    /// Take the lease, submit one prompt and release the lease.
    pub async fn submit(&self, prompt: &str) -> Result<Turn, SessionError> {
        self.drive().await?.submit(prompt).await
    }

    /// Ask the program to exit and wait for it, then end the session.
    /// Needs the lease. An agent with no quit keys is killed at once.
    /// Bound it with `tokio::time::timeout` and call [`Session::kill`] if
    /// the program does not exit.
    pub async fn stop(&self) -> Result<Stopped, SessionError> {
        let driver = self.drive().await?;
        let exit = match self.agent.quit() {
            Some(keys) => {
                driver.guard().await?;
                self.shared.pane.send(&keys).await?;
                self.shared.pane.exited().await?
            }
            None => None,
        };
        self.shared.pane.kill().await?;
        Ok(Stopped {
            session_id: self.session_id(),
            exit,
        })
    }

    /// End the session and its program now.
    pub async fn kill(&self) -> Result<(), SessionError> {
        Ok(self.shared.pane.kill().await?)
    }

    async fn lease(&self) -> Result<Lease, SessionError> {
        let server = self.shared.pane.server();
        let dir = server
            .state_dir()
            .ok_or(SessionError::NoStateDir)?
            .join(LEASE_DIR);
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{}.lock", self.name())))?;
        let began = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if began.elapsed() < LEASE_WAIT => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(TryLockError::WouldBlock) => {
                    let holder = self.shared.pane.option(HOLDER_OPTION).await?;
                    return Err(Refusal::Held(parse_holder(holder.as_deref())).into());
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.shared
            .pane
            .set_option(HOLDER_OPTION, &format!("{} {since}", std::process::id()))
            .await?;
        Ok(Lease { _file: file })
    }

    /// Wait until `done` accepts the status, or until `limit` passes, and
    /// return the last status seen.
    async fn wait_status(
        &self,
        limit: Option<Duration>,
        mut done: impl FnMut(&Status) -> bool,
    ) -> Result<Status, SessionError> {
        let deadline = limit.map(|limit| Instant::now() + limit);
        let mut changes = self.shared.pane.changes().await?;
        loop {
            let status = self.status().await?;
            if done(&status) || matches!(status, Status::Exited(_)) {
                return Ok(status);
            }
            if !next_change(&mut changes, deadline).await {
                return Ok(status);
            }
        }
    }

    /// Wait until `done` accepts the screen, or until `limit` passes.
    /// Returns whether it did, and the last screen.
    async fn wait_screen(
        &self,
        limit: Duration,
        mut done: impl FnMut(&Screen) -> bool,
    ) -> Result<(bool, Screen), SessionError> {
        let deadline = Some(Instant::now() + limit);
        let mut changes = self.shared.pane.changes().await?;
        loop {
            let screen = self.observe().await?;
            if done(&screen) {
                return Ok((true, screen));
            }
            if !next_change(&mut changes, deadline).await {
                return Ok((false, screen));
            }
        }
    }
}

impl<A: ?Sized + Agent> Cancel for Session<A> {
    fn cancel(&self, turn: Turn) -> BoxFuture<'static, Result<Outcome, SessionError>> {
        let session = self.clone();
        Box::pin(async move { session.cancel_turn(&turn).await })
    }
}

fn working(status: &Status) -> bool {
    matches!(status, Status::Busy | Status::Starting)
}

/// Wait for a change, at most [`RECHECK`] and never past `deadline`.
/// Returns false once the deadline has passed.
async fn next_change(changes: &mut BoxStream<'static, ()>, deadline: Option<Instant>) -> bool {
    let now = Instant::now();
    let wait = match deadline {
        Some(deadline) if deadline <= now => return false,
        Some(deadline) => (deadline - now).min(RECHECK),
        None => RECHECK,
    };
    if let Ok(None) = tokio::time::timeout(wait, changes.next()).await {
        // The stream has closed. Pace the checks instead of spinning.
        tokio::time::sleep(wait.min(Duration::from_millis(50))).await;
    }
    true
}

/// The lease on one session, held until dropped.
struct Lease {
    _file: File,
}

/// Types into a session while holding its lease. Dropping it releases
/// the lease; a submitted turn keeps running.
pub struct Driver<A: ?Sized + Agent = dyn Agent> {
    session: Session<A>,
    _lease: Lease,
}

impl<A: ?Sized + Agent> fmt::Debug for Driver<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Driver")
            .field("session", &self.session)
            .finish()
    }
}

impl<A: ?Sized + Agent> Driver<A> {
    pub fn session(&self) -> &Session<A> {
        &self.session
    }

    /// The raw pane. Writes through it skip every check.
    pub fn pane(&self) -> &Pane {
        &self.session.shared.pane
    }

    /// Press keys, after checking that no person has the keyboard and the
    /// program is alive.
    pub async fn send(&self, keys: &Keys) -> Result<(), SessionError> {
        self.guard().await?;
        Ok(self.pane().send(keys).await?)
    }

    /// Press the agent's interrupt keys.
    pub async fn interrupt(&self) -> Result<(), SessionError> {
        self.send(&self.session.agent.interrupt()).await
    }

    /// Pick an answer to the dialog the program shows.
    pub async fn answer(&self, choice: &Choice) -> Result<(), SessionError> {
        self.guard().await?;
        match self.session.status().await? {
            Status::Dialog(dialog) if dialog.choices.contains(choice) => {
                Ok(self.pane().send(&choice.keys).await?)
            }
            other => Err(Refusal::NotReady(other).into()),
        }
    }

    /// Empty the input area, whoever typed in it.
    pub async fn clear_draft(&self) -> Result<(), SessionError> {
        self.guard().await?;
        self.clear().await?;
        self.forget_draft().await;
        Ok(())
    }

    /// Submit a prompt and wait for the agent to accept it.
    ///
    /// The steps: check the keyboard, the program and its status; read
    /// the input area; mark the turn source; record the text to type;
    /// paste it; wait until the input area shows exactly that text; check
    /// the keyboard again; press the submit keys; wait for
    /// [`Event::Accepted`].
    ///
    /// If the input area holds a draft regia typed for the same prompt
    /// and never submitted, it is cleared and typed again. Any other text
    /// there is a [`Refusal::DraftConflict`].
    pub async fn submit(&self, prompt: &str) -> Result<Turn, SessionError> {
        let session = &self.session;
        let agent = &session.agent;
        if prompt.trim().is_empty() {
            return Err(PaneError::InvalidInput("the prompt is empty".into()).into());
        }
        self.guard().await?;
        let screen = session.observe().await?;
        let status = agent.classify(&screen);
        if let Some(turn) = session.local_turn().filter(|turn| !turn.is_over()) {
            if status != Status::Ready {
                return Err(Refusal::NotReady(Status::Busy).into());
            }
            // The program is waiting for input but the turn has not ended,
            // as when another process cancelled it. Give the record a
            // moment, then stop reading it.
            if tokio::time::timeout(CANCEL_GRACE, turn.wait())
                .await
                .is_err()
            {
                turn.stop();
                let _ = turn.wait().await;
            }
        }
        match status {
            Status::Ready => {}
            Status::Drafting(_) => match self.journal().await? {
                Some((journaled, typed))
                    if matches!(agent.draft(&screen, &typed), Draft::Exact | Draft::Partial) =>
                {
                    if journaled != prompt {
                        return Err(Refusal::DraftConflict {
                            screen: screen.without_ansi(),
                        }
                        .into());
                    }
                    self.clear().await?;
                }
                _ => {
                    return Err(Refusal::DraftConflict {
                        screen: screen.without_ansi(),
                    }
                    .into());
                }
            },
            other => return Err(Refusal::NotReady(other).into()),
        }

        let mut turns = session.shared.turns.lock().await;
        let mark = turns.mark(prompt).await?;
        let typed = agent.input(prompt, &mark);
        self.pane()
            .set_option(PROMPT_OPTION, &escape(prompt))
            .await?;
        self.pane()
            .set_option(DRAFT_OPTION, &escape(&typed))
            .await?;

        if self.pane().paste(&typed).await.is_err() {
            return Err(SessionError::Indeterminate { step: Step::Paste });
        }
        let (shown, screen) = session
            .wait_screen(session.timing.draft, |s| {
                agent.draft(s, &typed) == Draft::Exact
            })
            .await?;
        if !shown {
            return Err(SessionError::NotSubmitted {
                reason: Refusal::DraftConflict {
                    screen: screen.without_ansi(),
                },
            });
        }
        if let Err(SessionError::Refused(reason)) = self.guard().await {
            return Err(SessionError::NotSubmitted { reason });
        }
        if self.pane().send(&agent.submit()).await.is_err() {
            return Err(SessionError::Indeterminate { step: Step::Submit });
        }

        let mut events = turns.events(&mark);
        let mut seen = Vec::new();
        let accepted = tokio::time::timeout(session.timing.accept, async {
            while let Some(event) = events.next().await {
                let event = event?;
                let accepted = matches!(event, Event::Accepted { .. } | Event::Ended(_));
                seen.push(event);
                if accepted {
                    return Ok(true);
                }
            }
            Ok::<_, AgentError>(false)
        })
        .await;
        match accepted {
            Ok(Ok(true)) => {}
            Ok(Err(_)) => return Err(SessionError::Indeterminate { step: Step::Accept }),
            Ok(Ok(false)) | Err(_) => {
                let screen = session.capture().await.unwrap_or_default();
                return Err(SessionError::NotAccepted { screen });
            }
        }
        self.forget_draft().await;
        if let Some(id) = turns.session_id()
            && session.session_id().as_deref() != Some(id.as_str())
        {
            let _ = self.pane().set_option(SESSION_ID_OPTION, &field(&id)).await;
            *lock(&session.shared.session_id) = Some(id);
        }
        drop(turns);

        let turn_ref = TurnRef::new(session.name(), mark);
        let _ = self
            .pane()
            .set_option(TURN_OPTION, &turn_ref.to_string())
            .await;
        let turn = Turn::spawn(turn_ref, seen, events, Some(session.canceller()));
        *lock(&session.shared.current) = turn.downgrade();
        Ok(turn)
    }

    /// Refuse if a person has the keyboard or the program has exited.
    async fn guard(&self) -> Result<(), SessionError> {
        if self.session.keyboard().await?.person {
            return Err(Refusal::Held(Holder::Person).into());
        }
        let state = self.pane().state().await?;
        if !state.alive {
            return Err(Refusal::NotReady(Status::Exited(state.exit)).into());
        }
        Ok(())
    }

    /// Press the agent's clear keys and wait for an empty input area.
    async fn clear(&self) -> Result<(), SessionError> {
        let session = &self.session;
        self.pane().send(&session.agent.clear()).await?;
        let status = session
            .wait_status(Some(session.timing.draft), |s| *s == Status::Ready)
            .await?;
        match status {
            Status::Ready => Ok(()),
            Status::Drafting(_) => Err(Refusal::DraftConflict {
                screen: session.capture().await?,
            }
            .into()),
            other => Err(Refusal::NotReady(other).into()),
        }
    }

    /// The prompt and typed text of an unaccepted paste.
    async fn journal(&self) -> Result<Option<(String, String)>, SessionError> {
        let prompt = self.pane().option(PROMPT_OPTION).await?;
        let typed = self.pane().option(DRAFT_OPTION).await?;
        Ok(prompt
            .zip(typed)
            .map(|(prompt, typed)| (unescape(&prompt), unescape(&typed))))
    }

    async fn forget_draft(&self) {
        let _ = self.pane().unset_option(PROMPT_OPTION).await;
        let _ = self.pane().unset_option(DRAFT_OPTION).await;
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The lease holder recorded as `pid seconds`.
fn parse_holder(value: Option<&str>) -> Holder {
    let mut fields = value.unwrap_or_default().split(' ');
    let pid = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let since = fields
        .next()
        .and_then(|s| s.parse().ok())
        .map_or(UNIX_EPOCH, |secs| UNIX_EPOCH + Duration::from_secs(secs));
    Holder::Lease { pid, since }
}

/// Whether `program` names a file, directly or through `path`. Without
/// a `PATH` there is nothing to check against.
fn found(program: &str, path: Option<&str>) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    match path {
        Some(path) => path
            .split(':')
            .filter(|dir| !dir.is_empty())
            .any(|dir| Path::new(dir).join(program).is_file()),
        None => true,
    }
}

/// Text as a tmux option value: printable ASCII as it is, `%` and every
/// other byte as `%XX`.
fn escape(text: &str) -> String {
    escape_with(text, b"")
}

/// Text as one field of a value that `|`, `,` and `=` split.
pub(crate) fn field(text: &str) -> String {
    escape_with(text, b"|,=")
}

fn escape_with(text: &str, special: &[u8]) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if (0x20..0x7f).contains(&byte) && byte != b'%' && !special.contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn format_labels(labels: &BTreeMap<String, String>) -> String {
    labels
        .iter()
        .map(|(name, value)| format!("{}={}", field(name), field(value)))
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn parse_labels(value: &str) -> BTreeMap<String, String> {
    value
        .split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (unescape(name), unescape(value)))
        .collect()
}

pub(crate) fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_values_round_trip() {
        for text in ["plain", "100% done", "a\nb\r\tc", "héllo ✓", "%41", ""] {
            let escaped = escape(text);
            assert!(escaped.bytes().all(|b| (0x20..0x7f).contains(&b)));
            assert_eq!(unescape(&escaped), text);
        }
        assert_eq!(unescape("50%"), "50%");
    }

    #[test]
    fn labels_round_trip_with_separators_in_them() {
        let labels: BTreeMap<String, String> = [
            ("role".to_owned(), "review".to_owned()),
            ("odd,=|%".to_owned(), "a=b, c|d 100%".to_owned()),
        ]
        .into();
        let value = format_labels(&labels);
        assert!(!value.contains('|'));
        assert_eq!(parse_labels(&value), labels);
        assert!(parse_labels("").is_empty());
    }

    #[test]
    fn holders_are_parsed_from_the_option() {
        assert_eq!(
            parse_holder(Some("42 100")),
            Holder::Lease {
                pid: 42,
                since: UNIX_EPOCH + Duration::from_secs(100)
            }
        );
        assert_eq!(
            parse_holder(None),
            Holder::Lease {
                pid: 0,
                since: UNIX_EPOCH
            }
        );
    }

    #[test]
    fn programs_are_found_by_path_or_search() {
        assert!(found("/bin/sh", None));
        assert!(!found("/no/such/program", None));
        assert!(found("sh", Some("/nowhere::/bin")));
        assert!(!found("sh", Some("/nowhere")));
        assert!(found("anything", None));
    }
}
