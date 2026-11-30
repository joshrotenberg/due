use std::io;
use std::path::Path;

use crate::{Driver, Error, Mode, Output, Refusal, Screen, Slot};

const CLIENT_FORMAT: &str = "#{client_readonly} #{client_control_mode} #{client_name}";

#[derive(Default)]
pub(crate) struct Clients {
    pub writable: Vec<String>,
    pub watching: usize,
}

// tmux also treats trailing semicolons as command separators in argv.
pub(crate) fn tmux_arg(text: &str) -> String {
    text.strip_suffix(';')
        .map_or_else(|| text.to_owned(), |head| format!("{head}\\;"))
}

pub(crate) fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn checked(output: Output, action: &str) -> Result<Output, Error> {
    if output.success {
        return Ok(output);
    }
    let detail = output.detail();
    if detail.is_empty() {
        Err(Error::failed(format!("tmux could not {action}.")))
    } else {
        Err(Error::failed(format!("tmux could not {action}: {detail}")))
    }
}

// Remember the socket's identity so a replacement at the same path is left alone.
struct SocketFile<'a> {
    path: &'a Path,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl<'a> SocketFile<'a> {
    fn find(slot: &Slot, name: &'a str) -> Option<Self> {
        let path = Path::new(name);
        if !path.is_absolute() || path.file_name()? != slot.socket.as_str() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let meta = path.symlink_metadata().ok()?;
            meta.file_type().is_socket().then(|| Self {
                path,
                identity: (meta.dev(), meta.ino()),
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn remove(self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if self
                .path
                .symlink_metadata()
                .is_ok_and(|m| (m.dev(), m.ino()) == self.identity)
            {
                let _ = std::fs::remove_file(self.path);
            }
        }
    }
}

impl Driver<'_> {
    pub(crate) fn require_tmux(&self) -> Result<String, Error> {
        match self.host.run("tmux", &["-V"], Mode::Capture) {
            Ok(output) if output.success => Ok(output.text()),
            Err(e)
                if !matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                Err(e.into())
            }
            Ok(output) => Err(Error::failed(output.detail())),
            Err(_) => Err(Error::NotFound("tmux")),
        }
    }

    pub(crate) fn tmux(&self, slot: &Slot, args: &[&str], mode: Mode<'_>) -> Result<Output, Error> {
        let socket = tmux_arg(&slot.socket);
        let args = [&["-L", &socket], args].concat();
        self.host
            .run("tmux", &args, mode)
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => {
                    Error::NotFound("tmux")
                }
                _ => error.into(),
            })
    }

    pub(crate) fn command(
        &self,
        slot: &Slot,
        args: &[&str],
        mode: Mode<'_>,
        action: &str,
    ) -> Result<Output, Error> {
        checked(self.tmux(slot, args, mode)?, action)
    }

    pub(crate) fn server_owner(&self, slot: &Slot) -> Result<(), Error> {
        let expected = slot.value("server-token")?;
        let actual = self.command(
            slot,
            &["show-options", "-sqv", "@due-owner"],
            Mode::Capture,
            "read the server owner",
        )?;
        let actual = actual.text();
        if expected
            .as_deref()
            .is_some_and(|token| token == actual.trim())
        {
            return Ok(());
        }
        let holder = if actual.trim().is_empty() {
            "script-pilot"
        } else {
            "foreign-pilot"
        };
        let message = format!(
            "The live tmux server does not match Due's token. The state directory is stale. Inspect {} and remove only that directory by hand.",
            slot.dir.display()
        );
        Err(slot
            .refused(Refusal::OpenElsewhere, message)
            .held_by(holder))
    }

    pub(crate) fn running(&self, slot: &Slot) -> Result<bool, Error> {
        Ok(self
            .absent(slot, &["has-session", "-t", "=pilot"])?
            .is_none())
    }

    pub(crate) fn server_exists(&self, slot: &Slot) -> Result<bool, Error> {
        Ok(self.server_absence(slot)?.is_none())
    }

    pub(crate) fn server_absence(&self, slot: &Slot) -> Result<Option<String>, Error> {
        self.absent(slot, &["list-sessions"])
    }

    fn absent(&self, slot: &Slot, args: &[&str]) -> Result<Option<String>, Error> {
        let output = self.tmux(slot, args, Mode::Capture)?;
        if output.success {
            return Ok(None);
        }
        let detail = output.detail();
        if detail.starts_with("no server running")
            || detail.starts_with("no sessions")
            || detail.starts_with("can't find session")
            || detail.ends_with("(No such file or directory)")
            || detail.ends_with("(Connection refused)")
        {
            return Ok(Some(detail));
        }
        checked(output, "check for the pilot session").map(|_| None)
    }

    pub(crate) fn require_session(&self, slot: &Slot) -> Result<(), Error> {
        if self.running(slot)? {
            Ok(())
        } else {
            Err(self.no_pilot())
        }
    }

    pub(crate) fn live_pane(&self) -> Result<String, Error> {
        self.require_session(&self.slot)?;
        let pane = self.slot.pane()?;
        self.require_live_pane(&pane)?;
        Ok(pane)
    }

    pub(crate) fn owned_pane(&self) -> Result<String, Error> {
        self.slot.owner()?;
        self.require_session(&self.slot)?;
        self.server_owner(&self.slot)?;
        let pane = self.slot.pane()?;
        self.require_live_pane(&pane)?;
        Ok(pane)
    }

    pub(crate) fn require_live_pane(&self, pane: &str) -> Result<(), Error> {
        if self.dead(&self.slot, pane)? {
            return Err(self.slot.refused(
                Refusal::Exited,
                "The TUI has exited. See due pilot screen, then stop and start again.",
            ));
        }
        Ok(())
    }

    pub(crate) fn display(&self, slot: &Slot, pane: &str, field: &str) -> Result<String, Error> {
        self.command(
            slot,
            &["display-message", "-p", "-t", pane, field],
            Mode::Capture,
            "inspect the pane",
        )
        .map(|out| out.text().trim().to_owned())
    }

    pub(crate) fn dead(&self, slot: &Slot, pane: &str) -> Result<bool, Error> {
        match self.display(slot, pane, "#{pane_dead}")?.as_str() {
            "0" => Ok(false),
            "1" => Ok(true),
            _ => Err(Error::failed("tmux could not identify the pane.")),
        }
    }

    pub(crate) fn capture(&self, slot: &Slot, pane: &str) -> Result<Screen, Error> {
        let output = self.command(
            slot,
            &["capture-pane", "-p", "-t", pane],
            Mode::Capture,
            "capture the pane",
        )?;
        let text = output
            .text()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Screen {
            at_prompt: due_session::at_prompt(&text),
            text,
        })
    }

    pub(crate) fn clients(&self, slot: &Slot) -> Result<Clients, Error> {
        let output = self.command(
            slot,
            &["list-clients", "-t", "=pilot", "-F", CLIENT_FORMAT],
            Mode::Capture,
            "list attached clients",
        )?;
        let mut clients = Clients::default();
        for line in output.text().lines().filter(|line| !line.trim().is_empty()) {
            let mut fields = line.splitn(3, ' ');
            if fields.next() == Some("1") {
                clients.watching += 1;
            } else {
                clients
                    .writable
                    .push(fields.nth(1).unwrap_or("?").to_owned());
            }
        }
        Ok(clients)
    }

    pub(crate) fn keyboard(&self) -> Result<(), Error> {
        let clients = self.clients(&self.slot)?;
        if clients.writable.is_empty() {
            return Ok(());
        }
        Err(self.slot.refused(
            Refusal::Taken,
            format!(
                "A writable client is attached ({}). Detach with C-b d.",
                clients.writable.join(", ")
            ),
        ))
    }

    pub(crate) fn press(&self, pane: &str, keys: &[&str]) -> Result<(), Error> {
        self.press_checked(pane, keys, "The keys may have been sent.", || {
            self.keyboard()
        })
    }

    pub(crate) fn press_checked(
        &self,
        pane: &str,
        keys: &[&str],
        timeout_context: &str,
        check: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let command = ["send-keys", "-t", pane];
        let escaped: Vec<_> = keys.iter().map(|key| tmux_arg(key)).collect();
        let mut args = command.to_vec();
        args.extend(escaped.iter().map(String::as_str));
        self.server_owner(&self.slot)?;
        check()?;
        let output = self
            .tmux(&self.slot, &args, Mode::Capture)
            .map_err(|e| e.timeout_context(timeout_context))?;
        if output.success || !output.detail().contains("read-only") {
            return checked(output, "send the keys").map(|_| ());
        }
        // The preceding refusal delivered nothing. A control client can
        // send keys while the most recent client is a read-only watcher.
        let line = command
            .into_iter()
            .chain(keys.iter().copied())
            .map(quote)
            .collect::<Vec<_>>()
            .join(" ")
            + "\n";
        self.server_owner(&self.slot)?;
        check()?;
        let result = self
            .command(
                &self.slot,
                &["-C", "attach", "-E", "-t", "=pilot"],
                Mode::Control(&line),
                "send keys through a control client",
            )
            .map_err(|e| e.timeout_context(timeout_context))?;
        let output = result.text();
        if output.lines().any(|line| line.starts_with("%error ")) {
            return Err(Error::failed(format!("tmux refused the keys: {output}")));
        }
        Ok(())
    }

    pub(crate) fn attach(&self, read_only: bool) -> Result<(), Error> {
        let mut args = vec!["attach", "-E"];
        if read_only {
            args.push("-r");
        }
        args.extend(["-t", "=pilot"]);
        self.command(&self.slot, &args, Mode::Attach, "attach to the pilot")
            .map(|_| ())
    }

    pub(crate) fn remove_stale_socket(&self, detail: &str) {
        // The tmux client reports its resolved -L path even with no server listening.
        let path = detail.strip_prefix("no server running on ").or_else(|| {
            detail
                .strip_prefix("error connecting to ")?
                .strip_suffix(" (Connection refused)")
        });
        if let Some(socket) = path.and_then(|s| SocketFile::find(&self.slot, s))
            && matches!(self.server_exists(&self.slot), Ok(false))
        {
            socket.remove();
        }
    }

    pub(crate) fn kill_server(&self) -> Result<(), Error> {
        self.server_owner(&self.slot)?;
        let path = self
            .command(
                &self.slot,
                &["display-message", "-p", "#{socket_path}"],
                Mode::Capture,
                "read the socket path",
            )?
            .text();
        let socket = SocketFile::find(&self.slot, path.trim_end_matches(['\r', '\n']));
        self.server_owner(&self.slot)?;
        self.command(
            &self.slot,
            &["kill-server"],
            Mode::Capture,
            "stop the server",
        )?;
        if let Some(socket) = socket {
            socket.remove();
        }
        Ok(())
    }
}
