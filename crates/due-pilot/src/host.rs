use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How a pilot runs a subprocess.
pub enum Mode<'a> {
    Capture,
    InDirectory(&'a Path),
    Start(&'a BTreeMap<String, String>),
    Control(&'a str),
    Attach,
}

impl fmt::Debug for Mode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capture => f.write_str("Capture"),
            Self::InDirectory(path) => f.debug_tuple("InDirectory").field(path).finish(),
            Self::Start(env) => f
                .debug_struct("Start")
                .field("names", &env.keys().collect::<Vec<_>>())
                .finish(),
            Self::Control(input) => f.debug_tuple("Control").field(input).finish(),
            Self::Attach => f.write_str("Attach"),
        }
    }
}

/// Output from a subprocess that started.
#[derive(Debug, Default)]
pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub(crate) fn detail(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_owned()
    }
}

/// Process operations used by the driver. Executable lookup never runs the
/// provider.
pub trait Host {
    fn executable(&self, name: &str) -> Option<PathBuf>;
    fn run(&self, program: &str, args: &[&str], mode: Mode<'_>) -> io::Result<Output>;

    fn pid_exists(&self, _pid: u32) -> io::Result<bool> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Machine;

impl Host for Machine {
    fn executable(&self, name: &str) -> Option<PathBuf> {
        which::which(name).ok()
    }

    fn run(&self, program: &str, args: &[&str], mode: Mode<'_>) -> io::Result<Output> {
        let mut command = Command::new(program);
        command.args(args);
        if program == "tmux" {
            command.env_remove("TMUX").env_remove("TMUX_PANE");
        }
        if let Mode::InDirectory(cwd) = mode {
            return command.current_dir(cwd).output().map(Output::from);
        }
        if let Mode::Start(env) = mode {
            command.env_clear().envs(env);
        }
        if program != "tmux" {
            return command.output().map(Output::from);
        }
        if matches!(mode, Mode::Attach) {
            return Ok(Output {
                success: command.status()?.success(),
                ..Output::default()
            });
        }
        let limit = Duration::from_secs(5);
        if let Mode::Control(input) = mode {
            let mut file = tempfile::tempfile()?;
            file.write_all(input.as_bytes())?;
            file.rewind()?;
            command.stdin(file);
        } else {
            command.stdin(Stdio::null());
        }
        // File-backed output cannot fill a pipe while we poll the child.
        let mut out = tempfile::tempfile()?;
        let mut err = tempfile::tempfile()?;
        command.stdout(out.try_clone()?).stderr(err.try_clone()?);
        let mut child = command.spawn()?;
        let began = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if began.elapsed() >= limit {
                let _ = child.kill();
                child.wait()?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("tmux timed out after {}s", limit.as_secs()),
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut result = Output {
            success: status.success(),
            ..Output::default()
        };

        out.rewind()?;
        err.rewind()?;
        out.read_to_end(&mut result.stdout)?;
        err.read_to_end(&mut result.stderr)?;
        Ok(result)
    }

    fn pid_exists(&self, pid: u32) -> io::Result<bool> {
        due_session::Host::pid_exists(&due_session::Machine, pid)
    }
}

impl From<std::process::Output> for Output {
    fn from(output: std::process::Output) -> Self {
        Self {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: output.stderr,
        }
    }
}

pub(crate) struct SessionHost<'a>(pub &'a dyn Host);

impl due_session::Host for SessionHost<'_> {
    fn run(&self, program: &str, args: &[&str], utc: bool) -> (bool, String) {
        self.try_run(program, args, utc).unwrap_or_default()
    }

    fn try_run(&self, program: &str, args: &[&str], utc: bool) -> io::Result<(bool, String)> {
        let output = if utc {
            self.0
                .run("env", &[&["TZ=UTC", program], args].concat(), Mode::Capture)?
        } else {
            self.0.run(program, args, Mode::Capture)?
        };
        Ok((output.success, output.text()))
    }

    fn missing(&self, program: &str) -> bool {
        self.0.executable(program).is_none()
    }

    fn pid_exists(&self, pid: u32) -> io::Result<bool> {
        self.0.pid_exists(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_mode_debug_contains_names_only() {
        let env = BTreeMap::from([("FIXTURE_TOKEN".into(), "private-fixture-value".into())]);
        let text = format!("{:?}", Mode::Start(&env));
        assert!(text.contains("FIXTURE_TOKEN"));
        assert!(!text.contains("private-fixture-value"));
    }
}
