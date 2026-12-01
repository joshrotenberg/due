//! Interactive prompt intake for a one-shot run.

use std::{
    future::Future,
    io::{self, Write},
    pin::Pin,
};

use due_core::oneshot::{self, RunOptions};

use crate::result::{RunError, RunResult};

#[cfg(unix)]
pub use unix::{PromptFile, read};

pub async fn preflight(options: &RunOptions) -> Result<(), Box<RunResult>> {
    if !cfg!(unix) {
        return Err(Box::new(
            RunResult::new(options.provider).fail(unsupported()),
        ));
    }
    // Reuse the one-shot option and resume checks with a placeholder prompt.
    // Planning does not launch anything and leaves executable errors to the run.
    let mut plan_options = options.clone();
    plan_options.dry_run = true;
    let plan = oneshot::execute(
        &plan_options,
        "prompt pending",
        std::sync::Arc::new(()),
        std::future::pending(),
    )
    .await;
    if plan.error.is_some() {
        return Err(Box::new(plan));
    }
    Ok(())
}

fn unsupported() -> RunError {
    RunError::invalid("--editor is supported only on Unix. Use -p or --stdin")
}

pub fn write_notice(notice: serde_json::Value) {
    write_stderr_notice(notice.to_string());
}

pub fn write_stderr_notice(notice: String) {
    // A stopped stderr consumer must not hold the run open.
    let (done, written) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = writeln!(io::stderr().lock(), "{notice}");
        let _ = done.send(());
    });
    let _ = written.recv_timeout(std::time::Duration::from_secs(2));
}

#[cfg(not(unix))]
pub enum PromptFile {}

#[cfg(not(unix))]
impl PromptFile {
    pub fn save(self, _: bool) {
        match self {}
    }
}

#[cfg(not(unix))]
pub async fn read(
    _: Option<&str>,
    _: Pin<&mut impl Future<Output = ()>>,
    _: &mut Option<PromptFile>,
) -> Result<String, RunError> {
    Err(unsupported())
}

#[cfg(unix)]
mod unix {
    use std::{
        env,
        fs::{File, OpenOptions, Permissions},
        io::Read,
        mem::MaybeUninit,
        os::{
            fd::{AsRawFd, RawFd},
            unix::fs::{OpenOptionsExt, PermissionsExt},
        },
        path::PathBuf,
        time::Duration,
    };

    use tokio::process::{Child, Command};

    use super::*;
    use crate::result::ErrorKind;

    const PROMPT_NAME: &str = "due-prompt.md";
    const TERM_GRACE: Duration = Duration::from_secs(2);

    pub struct PromptFile(tempfile::TempDir);

    pub async fn read(
        initial: Option<&str>,
        cancel: Pin<&mut impl Future<Output = ()>>,
        edited: &mut Option<PromptFile>,
    ) -> Result<String, RunError> {
        let terminal = Terminal::open().map_err(|error| {
            RunError::invalid(format!(
                "--editor needs a terminal. Use -p or --stdin ({error})"
            ))
        })?;
        let file = PromptFile::new(initial.unwrap_or_default())?;
        if let Err(error) = file.edit(&terminal, cancel).await {
            if matches!(error.kind, ErrorKind::Cancelled | ErrorKind::Io) {
                *edited = Some(file);
            }
            return Err(error);
        }
        let prompt = file
            .read_text()
            .map_err(|error| RunError::io("read prompt from editor", error));
        if prompt.as_ref().is_ok_and(|prompt| prompt.trim().is_empty()) {
            return Err(RunError::invalid("prompt must not be empty"));
        }
        *edited = Some(file);
        prompt
    }

    impl PromptFile {
        fn new(initial: &str) -> Result<Self, RunError> {
            let dir = tempfile::Builder::new()
                .prefix("due-prompt-")
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .map_err(|error| RunError::io("create prompt directory", error))?;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.path().join(PROMPT_NAME))
                .and_then(|mut file| file.write_all(initial.as_bytes()))
                .map_err(|error| RunError::io("create prompt file", error))?;
            Ok(Self(dir))
        }

        fn path(&self) -> PathBuf {
            self.0.path().join(PROMPT_NAME)
        }

        fn read_text(&self) -> io::Result<String> {
            let mut prompt = String::new();
            self.open_prompt()?.read_to_string(&mut prompt)?;
            Ok(prompt)
        }

        fn open_prompt(&self) -> io::Result<File> {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(self.path())?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected a regular prompt file",
                ));
            }
            // Editors can replace the file by rename instead of writing in place.
            file.set_permissions(Permissions::from_mode(0o600))?;
            Ok(file)
        }

        pub fn save(self, json: bool) {
            let prompt_exists = self.open_prompt().is_ok();
            let directory = self.0.keep();
            let prompt = directory.join(PROMPT_NAME);
            let (path, message) = if prompt_exists {
                (
                    &prompt,
                    format!(
                        "prompt was saved to {}. Its temporary directory {} may be removed by the system.",
                        prompt.display(),
                        directory.display()
                    ),
                )
            } else {
                (
                    &directory,
                    format!(
                        "editor directory was kept at {}. It is temporary and may be removed by the system.",
                        directory.display()
                    ),
                )
            };
            if json {
                write_notice(serde_json::json!({
                    "event": "prompt_saved",
                    "path": path.display().to_string(),
                    "directory": directory.display().to_string(),
                    "message": message,
                }));
            } else {
                let _ = writeln!(io::stderr().lock(), "due: {message}");
            }
        }

        async fn edit(
            &self,
            terminal: &Terminal,
            cancel: Pin<&mut impl Future<Output = ()>>,
        ) -> Result<(), RunError> {
            let value = ["VISUAL", "EDITOR"]
                .into_iter()
                .filter_map(env::var_os)
                .find(|value| !value.to_string_lossy().trim().is_empty())
                .unwrap_or_else(|| "vi".into());
            let mut script = value.clone();
            script.push(" \"$@\"");
            let tty_clone = || {
                terminal
                    .file
                    .try_clone()
                    .map_err(|error| RunError::io("duplicate editor terminal", error))
            };
            let editor_error =
                |error| RunError::invalid(format!("editor {}: {error}", value.to_string_lossy()));
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c".as_ref(), script.as_os_str(), value.as_os_str()])
                .arg(self.path())
                .stdin(tty_clone()?)
                .stdout(tty_clone()?)
                .stderr(tty_clone()?)
                .process_group(0)
                .kill_on_drop(true);

            let _interrupt = IgnoredSignal::new(libc::SIGINT)?;
            let _quit = IgnoredSignal::new(libc::SIGQUIT)?;
            // Both sides of the foreground handoff call tcsetpgrp while
            // their process group is in the background.
            let _terminal_control = IgnoredSignal::new(libc::SIGTTOU)?;
            let fd = terminal.file.as_raw_fd();
            // SAFETY: the child uses only async-signal-safe operations before exec.
            unsafe {
                command.pre_exec(move || {
                    signal_action(libc::SIGINT, libc::SIG_DFL)?;
                    signal_action(libc::SIGQUIT, libc::SIG_DFL)?;
                    set_foreground(fd, libc::getpgrp())?;
                    signal_action(libc::SIGTTOU, libc::SIG_DFL)?;
                    Ok(())
                });
            }
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    let _ = terminal.restore(true);
                    return Err(editor_error(format!("could not start: {error}")));
                }
            };
            let pgid = child.id().expect("editor just spawned") as libc::pid_t;
            let result = tokio::select! {
                biased;
                _ = cancel => {
                    stop_editor(&mut child, pgid).await;
                    Err(RunError::new(ErrorKind::Cancelled, "run cancelled while editing the prompt"))
                }
                status = child.wait() => match status {
                    Ok(status) if status.success() => Ok(()),
                    Ok(status) => Err(editor_error(status.to_string())),
                    Err(error) => Err(editor_error(format!("could not wait: {error}"))),
                }
            };
            let restored = terminal.restore(result.is_err());
            result.and(restored.map_err(|error| RunError::io("restore editor terminal", error)))
        }
    }

    async fn stop_editor(child: &mut Child, pgid: libc::pid_t) {
        // The shell can exit while its editor is still running. Keep the shell
        // unreaped through the grace period so its group ID cannot be reused.
        // SAFETY: this group ID belongs to the editor we just spawned.
        unsafe { libc::kill(-pgid, libc::SIGTERM) };
        tokio::time::sleep(TERM_GRACE).await;
        // SAFETY: the group leader has not been reaped.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.wait().await;
    }

    struct Terminal {
        file: File,
        settings: libc::termios,
        foreground: libc::pid_t,
    }

    impl Terminal {
        fn open() -> io::Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open("/dev/tty")?;
            let fd = file.as_raw_fd();
            let mut settings = MaybeUninit::uninit();
            // SAFETY: the descriptor is open and tcgetattr initializes settings on success.
            let (settings, foreground) = unsafe {
                status(libc::tcgetattr(fd, settings.as_mut_ptr()))?;
                let foreground = libc::tcgetpgrp(fd);
                if foreground == -1 {
                    return Err(io::Error::last_os_error());
                }
                if foreground != libc::getpgrp() {
                    return Err(io::Error::other("Due must be in the terminal foreground"));
                }
                (settings.assume_init(), foreground)
            };
            Ok(Self {
                file,
                settings,
                foreground,
            })
        }

        fn restore(&self, abnormal: bool) -> io::Result<()> {
            let fd = self.file.as_raw_fd();
            let foreground = set_foreground(fd, self.foreground);
            if abnormal {
                // SAFETY: the descriptor is open and settings came from it.
                status(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &self.settings) })?;
            }
            foreground
        }
    }

    fn set_foreground(fd: RawFd, pgid: libc::pid_t) -> io::Result<()> {
        // SAFETY: the caller has a live terminal descriptor.
        status(unsafe { libc::tcsetpgrp(fd, pgid) })
    }

    struct IgnoredSignal(libc::c_int, libc::sigaction);

    impl IgnoredSignal {
        fn new(signal: libc::c_int) -> Result<Self, RunError> {
            signal_action(signal, libc::SIG_IGN)
                .map(|previous| Self(signal, previous))
                .map_err(|error| RunError::io("ignore signal during editor execution", error))
        }
    }

    impl Drop for IgnoredSignal {
        fn drop(&mut self) {
            // SAFETY: the disposition was saved by a successful sigaction call.
            unsafe { libc::sigaction(self.0, &self.1, std::ptr::null_mut()) };
        }
    }

    fn signal_action(
        signal: libc::c_int,
        handler: libc::sighandler_t,
    ) -> io::Result<libc::sigaction> {
        let mut previous = MaybeUninit::uninit();
        // SAFETY: the zeroed flags and an empty signal mask are valid for these dispositions.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handler;
        // SAFETY: sigaction initializes the previous disposition on success.
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            status(libc::sigaction(signal, &action, previous.as_mut_ptr()))?;
            Ok(previous.assume_init())
        }
    }

    fn status(result: libc::c_int) -> io::Result<()> {
        if result == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}
