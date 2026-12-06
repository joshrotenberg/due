//! Raw terminal I/O on one tmux pane.
//!
//! A [`Pane`] is the only pane of its own tmux session. It sends keys,
//! types and pastes text, captures the screen and reports pane state. It
//! makes no checks about who else is typing: that is the session layer's
//! job.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::stream::{self, BoxStream, StreamExt};
use tokio::sync::OnceCell;

use crate::Server;
use crate::server::{BUFFER_DIR, LAUNCH_DIR, new_token, valid_name, write_private};
use crate::transport::{Cmd, Notification, Transport, TransportError};

/// Output closer together than this is reported as one change.
const QUIET: Duration = Duration::from_millis(25);
/// A pane that never goes quiet is still reported this often.
const BUSY: Duration = Duration::from_millis(100);
/// Waits re-check the pane this often even without a notification.
const RECHECK: Duration = Duration::from_secs(1);
const SUBSCRIPTION: &str = "regia-state";
/// Variables `/bin/sh` sets on its own.
const SHELL_SET: [&str; 3] = ["OLDPWD", "PWD", "SHLVL"];
/// tmux shows control characters in format output as `_`, so fields are
/// split on `|`, with the one free-text field last.
const FIELD: char = '|';

#[derive(Debug, thiserror::Error)]
pub enum PaneError {
    /// The pane or its session no longer exists.
    #[error("the pane is gone")]
    Gone,
    #[error("a session named {0:?} already exists")]
    NameTaken(String),
    #[error("{0:?} is not a valid session name: use 1 to 64 letters, digits, '-' or '_'")]
    InvalidName(String),
    #[error("{0}")]
    InvalidInput(String),
    /// The server has no socket, so a terminal cannot attach to it.
    #[error("the server has no socket to attach a terminal to")]
    NoSocket,
    #[error(transparent)]
    Transport(TransportError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<TransportError> for PaneError {
    fn from(error: TransportError) -> Self {
        match &error {
            TransportError::Tmux { message, .. }
                if message.starts_with("can't find pane")
                    || message.starts_with("can't find session")
                    || message.starts_with("can't find window") =>
            {
                Self::Gone
            }
            _ => Self::Transport(error),
        }
    }
}

/// What to run in a new pane.
#[derive(Debug, Clone)]
pub struct Spawn {
    name: String,
    program: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: BTreeMap<String, String>,
    size: Option<(u16, u16)>,
}

impl Spawn {
    /// Run `program` in a new session named `name`.
    pub fn new(name: impl Into<String>, program: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            size: None,
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// The working directory. Defaults to this process's.
    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Add one variable. The program's environment is exactly these
    /// variables, plus `TERM` from tmux unless one is given here.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(name.into(), value.into());
        self
    }

    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env
            .extend(vars.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    /// The window size. Defaults to the server's.
    pub fn size(mut self, columns: u16, rows: u16) -> Self {
        self.size = Some((columns, rows));
        self
    }
}

/// Key names for `send-keys`, such as `Enter`, `C-c`, `Escape` or `y`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keys(Vec<String>);

impl Keys {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn key(mut self, name: impl Into<String>) -> Self {
        self.0.push(name.into());
        self
    }

    pub fn names(&self) -> &[String] {
        &self.0
    }

    fn check(&self) -> Result<(), PaneError> {
        if self.0.is_empty() {
            return Err(PaneError::InvalidInput("no keys to send".into()));
        }
        match self
            .0
            .iter()
            .find(|k| k.is_empty() || k.chars().any(|c| c.is_control() || c.is_whitespace()))
        {
            Some(bad) => Err(PaneError::InvalidInput(format!(
                "{bad:?} is not a key name; use names such as Enter, Space or C-c"
            ))),
            None => Ok(()),
        }
    }
}

impl<S: Into<String>, const N: usize> From<[S; N]> for Keys {
    fn from(names: [S; N]) -> Self {
        Self(names.into_iter().map(Into::into).collect())
    }
}

/// What to capture.
#[derive(Debug, Clone, Copy, Default)]
pub struct Capture {
    history: u32,
    ansi: bool,
    join: bool,
}

impl Capture {
    /// The visible screen.
    pub fn visible() -> Self {
        Self::default()
    }

    /// Also this many lines of scrollback above the screen.
    pub fn history(mut self, lines: u32) -> Self {
        self.history = lines;
        self
    }

    /// Keep colors and attributes as escape sequences.
    pub fn ansi(mut self) -> Self {
        self.ansi = true;
        self
    }

    /// Join lines the terminal wrapped, so each entry is one line as the
    /// program wrote it rather than one row.
    pub fn join(mut self) -> Self {
        self.join = true;
        self
    }
}

/// A captured screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Screen {
    /// One entry per row, including blank rows.
    pub lines: Vec<String>,
    /// Column and row of the cursor.
    pub cursor: (u16, u16),
    /// Columns and rows.
    pub size: (u16, u16),
}

impl Screen {
    /// The rows joined with newlines, without trailing blank rows.
    pub fn text(&self) -> String {
        let end = self
            .lines
            .iter()
            .rposition(|line| !line.trim().is_empty())
            .map_or(0, |i| i + 1);
        self.lines[..end].join("\n")
    }

    pub fn contains(&self, needle: &str) -> bool {
        self.lines.iter().any(|line| line.contains(needle))
    }

    /// The same screen with escape sequences removed, as a capture without
    /// [`Capture::ansi`] would give it.
    pub fn without_ansi(&self) -> Screen {
        Screen {
            lines: self.lines.iter().map(|line| strip_ansi(line)).collect(),
            ..self.clone()
        }
    }
}

/// `line` without escape sequences (CSI such as colors, OSC such as
/// hyperlinks and titles, character set selection) and without control
/// characters other than tab.
pub fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters up to a final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                // Character set selection takes one more character.
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                _ => {}
            },
            '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The state tmux reports for a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneState {
    /// The program is still running.
    pub alive: bool,
    /// The exit status once the program has exited, if tmux knows it.
    pub exit: Option<i32>,
    /// A tmux mode such as copy mode is showing.
    pub in_mode: bool,
    /// The program has turned bracketed paste on.
    pub bracketed_paste: bool,
    pub pid: Option<u32>,
    /// The foreground command, as tmux names it.
    pub command: String,
    pub cursor: (u16, u16),
    pub size: (u16, u16),
    /// When the pane's session was created, to the second.
    pub created: SystemTime,
}

/// A client attached to a pane's session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub name: String,
    pub readonly: bool,
    /// A control-mode client, such as regia's own watcher.
    pub control: bool,
}

/// How a terminal attaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attach {
    ReadOnly,
    Writable,
}

/// One pane, the only one in its tmux session. Cloning shares the
/// watcher started by [`Pane::output`] or [`Pane::changes`].
#[derive(Clone)]
pub struct Pane {
    server: Server,
    id: String,
    session: String,
    watcher: Arc<OnceCell<Arc<dyn Transport>>>,
}

impl std::fmt::Debug for Pane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pane")
            .field("id", &self.id)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Start `spawn` in a new session and return its pane.
    ///
    /// The program runs from a launch script in the state directory, so
    /// that environment values never appear in a process's arguments.
    pub async fn spawn(&self, spawn: Spawn) -> Result<Pane, PaneError> {
        if !valid_name(&spawn.name) || spawn.name.starts_with('_') {
            return Err(PaneError::InvalidName(spawn.name));
        }
        if let Some(bad) = spawn.env.keys().find(|name| !valid_variable(name)) {
            return Err(PaneError::InvalidInput(format!(
                "{bad:?} is not a valid environment variable name"
            )));
        }
        let dir = self.state_dir().ok_or_else(|| {
            PaneError::InvalidInput("the server has no state directory for launch scripts".into())
        })?;
        let cwd = match &spawn.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir()?,
        };
        let cwd = cwd.to_str().ok_or_else(|| {
            PaneError::InvalidInput("the working directory is not valid UTF-8".into())
        })?;

        let script = launch_path(dir, &spawn.name);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(script.parent().expect("a launch directory"))?;
        write_private(&script, &launch_script(&spawn))?;
        let script_arg = script.to_str().ok_or_else(|| {
            PaneError::InvalidInput("the state directory is not valid UTF-8".into())
        })?;

        let mut cmd = Cmd::new("new-session")
            .args(["-d", "-P", "-F", "#{pane_id}", "-s", &spawn.name])
            .args(["-c", &cwd.replace('#', "##")]);
        if let Some((columns, rows)) = spawn.size {
            cmd = cmd.args(["-x", &columns.to_string(), "-y", &rows.to_string()]);
        }
        let reply = match self.command(cmd.args(["/bin/sh", script_arg])).await {
            Ok(reply) => reply,
            Err(TransportError::Tmux { message, .. })
                if message.starts_with("duplicate session") =>
            {
                // The script belongs to the running session; keep it.
                return Err(PaneError::NameTaken(spawn.name));
            }
            Err(error) => {
                let _ = fs::remove_file(&script);
                return Err(error.into());
            }
        };
        Ok(Pane::new(
            self.clone(),
            reply.text().trim().to_owned(),
            spawn.name,
        ))
    }

    /// The pane of an existing session, such as one started by another
    /// process.
    pub async fn pane(&self, session: &str) -> Result<Pane, PaneError> {
        let reply = self
            .command(Cmd::new("display-message").args([
                "-p",
                "-t",
                &format!("={session}:"),
                &format!("#{{session_name}}{FIELD}#{{pane_id}}"),
            ]))
            .await?;
        // tmux answers for a session that does not exist with empty fields.
        let text = reply.text();
        match text.split_once(FIELD) {
            Some((name, id)) if name == session && id.starts_with('%') => Ok(Pane::new(
                self.clone(),
                id.trim().to_owned(),
                session.to_owned(),
            )),
            _ => Err(PaneError::Gone),
        }
    }
}

impl Pane {
    fn new(server: Server, id: String, session: String) -> Self {
        Self {
            server,
            id,
            session,
            watcher: Arc::new(OnceCell::new()),
        }
    }

    /// tmux's pane id, such as `%3`.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The name of the pane's session.
    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    /// Press keys by name.
    pub async fn send(&self, keys: &Keys) -> Result<(), PaneError> {
        keys.check()?;
        self.run(
            Cmd::new("send-keys")
                .args(["-t", &self.id, "--"])
                .args(keys.names()),
        )
        .await
    }

    /// Type text literally. Text with line breaks must be pasted.
    pub async fn type_text(&self, text: &str) -> Result<(), PaneError> {
        if text.contains(['\n', '\r']) {
            return Err(PaneError::InvalidInput(
                "typed text cannot contain line breaks; paste it instead".into(),
            ));
        }
        if text.is_empty() {
            return Ok(());
        }
        self.run(Cmd::new("send-keys").args(["-t", &self.id, "-l", "--", text]))
            .await
    }

    /// Paste text. If the program has turned bracketed paste on, the text
    /// arrives as one paste; line feeds are not turned into carriage
    /// returns.
    pub async fn paste(&self, text: &str) -> Result<(), PaneError> {
        let dir = match self.server.state_dir() {
            Some(dir) => dir.join(BUFFER_DIR),
            None => std::env::temp_dir(),
        };
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let name = format!("regia-{}", new_token()?);
        let file = dir.join(&name);
        write_private(&file, text)?;
        let path = file.to_str().map(str::to_owned);
        let result = async {
            let path = path.ok_or_else(|| {
                PaneError::InvalidInput("the buffer path is not valid UTF-8".into())
            })?;
            self.run(Cmd::new("load-buffer").args(["-b", &name, &path]))
                .await?;
            self.run(Cmd::new("paste-buffer").args(["-p", "-r", "-d", "-b", &name, "-t", &self.id]))
                .await
        }
        .await;
        let _ = fs::remove_file(&file);
        result
    }

    pub async fn capture(&self, capture: Capture) -> Result<Screen, PaneError> {
        let mut cmd = Cmd::new("capture-pane").args(["-p", "-t", &self.id]);
        if capture.ansi {
            cmd = cmd.arg("-e");
        }
        if capture.join {
            cmd = cmd.arg("-J");
        }
        if capture.history > 0 {
            cmd = cmd.args(["-S", &format!("-{}", capture.history)]);
        }
        let lines = self
            .server
            .command(cmd)
            .await
            .map_err(PaneError::from)?
            .lines;
        let state = self.state().await?;
        Ok(Screen {
            lines,
            cursor: state.cursor,
            size: state.size,
        })
    }

    pub async fn state(&self) -> Result<PaneState, PaneError> {
        let format = [
            "#{pane_id}",
            "#{pane_dead}",
            "#{pane_dead_status}",
            "#{pane_in_mode}",
            "#{bracket_paste_flag}",
            "#{pane_pid}",
            "#{cursor_x}",
            "#{cursor_y}",
            "#{pane_width}",
            "#{pane_height}",
            "#{session_created}",
            "#{pane_current_command}",
        ]
        .join(&FIELD.to_string());
        let reply = self
            .server
            .command(Cmd::new("display-message").args(["-p", "-t", &self.id, &format]))
            .await?;
        // tmux answers for a pane that no longer exists with empty fields.
        let text = reply.text();
        let Some(rest) = text
            .strip_prefix(self.id.as_str())
            .and_then(|rest| rest.strip_prefix(FIELD))
        else {
            return Err(PaneError::Gone);
        };
        parse_state(rest).ok_or_else(|| {
            PaneError::Transport(TransportError::Tmux {
                command: "display-message".into(),
                message: format!("unexpected pane state {:?}", reply.text()),
            })
        })
    }

    /// Clients attached to the pane's session, including regia's own
    /// watcher, which is a control client.
    pub async fn clients(&self) -> Result<Vec<Client>, PaneError> {
        let format = [
            "#{client_readonly}",
            "#{client_control_mode}",
            "#{client_name}",
        ]
        .join(&FIELD.to_string());
        let reply = self
            .server
            .command(Cmd::new("list-clients").args([
                "-t",
                &format!("={}", self.session),
                "-F",
                &format,
            ]))
            .await?;
        Ok(reply
            .lines
            .iter()
            .filter_map(|line| {
                let mut fields = line.splitn(3, FIELD);
                Some(Client {
                    readonly: fields.next()? == "1",
                    control: fields.next()? == "1",
                    name: fields.next()?.to_owned(),
                })
            })
            .collect())
    }

    pub async fn resize(&self, columns: u16, rows: u16) -> Result<(), PaneError> {
        self.run(Cmd::new("resize-window").args([
            "-t",
            &self.id,
            "-x",
            &columns.to_string(),
            "-y",
            &rows.to_string(),
        ]))
        .await
    }

    /// Run the program again in this pane with the same launch script,
    /// killing it first if it is still running.
    pub async fn respawn(&self) -> Result<(), PaneError> {
        let dir = self.server.state_dir().ok_or_else(|| {
            PaneError::InvalidInput("the server has no state directory for launch scripts".into())
        })?;
        let script = launch_path(dir, &self.session);
        let script = script.to_str().ok_or_else(|| {
            PaneError::InvalidInput("the state directory is not valid UTF-8".into())
        })?;
        self.run(Cmd::new("respawn-pane").args(["-k", "-t", &self.id, "/bin/sh", script]))
            .await
    }

    /// End the session and its program, and remove the launch script.
    pub async fn kill(&self) -> Result<(), PaneError> {
        let result = self
            .run(Cmd::new("kill-session").args(["-t", &format!("={}", self.session)]))
            .await;
        if let Some(dir) = self.server.state_dir() {
            let _ = fs::remove_file(launch_path(dir, &self.session));
        }
        result
    }

    /// Hand this terminal to the pane's session until the person detaches.
    /// Blocks, and needs a terminal on stdin.
    pub fn attach(&self, mode: Attach) -> Result<(), PaneError> {
        let socket = self.server.socket().ok_or(PaneError::NoSocket)?;
        let mut command = std::process::Command::new("tmux");
        command
            .args(socket.args())
            .args(["attach-session", "-t", &format!("={}", self.session)])
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        if mode == Attach::ReadOnly {
            command.arg("-r");
        }
        let status = command.status()?;
        if status.success() {
            Ok(())
        } else {
            Err(PaneError::Gone)
        }
    }

    /// Bytes the program writes, from now on. Starts this pane's watcher
    /// if it is not running yet.
    pub async fn output(&self) -> Result<BoxStream<'static, Vec<u8>>, PaneError> {
        let watcher = self.watcher().await?;
        let id = self.id.clone();
        Ok(watcher
            .notifications()
            .filter_map(move |n| {
                let data = match n {
                    Notification::Output { pane, data } if pane == id => Some(data),
                    _ => None,
                };
                async move { data }
            })
            .boxed())
    }

    /// One item each time the screen may have changed: output, a mode
    /// change, a resize or the program exiting. Bursts are coalesced. The
    /// stream ends when the session goes away.
    pub async fn changes(&self) -> Result<BoxStream<'static, ()>, PaneError> {
        let watcher = self.watcher().await?;
        let id = self.id.clone();
        let events = watcher
            .notifications()
            .filter_map(move |n| {
                let relevant = match &n {
                    Notification::Output { pane, .. } | Notification::PaneModeChanged { pane } => {
                        *pane == id
                    }
                    Notification::SubscriptionChanged { name, .. } => name == SUBSCRIPTION,
                    Notification::Lagged(_) => true,
                    _ => false,
                };
                async move { relevant.then_some(()) }
            })
            .boxed();
        Ok(coalesce(events, QUIET, BUSY))
    }

    /// Capture the screen until `ready` accepts it, and return that
    /// screen. Bound it with `tokio::time::timeout`.
    pub async fn wait_until(
        &self,
        mut ready: impl FnMut(&Screen) -> bool,
    ) -> Result<Screen, PaneError> {
        let mut changes = self.changes().await?;
        loop {
            let screen = self.capture(Capture::visible()).await?;
            if ready(&screen) {
                return Ok(screen);
            }
            next_change(&mut changes).await;
        }
    }

    /// Wait for the program to exit, and return its status if tmux knows
    /// it. The pane stays, showing the program's last screen.
    pub async fn exited(&self) -> Result<Option<i32>, PaneError> {
        let mut changes = self.changes().await?;
        loop {
            let state = self.state().await?;
            if !state.alive {
                return Ok(state.exit);
            }
            next_change(&mut changes).await;
        }
    }

    /// A user option of the pane's session, such as `@name`.
    pub async fn option(&self, name: &str) -> Result<Option<String>, PaneError> {
        let reply = self
            .server
            .command(Cmd::new("show-options").args(["-qv", "-t", &self.id, name]))
            .await?;
        let value = reply.text();
        Ok((!value.is_empty()).then_some(value))
    }

    pub async fn set_option(&self, name: &str, value: &str) -> Result<(), PaneError> {
        self.run(Cmd::new("set-option").args(["-t", &self.id, name, value]))
            .await
    }

    pub async fn unset_option(&self, name: &str) -> Result<(), PaneError> {
        self.run(Cmd::new("set-option").args(["-u", "-t", &self.id, name]))
            .await
    }

    async fn watcher(&self) -> Result<Arc<dyn Transport>, PaneError> {
        let watcher =
            self.watcher
                .get_or_try_init(|| async {
                    let watcher = self.server.attach_session(&self.session).await.map_err(
                        |error| match error {
                            TransportError::Closed {
                                reason: Some(reason),
                            } if reason.contains("can't find session") => PaneError::Gone,
                            other => PaneError::from(other),
                        },
                    )?;
                    let format = "#{pane_dead}:#{pane_in_mode}:#{pane_width}x#{pane_height}";
                    watcher
                        .command(
                            Cmd::new("refresh-client")
                                .args(["-B", &format!("{SUBSCRIPTION}:{}:{format}", self.id)]),
                        )
                        .await?;
                    Ok::<_, PaneError>(watcher)
                })
                .await?;
        Ok(watcher.clone())
    }

    async fn run(&self, cmd: Cmd) -> Result<(), PaneError> {
        self.server.command(cmd).await.map(drop).map_err(Into::into)
    }
}

/// Wait for a change, or [`RECHECK`] at most. A closed stream waits the
/// full interval, so the caller's next check reports the pane as gone.
async fn next_change(changes: &mut BoxStream<'static, ()>) {
    let _ = tokio::time::timeout(RECHECK, changes.next()).await;
}

/// Coalesce a burst of events into one item, emitted once events stop for
/// `quiet`, or after `busy` if they never stop.
fn coalesce(
    events: BoxStream<'static, ()>,
    quiet: Duration,
    busy: Duration,
) -> BoxStream<'static, ()> {
    stream::unfold(events, move |mut events| async move {
        events.next().await?;
        let began = tokio::time::Instant::now();
        loop {
            let left = busy.saturating_sub(began.elapsed());
            if left.is_zero() {
                break;
            }
            match tokio::time::timeout(quiet.min(left), events.next()).await {
                Ok(Some(())) => continue,
                Ok(None) | Err(_) => break,
            }
        }
        Some(((), events))
    })
    .boxed()
}

fn parse_state(text: &str) -> Option<PaneState> {
    let fields: Vec<&str> = text.splitn(11, FIELD).collect();
    let [
        dead,
        status,
        in_mode,
        paste,
        pid,
        cx,
        cy,
        w,
        h,
        created,
        command,
    ] = fields[..]
    else {
        return None;
    };
    let alive = dead != "1";
    Some(PaneState {
        alive,
        exit: if alive { None } else { status.parse().ok() },
        in_mode: in_mode == "1",
        bracketed_paste: paste == "1",
        pid: pid.parse().ok().filter(|&pid| pid != 0),
        command: command.to_owned(),
        cursor: (cx.parse().ok()?, cy.parse().ok()?),
        size: (w.parse().ok()?, h.parse().ok()?),
        created: UNIX_EPOCH + Duration::from_secs(created.parse().ok()?),
    })
}

fn launch_path(dir: &Path, session: &str) -> PathBuf {
    dir.join(LAUNCH_DIR).join(format!("{session}.sh"))
}

fn valid_variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// A script that re-runs itself under `env -i`, so the program sees only
/// the given variables and tmux's `TERM`, then execs the program. Values
/// live only in this file.
fn launch_script(spawn: &Spawn) -> String {
    let mut script = String::from(
        "#!/bin/sh\n\
         # Written by regia. Runs one program with exactly the variables below.\n\
         if [ \"${1-}\" != regia-clean ]; then\n\
         \texec /usr/bin/env -i TERM=\"${TERM-}\" /bin/sh \"$0\" regia-clean\n\
         fi\n",
    );
    for (name, value) in &spawn.env {
        script.push_str(&format!("export {name}={}\n", sh_quote(value)));
    }
    // The shell sets these itself, and bash exports SHLVL again on exec,
    // so env removes the ones the caller did not give.
    script.push_str("exec /usr/bin/env");
    for name in SHELL_SET {
        if !spawn.env.contains_key(name) {
            script.push_str(&format!(" -u {name}"));
        }
    }
    script.push_str(" --");
    for word in std::iter::once(&spawn.program).chain(&spawn.args) {
        script.push(' ');
        script.push_str(&sh_quote(word));
    }
    script.push('\n');
    script
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::transport::{Fake, Reply};

    fn fake_server(
        dir: &Path,
        handler: impl Fn(&Cmd) -> Result<Reply, TransportError> + Send + Sync + 'static,
    ) -> (Server, Arc<Fake>) {
        let fake = Arc::new(Fake::new(handler));
        let server = Server::with_transport("test", fake.clone(), Some(dir.to_owned()));
        (server, fake)
    }

    fn state_line(fields: [&str; 11]) -> String {
        fields.join(&FIELD.to_string())
    }

    #[tokio::test]
    async fn spawn_writes_a_private_launch_script_and_starts_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let (server, fake) = fake_server(dir.path(), |cmd| match cmd.name() {
            "new-session" => Ok(Reply::new(["%7"])),
            _ => Ok(Reply::default()),
        });
        let pane = server
            .spawn(
                Spawn::new("agent", "claude")
                    .args(["--model", "it's"])
                    .cwd("/work/#1")
                    .env("GH_TOKEN", "secret value")
                    .size(100, 30),
            )
            .await
            .unwrap();
        assert_eq!(pane.id(), "%7");
        assert_eq!(pane.session(), "agent");

        let script = dir.path().join("launch/agent.sh");
        let text = fs::read_to_string(&script).unwrap();
        assert!(text.contains("export GH_TOKEN='secret value'\n"), "{text}");
        assert!(
            text.ends_with(
                "exec /usr/bin/env -u OLDPWD -u PWD -u SHLVL -- 'claude' '--model' 'it'\\''s'\n"
            ),
            "{text}"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let commands = fake.commands();
        let args = commands[0].arguments();
        assert_eq!(commands[0].name(), "new-session");
        assert!(
            args.windows(2).any(|w| w == ["-c", "/work/##1"]),
            "{args:?}"
        );
        assert!(args.windows(2).any(|w| w == ["-x", "100"]), "{args:?}");
        assert_eq!(args[args.len() - 2], "/bin/sh");
        assert!(!args.iter().any(|a| a.contains("secret")), "{args:?}");
    }

    #[tokio::test]
    async fn spawn_refuses_bad_names_and_reports_taken_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (server, _) = fake_server(dir.path(), |_| {
            Err(TransportError::Tmux {
                command: "new-session".into(),
                message: "duplicate session: agent".into(),
            })
        });
        for bad in ["_regia", "a:b", "a.b", ""] {
            let error = server.spawn(Spawn::new(bad, "sh")).await.unwrap_err();
            assert!(
                matches!(error, PaneError::InvalidName(_)),
                "{bad:?}: {error:?}"
            );
        }
        let error = server
            .spawn(Spawn::new("agent", "sh").env("BAD-NAME", "x"))
            .await
            .unwrap_err();
        assert!(matches!(error, PaneError::InvalidInput(_)), "{error:?}");
        let error = server.spawn(Spawn::new("agent", "sh")).await.unwrap_err();
        assert!(matches!(error, PaneError::NameTaken(_)), "{error:?}");
    }

    #[tokio::test]
    async fn input_commands_target_the_pane() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = Arc::new(Mutex::new(None));
        let seen = loaded.clone();
        let (server, fake) = fake_server(dir.path(), move |cmd| {
            if cmd.name() == "load-buffer" {
                let path = &cmd.arguments()[2];
                *seen.lock().unwrap() = Some(fs::read_to_string(path).unwrap());
            }
            Ok(Reply::default())
        });
        let pane = Pane::new(server, "%3".into(), "agent".into());

        pane.send(&Keys::from(["Escape", "C-c"])).await.unwrap();
        pane.type_text("-n hi").await.unwrap();
        pane.paste("line one\nline two").await.unwrap();
        assert!(pane.type_text("a\nb").await.is_err());
        assert!(pane.send(&Keys::new()).await.is_err());
        assert!(pane.send(&Keys::from(["two words"])).await.is_err());

        let commands = fake.commands();
        let shown: Vec<_> = commands
            .iter()
            .map(|c| format!("{} {}", c.name(), c.arguments().join(" ")))
            .collect();
        assert_eq!(shown[0], "send-keys -t %3 -- Escape C-c");
        assert_eq!(shown[1], "send-keys -t %3 -l -- -n hi");
        assert!(
            shown[2].starts_with("load-buffer -b regia-"),
            "{}",
            shown[2]
        );
        assert!(
            shown[3].starts_with("paste-buffer -p -r -d -b regia-"),
            "{}",
            shown[3]
        );
        assert!(shown[3].ends_with("-t %3"), "{}", shown[3]);
        assert_eq!(shown.len(), 4);
        assert_eq!(
            loaded.lock().unwrap().as_deref(),
            Some("line one\nline two")
        );
        let left: Vec<_> = fs::read_dir(dir.path().join("buffers")).unwrap().collect();
        assert!(left.is_empty(), "buffer file left behind");
    }

    #[tokio::test]
    async fn capture_and_state_are_parsed() {
        let dir = tempfile::tempdir().unwrap();
        let (server, _) = fake_server(dir.path(), |cmd| match cmd.name() {
            "capture-pane" => Ok(Reply::new(["$ echo hi", "hi", "$", "", ""])),
            "display-message" => Ok(Reply::new([format!(
                "%3{FIELD}{}",
                state_line([
                    "0",
                    "",
                    "1",
                    "1",
                    "4242",
                    "2",
                    "2",
                    "80",
                    "24",
                    "1700000000",
                    "claude"
                ])
            )])),
            _ => Ok(Reply::default()),
        });
        let pane = Pane::new(server, "%3".into(), "agent".into());
        let screen = pane.capture(Capture::visible()).await.unwrap();
        assert_eq!(screen.text(), "$ echo hi\nhi\n$");
        assert_eq!(screen.cursor, (2, 2));
        assert_eq!(screen.size, (80, 24));
        assert!(screen.contains("echo hi"));

        let state = pane.state().await.unwrap();
        assert_eq!(
            state,
            PaneState {
                alive: true,
                exit: None,
                in_mode: true,
                bracketed_paste: true,
                pid: Some(4242),
                command: "claude".into(),
                cursor: (2, 2),
                size: (80, 24),
                created: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            }
        );
    }

    #[test]
    fn escape_sequences_are_stripped() {
        assert_eq!(
            strip_ansi("\x1b[1m\x1b[38;2;186;130;255m»\x1b[0m \x1b[2mAsk\x1b[0m"),
            "» Ask"
        );
        assert_eq!(
            strip_ansi("a\x1b]8;;https://x\x1b\\link\x1b]8;;\x07b\x1b(B"),
            "alinkb"
        );
        let screen = Screen {
            lines: vec!["\x1b[2mhint\x1b[0m".into(), "plain".into()],
            cursor: (1, 0),
            size: (80, 24),
        };
        let plain = screen.without_ansi();
        assert_eq!(plain.lines, ["hint", "plain"]);
        assert_eq!(plain.cursor, (1, 0));
    }

    #[test]
    fn dead_panes_report_their_status() {
        let state = parse_state(&state_line([
            "1", "3", "0", "0", "0", "0", "0", "80", "24", "0", "",
        ]))
        .unwrap();
        assert!(!state.alive);
        assert_eq!(state.exit, Some(3));
        assert_eq!(state.pid, None);
        assert!(parse_state("garbage").is_none());
    }

    #[tokio::test]
    async fn a_pane_tmux_answers_for_with_empty_fields_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (server, _) = fake_server(dir.path(), |_| Ok(Reply::new(["|||||||||||"])));
        let pane = Pane::new(server, "%3".into(), "agent".into());
        assert!(matches!(pane.state().await, Err(PaneError::Gone)));
    }

    #[tokio::test]
    async fn missing_panes_are_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (server, _) = fake_server(dir.path(), |cmd| {
            Err(TransportError::Tmux {
                command: cmd.name().into(),
                message: "can't find pane: %3".into(),
            })
        });
        let pane = Pane::new(server, "%3".into(), "agent".into());
        assert!(matches!(pane.state().await, Err(PaneError::Gone)));
        assert!(matches!(
            pane.send(&Keys::from(["Enter"])).await,
            Err(PaneError::Gone)
        ));
    }

    #[tokio::test]
    async fn clients_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (server, _) = fake_server(dir.path(), |_| {
            Ok(Reply::new([
                format!("0{FIELD}0{FIELD}/dev/ttys003"),
                format!("0{FIELD}1{FIELD}client|9"),
            ]))
        });
        let pane = Pane::new(server, "%3".into(), "agent".into());
        assert_eq!(
            pane.clients().await.unwrap(),
            [
                Client {
                    name: "/dev/ttys003".into(),
                    readonly: false,
                    control: false
                },
                Client {
                    name: "client|9".into(),
                    readonly: false,
                    control: true
                },
            ]
        );
    }

    #[tokio::test]
    async fn changes_follow_this_pane_only_and_coalesce() {
        let dir = tempfile::tempdir().unwrap();
        let (server, fake) = fake_server(dir.path(), |_| Ok(Reply::default()));
        let pane = Pane::new(server, "%3".into(), "agent".into());
        let mut changes = pane.changes().await.unwrap();
        let mut output = pane.output().await.unwrap();

        for chunk in [&b"a"[..], b"b", b"c"] {
            fake.notify(Notification::Output {
                pane: "%3".into(),
                data: chunk.to_vec(),
            });
        }
        fake.notify(Notification::Output {
            pane: "%4".into(),
            data: b"other".to_vec(),
        });
        assert_eq!(changes.next().await, Some(()));
        let quiet = tokio::time::timeout(Duration::from_millis(100), changes.next()).await;
        assert!(quiet.is_err(), "a burst produced more than one change");
        assert_eq!(output.next().await.as_deref(), Some(&b"a"[..]));
        assert_eq!(output.next().await.as_deref(), Some(&b"b"[..]));
        assert_eq!(output.next().await.as_deref(), Some(&b"c"[..]));

        fake.notify(Notification::PaneModeChanged { pane: "%3".into() });
        assert_eq!(changes.next().await, Some(()));
        assert!(fake.commands().iter().any(
            |c| c.name() == "refresh-client" && c.arguments()[1].starts_with("regia-state:%3:")
        ),);
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_pane_still_reports_changes() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let events = stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) });
        let mut changes = coalesce(events.boxed(), QUIET, BUSY);
        let feeder = tokio::spawn(async move {
            while tx.send(()).is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let began = tokio::time::Instant::now();
        assert_eq!(changes.next().await, Some(()));
        assert!(began.elapsed() <= BUSY + Duration::from_millis(20));
        feeder.abort();
    }

    #[test]
    fn variable_names_are_checked() {
        for good in ["A", "_x", "GH_TOKEN", "a1"] {
            assert!(valid_variable(good), "{good}");
        }
        for bad in ["", "1A", "A-B", "A B", "A=B"] {
            assert!(!valid_variable(bad), "{bad}");
        }
    }

    #[test]
    fn screen_text_drops_only_trailing_blank_rows() {
        let screen = Screen {
            lines: vec![
                "".into(),
                "a".into(),
                "  ".into(),
                "b".into(),
                "".into(),
                "   ".into(),
            ],
            ..Screen::default()
        };
        assert_eq!(screen.text(), "\na\n  \nb");
        assert_eq!(Screen::default().text(), "");
    }
}
