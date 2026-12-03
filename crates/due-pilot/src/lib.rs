//! Blocking driver for a provider TUI on a private tmux server.
//! The pane is used for input and dialog checks. Turns come from session files.

mod host;
mod launch;
mod state;
mod tmux;
mod turn;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub use due_session::{Item, Provider, Roots, TurnEnd};
pub use host::{Host, Machine, Mode, Output};
pub use launch::{Start, supported_tmux};
pub use turn::Answer;

use state::{Slot, checked_path};

/// The reason a pilot verb refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NoSession,
    OpenElsewhere,
    Exited,
    Taken,
    Busy,
    UnsupportedTmux,
    NotAtPrompt,
    TurnOpen,
}

impl Refusal {
    pub fn name(self) -> &'static str {
        match self {
            Self::NoSession => "no-session",
            Self::OpenElsewhere => "open-elsewhere",
            Self::Exited => "exited",
            Self::Taken => "taken",
            Self::UnsupportedTmux => "unsupported-tmux",
            Self::Busy => "busy",
            Self::NotAtPrompt => "not-at-prompt",
            Self::TurnOpen => "turn-open",
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Usage(String),
    NotFound(&'static str),
    Refused {
        reason: Refusal,
        message: String,
        session_id: Option<String>,
        holder: Option<Holder>,
        matches: Option<Vec<String>>,
        /// The dialog on screen, for [`Refusal::NotAtPrompt`].
        dialog: Option<Box<due_session::Dialog>>,
    },
    Failed(String),
    Io(io::Error),
}

/// The session holder named by a refusal.
#[derive(Debug)]
pub struct Holder {
    pub kind: String,
    pub pid: Option<u32>,
}

impl Error {
    fn refused(reason: Refusal, message: impl Into<String>, session_id: Option<String>) -> Self {
        Self::Refused {
            reason,
            message: message.into(),
            session_id,
            holder: None,
            matches: None,
            dialog: None,
        }
    }

    fn held_by(mut self, kind: &str) -> Self {
        if let Self::Refused { holder, .. } = &mut self {
            *holder = Some(Holder {
                kind: kind.into(),
                pid: None,
            });
        }
        self
    }

    fn timeout_context(self, context: &str) -> Self {
        match self {
            Self::Io(e) if e.kind() == io::ErrorKind::TimedOut => {
                Self::Io(io::Error::new(e.kind(), format!("{e}. {context}")))
            }
            other => other,
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    pub fn reason(&self) -> Option<Refusal> {
        match self {
            Self::Refused { reason, .. } => Some(*reason),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) | Self::Failed(message) | Self::Refused { message, .. } => {
                f.write_str(message)
            }
            Self::NotFound("tmux") => f.write_str("tmux is required to run due pilot."),
            Self::NotFound(program) => write!(f, "{program} was not found on PATH."),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub text: String,
    pub at_prompt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Unknown,
    Unreadable,
    NotRunning,
    Exited,
    Taken,
    Waiting,
    Working,
    Idle,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Unreadable => "unreadable",
            Self::NotRunning => "not-running",
            Self::Exited => "exited",
            Self::Taken => "taken",
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Idle => "idle",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pilot {
    pub cwd: Option<PathBuf>,
    pub provider: Option<Provider>,
    pub session_id: Option<String>,
    pub file: Option<PathBuf>,
    pub state: State,
    pub owner: Option<String>,
    pub taken: bool,
    pub watching: usize,
    pub problem: Option<String>,
    pub state_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub already_gone: bool,
    pub session_id: Option<String>,
}

/// A pilot in one working directory. All process operations use the host.
pub struct Driver<'a> {
    roots: Roots,
    host: &'a dyn Host,
    /// Host-selected managed Claude settings file.
    pub managed_settings: Option<PathBuf>,
    cwd: PathBuf,
    slot: Slot,
}

impl<'a> Driver<'a> {
    pub fn new(roots: Roots, host: &'a dyn Host, cwd: &Path) -> Result<Self, Error> {
        let cwd = cwd.canonicalize()?;
        if !cwd.is_dir() {
            return Err(Error::Usage(
                "The working directory must be a directory.".into(),
            ));
        }
        let slot = Slot::here(&roots, checked_path(&cwd)?);
        Ok(Self {
            roots,
            managed_settings: due_core::oneshot::managed_settings_path(),
            host,
            cwd,
            slot,
        })
    }

    /// Capture the pane, including the last screen of an exited TUI.
    pub fn screen(&self) -> Result<Screen, Error> {
        self.require_tmux()?;
        self.require_session(&self.slot)?;
        self.capture(&self.slot, &self.slot.pane()?)
    }

    /// Send tmux keys and capture the resulting pane.
    pub fn key(&self, keys: &[String]) -> Result<Screen, Error> {
        self.require_tmux()?;
        if keys.is_empty()
            || keys
                .iter()
                .any(|key| key.is_empty() || key.chars().any(char::is_control))
        {
            return Err(Error::Usage(
                "Pass tmux key names such as Enter or C-c.".into(),
            ));
        }
        let _lock = self.slot.lock()?.ok_or_else(|| self.no_pilot())?;
        let pane = self.owned_pane()?;
        let mut args = vec!["--"];
        args.extend(keys.iter().map(String::as_str));
        self.press(&pane, &args)?;
        self.capture(&self.slot, &pane)
    }

    /// Attach read-only until the terminal detaches.
    pub fn watch(&self) -> Result<(), Error> {
        self.require_tmux()?;
        self.live_pane()?;
        self.attach(true)
    }

    /// Attach with the keyboard until the terminal detaches.
    pub fn take(&self) -> Result<(), Error> {
        self.require_tmux()?;
        self.owned_pane()?;
        self.attach(false)
    }

    /// Close the TUI and its server, leaving the provider's session file.
    pub fn stop(&self) -> Result<Stopped, Error> {
        self.require_tmux()?;
        let Some(_lock) = self.slot.lock()? else {
            if self.running(&self.slot)? {
                self.slot.owner()?;
                self.server_owner(&self.slot)?;
            }
            return Ok(Stopped {
                session_id: None,
                already_gone: true,
            });
        };
        self.slot.owner()?;
        let running = self.server_exists(&self.slot)?;
        if running {
            self.server_owner(&self.slot)?;
        }
        let id = self.slot.value("session-id").and_then(|known| match known {
            Some(id) => Ok(Some(id)),
            None => self
                .slot
                .file(&self.roots)
                .map(|file| file.map(|file| file.id)),
        });
        // Even incomplete state can be removed once its server is gone.
        let session_id = if running { id? } else { id.unwrap_or(None) };
        if running {
            self.kill_server()?;
        }
        fs::remove_dir_all(&self.slot.dir)?;
        Ok(Stopped {
            session_id,
            already_gone: !running,
        })
    }

    /// List all pilot state directories, including ones from the script.
    pub fn list(&self) -> Result<Vec<Pilot>, Error> {
        self.require_tmux()?;
        let dirs = match fs::read_dir(&self.roots.pilot_state) {
            Ok(dirs) => dirs.collect::<io::Result<Vec<_>>>()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut paths: Vec<_> = dirs
            .into_iter()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_dir()
                    && !path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .starts_with(".start-")
            })
            .collect();
        paths.sort();
        Ok(paths
            .into_iter()
            .map(|path| {
                let slot = Slot::new(path);
                self.inspect(&slot).unwrap_or_else(|error| Pilot {
                    cwd: None,
                    provider: None,
                    session_id: None,
                    file: None,
                    owner: None,
                    state: State::Unreadable,
                    problem: Some(error.to_string()),
                    state_dir: slot.dir,
                    taken: false,
                    watching: 0,
                })
            })
            .collect())
    }

    fn inspect(&self, slot: &Slot) -> Result<Pilot, Error> {
        let file = slot.file(&self.roots)?;
        let live = self.running(slot)?;
        let mut pilot = Pilot {
            cwd: slot.value("cwd")?.map(PathBuf::from),
            provider: slot.provider()?,
            session_id: slot
                .value("session-id")?
                .or_else(|| file.as_ref().map(|file| file.id.clone())),
            file: file.as_ref().map(|file| file.path.clone()),
            state: State::NotRunning,
            problem: None,
            state_dir: slot.dir.clone(),
            owner: slot.value("owner")?,
            taken: false,
            watching: 0,
        };
        if live {
            let clients = self.clients(slot)?;
            pilot.taken = !clients.writable.is_empty();
            pilot.watching = clients.watching;
            pilot.state = match slot.pane() {
                Err(error) => {
                    pilot.problem = Some(error.to_string());
                    State::Unknown
                }
                Ok(pane) if self.dead(slot, &pane)? => State::Exited,
                _ if pilot.taken => State::Taken,
                Ok(pane) if !self.capture(slot, &pane)?.at_prompt => State::Waiting,
                _ if turn::open(slot, file.as_ref())? => State::Working,
                _ => State::Idle,
            };
        }
        Ok(pilot)
    }

    fn no_pilot(&self) -> Error {
        self.slot.refused(
            Refusal::NoSession,
            "Nothing is running here. Run due pilot start claude or due pilot start codex.",
        )
    }
}

#[cfg(test)]
mod tests;
