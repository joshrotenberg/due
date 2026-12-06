//! A private tmux server that regia owns.
//!
//! [`Server::builder`] starts a server, or opens one this state directory
//! started earlier, possibly in another process. Ownership is a random
//! token kept both in the server option `@regia-owner` and in the state
//! directory. Opening and killing compare the two, so regia never drives
//! or stops a server it did not start.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::Instant;

use crate::transport::{Cmd, ControlMode, Reply, Socket, Transport, TransportError};

/// The oldest tmux regia supports.
pub const MIN_TMUX: (u32, u32) = (3, 7);

/// The session the control client attaches to. It runs an idle loop and
/// keeps the server alive while no agent session exists.
pub const CONTROL_SESSION: &str = "_regia";

const OWNER_OPTION: &str = "@regia-owner";
const TOKEN_FILE: &str = "token";
const LOCK_FILE: &str = "lock";
/// Pane launch scripts, one per session.
pub(crate) const LAUNCH_DIR: &str = "launch";
/// Text staged for paste-buffer.
pub(crate) const BUFFER_DIR: &str = "buffers";
const IDLE: &str = "while :; do sleep 3600; done";
const STOP_WAIT: Duration = Duration::from_secs(5);
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// Variables the server process keeps. Panes get their own exact
/// environment, so the server needs only enough to run tmux and a shell.
pub(crate) const SERVER_ENV: &[&str] = &[
    "HOME", "LANG", "LC_ALL", "LC_CTYPE", "LOGNAME", "PATH", "SHELL", "TMPDIR", "USER",
];

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("tmux was not found on PATH")]
    TmuxNotFound,
    #[error("regia needs tmux {}.{} or newer, found {found:?}", MIN_TMUX.0, MIN_TMUX.1)]
    UnsupportedTmux { found: String },
    #[error("{0:?} is not a valid server name: use 1 to 64 letters, digits, '-' or '_'")]
    InvalidName(String),
    #[error("a tmux server named {name:?} is already running")]
    AlreadyRunning { name: String },
    #[error("no tmux server named {name:?} is running")]
    NotRunning { name: String },
    /// A server is running at the socket, but its owner token does not
    /// match this state directory's.
    #[error("the tmux server named {name:?} belongs to another owner")]
    Foreign { name: String },
    /// Another process holds the state directory's lock.
    #[error("another process is starting or stopping the server named {name:?}")]
    Busy { name: String },
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A handle to a running tmux server. Cloning shares the control client.
/// Dropping the last handle detaches it and leaves the server running.
#[derive(Clone)]
pub struct Server {
    inner: Arc<Inner>,
}

struct Inner {
    name: String,
    socket: Option<Socket>,
    state_dir: Option<PathBuf>,
    token: Option<String>,
    transport: Arc<dyn Transport>,
}

/// Settings for starting or opening a server.
#[derive(Debug, Clone)]
pub struct Builder {
    name: String,
    socket: Option<Socket>,
    state_dir: Option<PathBuf>,
    size: (u16, u16),
}

impl std::fmt::Debug for Server {
    // The owner token is left out.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.inner.name)
            .field("socket", &self.inner.socket)
            .field("state_dir", &self.inner.state_dir)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Settings for the server named `name`. The default socket is
    /// `tmux -L regia-<name>`, and the default state directory is
    /// `$XDG_STATE_HOME/regia/servers/<name>`.
    pub fn builder(name: impl Into<String>) -> Builder {
        Builder {
            name: name.into(),
            socket: None,
            state_dir: None,
            size: (132, 44),
        }
    }

    /// A server reached through `transport`, with no socket or owner
    /// token. For tests and custom transports. Pane launch scripts go in
    /// `state_dir`. [`Server::attach_session`] returns `transport` itself,
    /// and [`Server::kill`] only sends `kill-server` and removes the files
    /// regia wrote.
    pub fn with_transport(
        name: impl Into<String>,
        transport: Arc<dyn Transport>,
        state_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                name: name.into(),
                socket: None,
                state_dir,
                token: None,
                transport,
            }),
        }
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn socket(&self) -> Option<&Socket> {
        self.inner.socket.as_ref()
    }

    pub fn state_dir(&self) -> Option<&Path> {
        self.inner.state_dir.as_deref()
    }

    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.inner.transport
    }

    /// Run one tmux command on this server.
    pub async fn command(&self, cmd: Cmd) -> Result<Reply, TransportError> {
        self.inner.transport.command(cmd).await
    }

    /// A separate control client attached to `session`. tmux reports pane
    /// output and pane subscriptions only to clients attached to the
    /// pane's session.
    pub async fn attach_session(
        &self,
        session: &str,
    ) -> Result<Arc<dyn Transport>, TransportError> {
        match &self.inner.socket {
            Some(socket) => Ok(Arc::new(ControlMode::attach(socket, session).await?)),
            None => Ok(self.inner.transport.clone()),
        }
    }

    /// A server option's value, or `None` if it is unset or empty.
    pub async fn option(&self, name: &str) -> Result<Option<String>, TransportError> {
        let reply = self
            .command(Cmd::new("show-options").args(["-sqv", name]))
            .await?;
        let value = reply.text();
        Ok((!value.is_empty()).then_some(value))
    }

    pub async fn set_option(&self, name: &str, value: &str) -> Result<(), TransportError> {
        self.command(Cmd::new("set-option").args(["-s", name, value]))
            .await
            .map(drop)
    }

    /// Stop the server and every session on it, then remove its socket
    /// file and the state this crate wrote. Commands on any handle fail
    /// afterwards.
    pub async fn kill(&self) -> Result<(), ServerError> {
        let inner = &self.inner;
        let _lock = match &inner.state_dir {
            Some(dir) => Some(lock(dir, &inner.name).await?),
            None => None,
        };
        if let Some(token) = &inner.token {
            check_owner(inner.transport.as_ref(), token, &inner.name).await?;
        }
        // tmux can leave its socket file behind. Note the file before the
        // server goes, so that a newer server's socket is never removed.
        let socket_file = match inner
            .transport
            .command(Cmd::new("display-message").args(["-p", "#{socket_path}"]))
            .await
        {
            Ok(reply) => SocketFile::find(Path::new(&reply.text())),
            Err(_) => None,
        };
        match inner.transport.command(Cmd::new("kill-server")).await {
            Ok(_) | Err(TransportError::Closed { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(socket) = &inner.socket {
            let began = Instant::now();
            // A server that is shutting down can answer with errors.
            while alive(socket).await.unwrap_or(true) {
                if began.elapsed() >= STOP_WAIT {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("the tmux server named {:?} did not stop", inner.name),
                    )
                    .into());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        if let Some(file) = socket_file {
            file.remove();
        }
        if let Some(dir) = &inner.state_dir {
            for name in [LAUNCH_DIR, BUFFER_DIR, crate::session::LEASE_DIR] {
                match fs::remove_dir_all(dir.join(name)) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(error.into());
                    }
                    _ => {}
                }
            }
            for name in [TOKEN_FILE, LOCK_FILE, crate::fleet::START_LOCK] {
                remove_if_present(&dir.join(name))?;
            }
            // Leave the directory if someone else put files in it.
            let _ = fs::remove_dir(dir);
        }
        Ok(())
    }
}

impl Builder {
    pub fn socket(mut self, socket: Socket) -> Self {
        self.socket = Some(socket);
        self
    }

    /// The directory for this server's own state. regia creates it, and
    /// removes it on [`Server::kill`] if nothing else is in it.
    pub fn state_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(dir.into());
        self
    }

    /// The size of new windows.
    pub fn default_size(mut self, columns: u16, rows: u16) -> Self {
        self.size = (columns, rows);
        self
    }

    /// Start a new server. Fails if one is already running at the socket.
    pub async fn start(self) -> Result<Server, ServerError> {
        let (socket, dir) = self.resolve()?;
        check_tmux().await?;
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let _lock = lock(&dir, &self.name).await?;
        if alive(&socket).await? {
            return Err(ServerError::AlreadyRunning { name: self.name });
        }
        let token = new_token()?;
        write_private(&dir.join(TOKEN_FILE), &token)?;

        let (columns, rows) = (self.size.0.to_string(), self.size.1.to_string());
        let size = format!("{columns}x{rows}");
        let output = tmux(&socket)
            .args([
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                CONTROL_SESSION,
            ])
            .args(["-x", &columns, "-y", &rows, "sh", "-c", IDLE])
            .args([";", "set-option", "-s", OWNER_OPTION, &token])
            .args([";", "set-option", "-g", "remain-on-exit", "on"])
            // The default message scrolls the program's last screen away.
            .args([";", "set-option", "-g", "remain-on-exit-format", ""])
            .args([";", "set-option", "-g", "window-size", "manual"])
            .args([";", "set-option", "-g", "default-size", &size])
            .args([";", "set-option", "-g", "focus-events", "on"])
            .env_clear()
            .envs(server_env(std::env::vars()))
            .output()
            .await
            .map_err(not_found)?;
        if !output.status.success() {
            let message = stderr(&output);
            remove_if_present(&dir.join(TOKEN_FILE))?;
            return Err(if message.contains("duplicate session") {
                ServerError::AlreadyRunning { name: self.name }
            } else {
                TransportError::Tmux {
                    command: "new-session".into(),
                    message,
                }
                .into()
            });
        }

        let server = match connect(&self.name, &socket, &dir, token).await {
            Ok(server) => server,
            Err(error) => {
                // Do not leave a server nobody can open.
                let _ = tmux(&socket).arg("kill-server").output().await;
                let _ = remove_if_present(&dir.join(TOKEN_FILE));
                return Err(error);
            }
        };
        Ok(server)
    }

    /// Open a server this state directory started.
    pub async fn open(self) -> Result<Server, ServerError> {
        let (socket, dir) = self.resolve()?;
        check_tmux().await?;
        let token = match fs::read_to_string(dir.join(TOKEN_FILE)) {
            Ok(token) => token.trim().to_owned(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(if alive(&socket).await? {
                    ServerError::Foreign { name: self.name }
                } else {
                    ServerError::NotRunning { name: self.name }
                });
            }
            Err(error) => return Err(error.into()),
        };
        if !alive(&socket).await? {
            return Err(ServerError::NotRunning { name: self.name });
        }
        connect(&self.name, &socket, &dir, token).await
    }

    /// Open the server if it is running, or start it.
    pub async fn open_or_start(self) -> Result<Server, ServerError> {
        match self.clone().open().await {
            Err(ServerError::NotRunning { .. }) => match self.clone().start().await {
                // Another process started it first.
                Err(ServerError::AlreadyRunning { .. }) => self.open().await,
                other => other,
            },
            other => other,
        }
    }

    fn resolve(&self) -> Result<(Socket, PathBuf), ServerError> {
        if !valid_name(&self.name) {
            return Err(ServerError::InvalidName(self.name.clone()));
        }
        let socket = self
            .socket
            .clone()
            .unwrap_or_else(|| Socket::Name(format!("regia-{}", self.name)));
        let dir = match &self.state_dir {
            Some(dir) => dir.clone(),
            None => state_root(|name| std::env::var_os(name))?.join(&self.name),
        };
        Ok((socket, dir))
    }
}

async fn connect(
    name: &str,
    socket: &Socket,
    dir: &Path,
    token: String,
) -> Result<Server, ServerError> {
    let transport = match ControlMode::attach(socket, CONTROL_SESSION).await {
        Ok(transport) => transport,
        // A server with no control session was not started by regia.
        Err(TransportError::Closed {
            reason: Some(reason),
        }) if reason.contains("can't find session") => {
            return Err(ServerError::Foreign { name: name.into() });
        }
        Err(error) => return Err(error.into()),
    };
    check_owner(&transport, &token, name).await?;
    Ok(Server {
        inner: Arc::new(Inner {
            name: name.into(),
            socket: Some(socket.clone()),
            state_dir: Some(dir.to_owned()),
            token: Some(token),
            transport: Arc::new(transport),
        }),
    })
}

async fn check_owner(
    transport: &dyn Transport,
    token: &str,
    name: &str,
) -> Result<(), ServerError> {
    let reply = transport
        .command(Cmd::new("show-options").args(["-sqv", OWNER_OPTION]))
        .await?;
    if reply.text().trim() == token {
        Ok(())
    } else {
        Err(ServerError::Foreign { name: name.into() })
    }
}

/// Whether a server answers at `socket`.
async fn alive(socket: &Socket) -> Result<bool, ServerError> {
    let output = tmux(socket)
        .args(["list-sessions", "-F", "#{session_name}"])
        .output()
        .await
        .map_err(not_found)?;
    if output.status.success() {
        return Ok(true);
    }
    let message = stderr(&output);
    if message.starts_with("no server running")
        || message.starts_with("no sessions")
        || message.starts_with("error connecting")
        || message.starts_with("lost server")
        || message.starts_with("server exited")
        || message.ends_with("(No such file or directory)")
        || message.ends_with("(Connection refused)")
    {
        return Ok(false);
    }
    Err(TransportError::Tmux {
        command: "list-sessions".into(),
        message,
    }
    .into())
}

async fn check_tmux() -> Result<(), ServerError> {
    let output = Command::new("tmux")
        .arg("-V")
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(not_found)?;
    let found = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    match tmux_version(&found) {
        Some(version) if version >= MIN_TMUX => Ok(()),
        _ => Err(ServerError::UnsupportedTmux { found }),
    }
}

/// The major and minor version from `tmux -V` output, such as
/// `tmux 3.8`, `tmux 3.7a` or `tmux next-3.9`.
pub fn tmux_version(text: &str) -> Option<(u32, u32)> {
    let version = text.split_whitespace().nth(1)?;
    let (major, minor) = version.trim_start_matches("next-").split_once('.')?;
    let minor: String = minor.chars().take_while(char::is_ascii_digit).collect();
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn tmux(socket: &Socket) -> Command {
    let mut command = Command::new("tmux");
    command
        .args(socket.args())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(Stdio::null());
    command
}

fn not_found(error: io::Error) -> ServerError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => ServerError::TmuxNotFound,
        _ => error.into(),
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_owned()
}

pub(crate) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn state_root(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Result<PathBuf, ServerError> {
    let base = match var("XDG_STATE_HOME").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir,
        _ => match var("HOME").map(PathBuf::from) {
            Some(home) if home.is_absolute() => home.join(".local").join("state"),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "neither XDG_STATE_HOME nor HOME is an absolute path; set a state directory",
                )
                .into());
            }
        },
    };
    Ok(base.join("regia").join("servers"))
}

fn server_env(vars: impl Iterator<Item = (String, String)>) -> BTreeMap<String, String> {
    vars.filter(|(name, _)| SERVER_ENV.contains(&name.as_str()))
        .collect()
}

/// Take the state directory's lock, waiting up to [`LOCK_WAIT`]. Besides
/// another regia process, a child process that another thread is starting
/// can hold the lock briefly: it shares the descriptor until its exec.
async fn lock(dir: &Path, name: &str) -> Result<File, ServerError> {
    lock_file(dir, LOCK_FILE, name).await
}

/// Take the lock on `file` in the state directory, waiting up to
/// [`LOCK_WAIT`].
pub(crate) async fn lock_file(dir: &Path, file: &str, name: &str) -> Result<File, ServerError> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(dir.join(file))?;
    let began = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if began.elapsed() < LOCK_WAIT => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(TryLockError::WouldBlock) => return Err(ServerError::Busy { name: name.into() }),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

pub(crate) fn new_token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// A socket file, remembered by identity so that a replacement at the
/// same path is left alone.
struct SocketFile {
    path: PathBuf,
    identity: (u64, u64),
}

impl SocketFile {
    fn find(path: &Path) -> Option<Self> {
        use std::os::unix::fs::FileTypeExt;
        if !path.is_absolute() {
            return None;
        }
        let meta = path.symlink_metadata().ok()?;
        meta.file_type().is_socket().then(|| Self {
            path: path.to_owned(),
            identity: (meta.dev(), meta.ino()),
        })
    }

    fn remove(self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == self.identity)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn versions_parse() {
        assert_eq!(tmux_version("tmux 3.8"), Some((3, 8)));
        assert_eq!(tmux_version("tmux 3.7a"), Some((3, 7)));
        assert_eq!(tmux_version("tmux next-3.9"), Some((3, 9)));
        assert_eq!(tmux_version("tmux 10.0\n"), Some((10, 0)));
        assert_eq!(tmux_version("tmux master"), None);
        assert_eq!(tmux_version(""), None);
        assert!(tmux_version("tmux 3.6b").unwrap() < MIN_TMUX);
    }

    #[test]
    fn names_are_limited_to_safe_characters() {
        for good in ["work", "a", "fix-tests_2", &"x".repeat(64)] {
            assert!(valid_name(good), "{good:?}");
        }
        for bad in ["", "a b", "a/b", "../x", "a.b", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn invalid_names_are_refused_before_tmux_runs() {
        let error = Server::builder("a/b").resolve().unwrap_err();
        assert!(matches!(error, ServerError::InvalidName(_)), "{error:?}");
    }

    #[test]
    fn default_socket_is_named_after_the_server() {
        let (socket, dir) = Server::builder("work")
            .state_dir("/tmp/x")
            .resolve()
            .unwrap();
        assert_eq!(socket, Socket::Name("regia-work".into()));
        assert_eq!(dir, PathBuf::from("/tmp/x"));
    }

    #[test]
    fn state_root_prefers_an_absolute_xdg_state_home() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        assert_eq!(
            state_root(env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")])).unwrap(),
            PathBuf::from("/s/regia/servers")
        );
        assert_eq!(
            state_root(env(&[("XDG_STATE_HOME", "rel"), ("HOME", "/h")])).unwrap(),
            PathBuf::from("/h/.local/state/regia/servers")
        );
        assert!(state_root(env(&[])).is_err());
    }

    #[test]
    fn the_server_keeps_only_basic_variables() {
        let vars = [
            ("PATH", "/bin"),
            ("HOME", "/h"),
            ("GH_TOKEN", "secret"),
            ("TMUX", "/tmp/x"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let kept = server_env(vars.into_iter());
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["HOME", "PATH"]);
    }

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_lock_is_busy_after_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let _held = lock(dir.path(), "work").await.unwrap();
        assert!(matches!(
            lock(dir.path(), "work").await,
            Err(ServerError::Busy { .. })
        ));
    }

    #[tokio::test]
    async fn a_lock_released_during_the_wait_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock(dir.path(), "work").await.unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(held);
        });
        lock(dir.path(), "work").await.unwrap();
        release.await.unwrap();
    }
}
