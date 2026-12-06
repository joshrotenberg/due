//! Talking to a tmux server.
//!
//! [`Transport`] sends one tmux [`Cmd`] at a time and returns its [`Reply`],
//! and streams the [`Notification`]s tmux pushes. [`ControlMode`] implements
//! it over a long-lived `tmux -C` client. [`Fake`] implements it for tests.

mod control;
mod fake;
mod parse;

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

pub use control::ControlMode;
pub use fake::Fake;
pub use parse::Notification;

/// How to reach a tmux server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Socket {
    /// A socket name in tmux's own socket directory (`tmux -L`).
    Name(String),
    /// A socket path (`tmux -S`).
    Path(PathBuf),
}

impl Socket {
    /// The tmux arguments that select this socket.
    pub fn args(&self) -> [OsString; 2] {
        match self {
            Self::Name(name) => ["-L".into(), name.into()],
            Self::Path(path) => ["-S".into(), path.into()],
        }
    }
}

/// One tmux command and its arguments.
///
/// Arguments are passed to tmux exactly as given. Quoting for the control
/// channel happens when the command is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    name: String,
    args: Vec<String>,
}

impl Cmd {
    /// A command such as `"send-keys"` or `"display-message"`.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            args: Vec::new(),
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

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn arguments(&self) -> &[String] {
        &self.args
    }

    /// The command as one line of tmux command syntax, without the newline.
    ///
    /// Every argument is single-quoted, so tmux expands nothing in it and a
    /// `;`, `#`, `$`, `~` or brace is passed through literally.
    pub fn encode(&self) -> Result<String, TransportError> {
        if self.name.is_empty()
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-')
        {
            return Err(TransportError::InvalidArgument(format!(
                "{:?} is not a tmux command name",
                self.name
            )));
        }
        let mut line = self.name.clone();
        for arg in &self.args {
            if let Some(c) = arg.chars().find(|c| matches!(c, '\n' | '\r' | '\0')) {
                return Err(TransportError::InvalidArgument(format!(
                    "an argument to {} contains {c:?}, which the control channel cannot carry",
                    self.name
                )));
            }
            line.push(' ');
            line.push('\'');
            line.push_str(&arg.replace('\'', r"'\''"));
            line.push('\'');
        }
        Ok(line)
    }
}

/// The output of a command that tmux ran successfully.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub lines: Vec<String>,
}

impl Reply {
    pub fn new<I, S>(lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            lines: lines.into_iter().map(Into::into).collect(),
        }
    }

    /// The lines joined with newlines.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// The control client has exited, or never started.
    #[error("the tmux control client is closed{}", reason_suffix(.reason))]
    Closed { reason: Option<String> },
    /// tmux ran the command and reported an error.
    #[error("tmux refused {command}: {message}")]
    Tmux { command: String, message: String },
    /// The command cannot be expressed on the control channel.
    #[error("{0}")]
    InvalidArgument(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn reason_suffix(reason: &Option<String>) -> String {
    reason
        .as_deref()
        .map(|reason| format!(": {reason}"))
        .unwrap_or_default()
}

/// A connection to one tmux server.
pub trait Transport: Send + Sync {
    /// Run a command and wait for its reply. Commands run in the order
    /// they are called.
    fn command(&self, cmd: Cmd) -> BoxFuture<'_, Result<Reply, TransportError>>;

    /// Notifications pushed after this call. The stream ends when the
    /// transport closes.
    fn notifications(&self) -> BoxStream<'static, Notification>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_quotes_every_argument() {
        let cmd = Cmd::new("send-keys").args(["-t", "%1", "it's; #{x} $HOME ~ {a}", ""]);
        assert_eq!(
            cmd.encode().unwrap(),
            r"send-keys '-t' '%1' 'it'\''s; #{x} $HOME ~ {a}' ''"
        );
    }

    #[test]
    fn encode_rejects_line_breaks_and_nul() {
        for bad in ["a\nb", "a\rb", "a\0b"] {
            let error = Cmd::new("send-keys").arg(bad).encode().unwrap_err();
            assert!(
                matches!(error, TransportError::InvalidArgument(_)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn encode_rejects_odd_command_names() {
        for bad in ["", "Send-Keys", "send keys", "a;b"] {
            assert!(Cmd::new(bad).encode().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn closed_error_names_the_reason() {
        let error = TransportError::Closed {
            reason: Some("server exited".into()),
        };
        assert_eq!(
            error.to_string(),
            "the tmux control client is closed: server exited"
        );
    }
}
