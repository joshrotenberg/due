use std::collections::BTreeMap;
use std::fs;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use due_core::Access;
use due_core::oneshot::{
    interactive_claude_args_with_settings, interactive_codex_args, interactive_env_with,
};
use due_core::result::{DenyFile, InvocationEnv};
use due_session::{find_active, status_of_checked};

use crate::host::SessionHost;
use crate::state::{checked_path, millis};
use crate::tmux::{quote, tmux_arg};
use crate::{Driver, Error, Holder, Mode, Pilot, Provider, Refusal};

/// How long to wait for Codex to replace its startup composer. A version whose
/// finished composer looks the same is ready after this long.
const STARTUP_COMPOSER: Duration = Duration::from_secs(3);

const STATUS_HINT: &str = "#{?client_readonly,READ-ONLY: you cannot type. C-b d leaves,keyboard is yours. C-b d hands it back}";

/// Settings fixed when the TUI starts.
#[derive(Debug, Clone)]
pub struct Start {
    pub provider: Provider,
    pub resume: Option<String>,
    pub edit: bool,
    pub net: bool,
    pub manual: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub env: Vec<String>,
}

impl Start {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            resume: None,
            edit: false,
            net: false,
            manual: false,
            model: None,
            effort: None,
            env: Vec::new(),
        }
    }

    fn validate(&self) -> Result<(), Error> {
        if self.manual && self.provider == Provider::Codex {
            return Err(Error::Usage(
                "--manual is only supported for Claude.".into(),
            ));
        }
        if self.model.as_ref().is_some_and(|model| {
            let mut bytes = model.bytes();
            !bytes
                .next()
                .is_some_and(|first| first.is_ascii_alphanumeric())
                || !bytes.all(|byte| byte.is_ascii_alphanumeric() || b"._:[]-".contains(&byte))
        }) {
            return Err(Error::Usage("Invalid model name.".into()));
        }
        if self.effort.as_ref().is_some_and(|effort| {
            effort.is_empty() || !effort.bytes().all(|letter| letter.is_ascii_lowercase())
        }) {
            return Err(Error::Usage(
                "Effort must be a lowercase provider value.".into(),
            ));
        }
        Ok(())
    }
}

/// Whether this tmux version supports the pilot's bracketed paste commands.
pub fn supported_tmux(version: &str) -> bool {
    version
        .split_whitespace()
        .nth(1)
        .and_then(|v| {
            let (major, minor) = v.trim_start_matches("next-").split_once('.')?;
            Some((
                major.parse::<u32>().ok()?,
                minor
                    .split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse::<u32>()
                    .ok()?,
            ))
        })
        .is_some_and(|v| v >= (3, 7))
}

impl Driver<'_> {
    /// Start a provider TUI and wait until its composer is ready. A dialog
    /// can leave the pilot running for a person to answer.
    pub fn start(&self, settings: &Start) -> Result<Pilot, Error> {
        self.start_with_env(settings).map(|(pilot, _)| pilot)
    }

    /// Start a TUI and return the access policy's environment report.
    pub fn start_with_env(&self, settings: &Start) -> Result<(Pilot, InvocationEnv), Error> {
        self.start_with_env_observer(settings, |_| {})
    }

    /// Start a TUI and deliver the environment report immediately before launch.
    pub fn start_with_env_observer(
        &self,
        settings: &Start,
        report: impl FnOnce(&InvocationEnv),
    ) -> Result<(Pilot, InvocationEnv), Error> {
        self.start_with_policy_observer(settings, |env, _| report(env))
    }

    /// Report the environment and deny sources together immediately before starting tmux.
    pub fn start_with_policy_observer(
        &self,
        settings: &Start,
        report: impl FnOnce(&InvocationEnv, &[DenyFile]),
    ) -> Result<(Pilot, InvocationEnv), Error> {
        settings.validate()?;
        let core_provider = match settings.provider {
            Provider::Claude => due_core::Provider::Claude,
            Provider::Codex => due_core::Provider::Codex,
        };
        let (env, changes) =
            interactive_env_with(core_provider, std::env::vars_os(), &settings.env)
                .map_err(|error| Error::Usage(format!("--env: {}", error.message)))?;
        let version = self.require_tmux()?;
        if !supported_tmux(&version) {
            return Err(self.slot.refused(
                Refusal::UnsupportedTmux,
                format!(
                    "due pilot start requires tmux 3.7 or newer for bracketed paste. Found {}.",
                    version.trim()
                ),
            ));
        }
        let slot = &self.slot;
        let running = self.server_exists(slot)?;
        if slot.dir.try_exists()? || running {
            slot.owner()?;
        }
        if running {
            self.server_owner(slot)?;
            return Err(slot
                .refused(
                    Refusal::OpenElsewhere,
                    "A pilot is already running here. Run due pilot stop first.",
                )
                .held_by("due-pilot"));
        }

        let resumed = settings
            .resume
            .as_deref()
            .map(|id| {
                find_active(&self.roots, settings.provider, id).map_err(|error| Error::Refused {
                    reason: Refusal::NoSession,
                    message: format!("{} session lookup. {error}", settings.provider.name()),
                    session_id: None,
                    holder: None,
                    matches: Some(error.matches),
                    dialog: None,
                })
            })
            .transpose()?;
        if let Some(file) = &resumed {
            if file.id.len() != 36 || uuid::Uuid::parse_str(&file.id).is_err() {
                return Err(Error::Usage(
                    "The resolved session ID must be a UUID.".into(),
                ));
            }
            let status = status_of_checked(
                file,
                &self.roots,
                &SessionHost(self.host),
                SystemTime::now(),
            )?;
            let held = status
                .pilot
                .as_ref()
                .is_some_and(|pilot| pilot.live && !pilot.dead);
            if held || status.live.is_some() {
                let holder = if held {
                    Holder {
                        kind: if let Some(cwd) =
                            status.pilot.as_ref().and_then(|p| p.cwd.as_deref())
                        {
                            let held_slot = crate::state::Slot::here(&self.roots, cwd);
                            if held_slot.owner().is_ok() && self.server_owner(&held_slot).is_ok() {
                                "due-pilot"
                            } else {
                                "script-pilot"
                            }
                        } else {
                            "pilot"
                        }
                        .into(),
                        pid: None,
                    }
                } else {
                    let live = status.live.expect("a session holder");
                    Holder {
                        kind: format!("{}-{}", file.provider.name(), live.kind),
                        pid: Some(live.pid),
                    }
                };
                return Err(Error::Refused {
                    reason: if holder.kind.ends_with("-headless") {
                        Refusal::TurnOpen
                    } else {
                        Refusal::OpenElsewhere
                    },
                    message: format!(
                        "Session {} is held by {}. Finish or close it there before resuming.",
                        file.id, holder.kind
                    ),
                    session_id: Some(file.id.clone()),
                    holder: Some(holder),
                    matches: None,
                    dialog: None,
                });
            }
        }
        let id = resumed.as_ref().map(|file| file.id.clone()).or_else(|| {
            (settings.provider == Provider::Claude).then(|| uuid::Uuid::new_v4().to_string())
        });
        let binary = self
            .host
            .executable(settings.provider.name())
            .ok_or(Error::NotFound(settings.provider.name()))?;
        let (args, deny_files) = self.launch_args(settings, id.as_deref(), &binary)?;
        let script = format!(
            "exec {} {}\n",
            quote(checked_path(&binary)?),
            args.iter()
                .map(|arg| quote(arg))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let base = resumed
            .as_ref()
            .map(|file| file.path.metadata().map(|meta| meta.len()))
            .transpose()?
            .unwrap_or(0);

        let root = slot.dir.parent().expect("a pilot state root");
        fs::create_dir_all(root)?;
        let staging = if slot.dir.try_exists()? {
            None
        } else {
            Some(
                tempfile::Builder::new()
                    .prefix(".start-")
                    .tempdir_in(root)?,
            )
        };
        let staged = staging
            .as_ref()
            .map(|dir| crate::state::Slot::new(dir.path().to_owned()));
        let state = staged.as_ref().unwrap_or(slot);
        let _lock = state
            .lock()?
            .ok_or_else(|| state.refused(Refusal::Busy, "Pilot state changed. Retry."))?;
        if staged.is_some() {
            state.write("owner", "due")?;
        } else {
            state.owner()?;
        }
        if self.server_exists(slot)? {
            self.server_owner(slot)?;
            return Err(slot
                .refused(
                    Refusal::OpenElsewhere,
                    "A pilot is already running here. Run due pilot stop first.",
                )
                .held_by("due-pilot"));
        }

        for name in [
            "pane",
            "session-id",
            "session-file",
            "from",
            "prompt.txt",
            "draft.txt",
        ] {
            state.remove(name)?;
        }
        state.write_raw("launch.sh", &script)?;
        state.write("provider", settings.provider.name())?;
        state.write("cwd", checked_path(&self.cwd)?)?;
        state.write("started", millis(SystemTime::now()))?;
        if let Some(id) = &id {
            state.write("session-id", id)?;
        }
        if let Some(file) = &resumed
            && file.provider == Provider::Codex
        {
            state.write("session-file", checked_path(&file.path)?)?;
        }
        state.write("base", base)?;
        let token = uuid::Uuid::new_v4().to_string();
        state.write("server-token", &token)?;
        if let Some(dir) = staging {
            // Make all initial state visible together, with the lock held.
            fs::rename(dir.path(), &slot.dir).map_err(|error| {
                if slot.dir.is_dir() {
                    slot.refused(Refusal::Busy, "Another pilot command is starting. Retry.")
                } else {
                    error.into()
                }
            })?;
        }
        report(&changes, &deny_files);
        let pane = self.start_server(&env, &token)?;
        slot.write("pane", &pane)?;
        let began = Instant::now();
        let mut composer_since = None;
        loop {
            let view = self.capture(slot, &pane)?;
            if self.dead(slot, &pane)? {
                let status = self.display(slot, &pane, "#{pane_dead_status}")?;
                // macOS sh can return 126 for an absolute path that disappeared.
                if status == "127" || (status == "126" && !binary.try_exists()?) {
                    self.kill_server()?;
                    fs::remove_dir_all(&slot.dir)?;
                    return Err(Error::NotFound(settings.provider.name()));
                }
                return Err(slot.refused(
                    Refusal::Exited,
                    format!(
                        "The TUI exited at startup. Run due pilot stop, then start again.\n{}",
                        view.text
                    ),
                ));
            }
            let starting = settings.provider == Provider::Codex
                && codex_is_starting(&view.text)
                && composer_since.get_or_insert_with(Instant::now).elapsed() < STARTUP_COMPOSER;
            if view.at_prompt && !starting {
                return Ok((
                    Pilot {
                        cwd: Some(self.cwd.clone()),
                        provider: Some(settings.provider),
                        session_id: id,
                        file: resumed.map(|file| file.path),
                        state: crate::State::Idle,
                        state_dir: slot.dir.clone(),
                        problem: None,
                        owner: Some("due".into()),
                        taken: false,
                        watching: 0,
                    },
                    changes,
                ));
            }
            if began.elapsed() >= Duration::from_secs(15) {
                return Err(self.not_at_prompt(&view));
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn launch_args(
        &self,
        settings: &Start,
        id: Option<&str>,
        binary: &std::path::Path,
    ) -> Result<(Vec<String>, Vec<DenyFile>), Error> {
        let access = if settings.edit {
            Access::Edit
        } else {
            Access::Read
        };
        let effort = settings.effort.as_deref().unwrap_or("medium");
        let (mut args, deny_files) = match settings.provider {
            Provider::Claude => {
                let git = |cwd: &std::path::Path, args: &[&str]| {
                    let output = self.host.run("git", args, Mode::InDirectory(cwd)).ok()?;
                    output.success.then_some(output.stdout)
                };
                let (mut args, files) = interactive_claude_args_with_settings(
                    access,
                    &self.cwd,
                    settings.manual,
                    settings.net,
                    &git,
                    self.roots
                        .claude_projects
                        .parent()
                        .ok_or_else(|| Error::Usage("invalid Claude config directory".into()))?,
                    self.managed_settings.as_deref(),
                )
                .map_err(|error| Error::Usage(error.message))?;
                args.extend(
                    [
                        "--effort",
                        effort,
                        if settings.resume.is_some() {
                            "--resume"
                        } else {
                            "--session-id"
                        },
                        id.expect("Claude has a session id"),
                    ]
                    .map(str::to_owned),
                );
                (args, files)
            }
            Provider::Codex => {
                let mut args = interactive_codex_args(access, settings.net);
                args.extend(["-c".into(), format!("model_reasoning_effort=\"{effort}\"")]);
                if let Some(id) = id {
                    args.extend(["resume".into(), id.into()]);
                }
                args.extend(
                    ["-c", "check_for_update_on_startup=false", "--no-alt-screen"]
                        .map(str::to_owned),
                );
                if self.codex_has_shared_server(binary)? {
                    args.push("--no-daemon".into());
                }
                (args, Vec::new())
            }
        };
        if let Some(model) = &settings.model {
            let flag = if settings.provider == Provider::Claude {
                "--model"
            } else {
                "-m"
            };
            args.extend([flag.into(), model.clone()]);
        }
        Ok((args, deny_files))
    }

    /// Codex can run commands in a shared background server, which keeps the
    /// environment it was first started with. The filtered environment only
    /// reaches commands when the TUI runs without that server.
    fn codex_has_shared_server(&self, binary: &std::path::Path) -> Result<bool, Error> {
        let help = self
            .host
            .run(checked_path(binary)?, &["--help"], Mode::Capture)?;
        if !help.success {
            return Err(Error::Failed(format!(
                "codex --help failed, so Pilot cannot tell whether Codex shares a background server: {}",
                help.detail()
            )));
        }
        Ok(help.text().contains("--no-daemon"))
    }

    fn start_server(&self, env: &BTreeMap<String, String>, token: &str) -> Result<String, Error> {
        let launch = self.slot.dir.canonicalize()?.join("launch.sh");
        let launch = tmux_arg(checked_path(&launch)?);
        let cwd = tmux_arg(&checked_path(&self.cwd)?.replace('#', "##"));
        let output = self.command(
            &self.slot,
            &[
                "-f",
                "/dev/null",
                "-u",
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-s",
                "pilot",
                "-x",
                "132",
                "-y",
                "44",
                "-c",
                &cwd,
                "/bin/sh",
                &launch,
                ";",
                "set-option",
                "-g",
                "remain-on-exit",
                "on",
                ";",
                "set-option",
                "-g",
                "focus-events",
                "on",
                ";",
                "set-option",
                "-g",
                "status-right-length",
                "50",
                ";",
                "set-option",
                "-g",
                "status-right",
                STATUS_HINT,
                ";",
                "set-option",
                "-s",
                "@due-owner",
                token,
            ],
            Mode::Start(env),
            "start the pilot",
        )?;
        Ok(output.text().trim().to_owned())
    }

    pub(crate) fn not_at_prompt(&self, view: &crate::Screen) -> Error {
        let found = due_session::dialog(&view.text);
        let shows = match &found {
            Some(found) if found.kind != due_session::DialogKind::Unknown => {
                format!("The TUI shows a {} dialog.", found.kind.name())
            }
            Some(_) => "The TUI shows a dialog that Pilot does not recognize.".into(),
            None => "The TUI is not at its prompt.".into(),
        };
        let mut error = self.slot.refused(
            Refusal::NotAtPrompt,
            format!(
                "{shows} Use due pilot take or due pilot key to answer it.\n{}",
                view.text
            ),
        );
        if let Error::Refused { dialog, .. } = &mut error {
            *dialog = found.map(Box::new);
        }
        error
    }
}

/// Codex draws a composer before it knows whether to show a dialog or a resumed
/// session. Its footer has only the shortcut hint. The finished one also names
/// the model and folder.
fn codex_is_starting(screen: &str) -> bool {
    let mut lines = screen.lines().rev().filter(|line| !line.trim().is_empty());
    lines
        .next()
        .is_some_and(|line| line.trim() == "? for shortcuts")
        && lines.next().is_some_and(|line| line.starts_with('›'))
}
