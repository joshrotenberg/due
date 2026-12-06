//! Codex.

use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use due_core::Access;
use due_session::{Machine, Provider, Roots, SessionFile, find_active, find_new_codex_tui};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream, StreamExt};
use regia::agent::{
    Agent, AgentError, Draft, Event, Holder, Launch, LaunchCtx, Launched, Mark, Status, TurnSource,
};
use regia::pane::{Capture, Keys, Screen};

use crate::screen::{self, View};
use crate::transcript::{follow, length, offset_mark, parse_offset};

/// The prefix of a mark for the first turn of a new session, before its
/// rollout file is known. The rest is the launch time in milliseconds.
const NEW: &str = "new:";

/// Codex, run with Due's access policy.
///
/// The policy comes from `due-core`: Codex's sandbox for the chosen
/// access, its approval settings, and an environment with credentials and
/// the caller's tmux variables filtered out. Read access is the default;
/// [`Codex::edit`] lets it change files in the working directory. Codex
/// runs inline (`--no-alt-screen`) without its update check, and without
/// its shared background server where the CLI has one, so that commands
/// get the filtered environment.
///
/// Codex picks its session id itself and writes its rollout file with
/// the first prompt. The first turn finds the file by the launch time,
/// the working directory and the prompt; later turns find it by the id.
#[derive(Debug, Clone)]
pub struct Codex {
    program: String,
    access: Access,
    net: bool,
    model: Option<String>,
    effort: Option<String>,
    args: Vec<String>,
    roots: Roots,
}

impl Default for Codex {
    fn default() -> Self {
        Self::new()
    }
}

impl Codex {
    /// `codex` from `PATH`, with read access, no network, and rollout
    /// files found where Codex keeps them (`CODEX_HOME` or `~/.codex`).
    pub fn new() -> Self {
        Self {
            program: "codex".into(),
            access: Access::Read,
            net: false,
            model: None,
            effort: None,
            args: Vec::new(),
            roots: Roots::from_env(),
        }
    }

    /// The program to run instead of `codex`.
    pub fn program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    /// Let it edit files in the working directory.
    pub fn edit(mut self) -> Self {
        self.access = Access::Edit;
        self
    }

    /// Let its sandbox reach the network.
    pub fn net(mut self) -> Self {
        self.net = true;
        self
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Reasoning effort, such as `low`, `medium` or `high`.
    pub fn effort(mut self, effort: impl Into<String>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    /// More arguments, after the others.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Where to find rollout files and writer locks.
    pub fn roots(mut self, roots: Roots) -> Self {
        self.roots = roots;
        self
    }

    /// Whether this Codex can share a background server, which keeps the
    /// environment it was first started with. Its help names
    /// `--no-daemon` then.
    fn has_shared_server(&self) -> Result<bool, AgentError> {
        let help = Command::new(&self.program).arg("--help").output()?;
        if !help.status.success() {
            return Err(io::Error::other(format!(
                "{} --help failed, so whether it shares a background server is unknown",
                self.program
            ))
            .into());
        }
        Ok(String::from_utf8_lossy(&help.stdout).contains("--no-daemon"))
    }
}

impl Agent for Codex {
    fn name(&self) -> &str {
        "codex"
    }

    fn launch(&self, ctx: &LaunchCtx) -> Result<Launch, AgentError> {
        let mut args = due_core::oneshot::interactive_codex_args(self.access, self.net);
        if let Some(effort) = &self.effort {
            args.extend(["-c".into(), format!("model_reasoning_effort=\"{effort}\"")]);
        }
        if let Some(id) = &ctx.resume {
            args.extend(["resume".into(), id.clone()]);
        }
        args.extend(
            ["-c", "check_for_update_on_startup=false", "--no-alt-screen"].map(str::to_owned),
        );
        if self.has_shared_server()? {
            args.push("--no-daemon".into());
        }
        if let Some(model) = &self.model {
            args.extend(["-m".into(), model.clone()]);
        }
        args.extend(self.args.iter().cloned());
        let mut launch = Launch::new(&self.program);
        launch.args = args;
        launch.env =
            due_core::oneshot::interactive_env(due_core::Provider::Codex, std::env::vars_os());
        launch.session_id = ctx.resume.clone();
        Ok(launch)
    }

    fn capture(&self) -> Capture {
        screen::capture()
    }

    /// As [`View::status`], except that the composer Codex draws before
    /// it knows whether to show a dialog or a resumed session is starting.
    fn classify(&self, screen: &Screen) -> Status {
        let view = View::new(screen);
        match view.status() {
            Status::Ready if starting(&view.text()) => Status::Starting,
            status => status,
        }
    }

    fn draft(&self, screen: &Screen, typed: &str) -> Draft {
        View::new(screen).draft(typed)
    }

    fn interrupt(&self) -> Keys {
        Keys::from(["Escape"])
    }

    /// Ctrl-C empties the composer, every line of it. (Ctrl-U clears only
    /// the line the cursor is on.)
    fn clear(&self) -> Keys {
        Keys::from(["C-c"])
    }

    /// Ctrl-C twice: the first asks to press it again, the second exits.
    fn quit(&self) -> Option<Keys> {
        Some(Keys::from(["C-c", "C-c"]))
    }

    fn turns(&self, launched: &Launched) -> Box<dyn TurnSource> {
        Box::new(CodexTurns {
            roots: self.roots.clone(),
            cwd: launched
                .cwd
                .canonicalize()
                .unwrap_or_else(|_| launched.cwd.clone()),
            launched: launched.created,
            session_id: Arc::new(Mutex::new(launched.session_id.clone())),
            pending: None,
        })
    }

    /// A Codex process that holds the session's writer lock.
    fn in_use(&self, session_id: &str) -> Result<Option<Holder>, AgentError> {
        let live = due_session::codex_live(&self.roots, &Machine)?;
        Ok(live.get(session_id).map(|live| Holder::Process {
            pid: live.pid,
            kind: format!("codex-{}", live.kind),
        }))
    }
}

/// Codex draws a composer before it knows whether to show a dialog or a
/// resumed session. Its footer then has only the shortcut hint; the
/// finished one also names the model and folder.
fn starting(screen: &str) -> bool {
    let mut lines = screen.lines().rev().filter(|line| !line.trim().is_empty());
    lines
        .next()
        .is_some_and(|line| line.trim() == "? for shortcuts")
        && lines.next().is_some_and(|line| line.starts_with('›'))
}

/// Turns of one Codex session, read from its rollout file.
struct CodexTurns {
    roots: Roots,
    /// The working directory, as Codex records it.
    cwd: PathBuf,
    /// When the session was launched.
    launched: SystemTime,
    /// Set by the follower when it finds the first turn's rollout.
    session_id: Arc<Mutex<Option<String>>>,
    /// The first turn's mark and prompt, which find its rollout.
    pending: Option<(Mark, String)>,
}

fn rollout(roots: &Roots, id: &str) -> Option<SessionFile> {
    find_active(roots, Provider::Codex, id)
        .ok()
        .filter(|file| file.id == id)
}

impl CodexTurns {
    fn known(&self) -> Option<String> {
        self.session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl TurnSource for CodexTurns {
    fn mark(&mut self, prompt: &str) -> BoxFuture<'_, Result<Mark, AgentError>> {
        let prompt = prompt.to_owned();
        Box::pin(async move {
            if let Some(id) = self.known() {
                let file = rollout(&self.roots, &id);
                return Ok(offset_mark(length(
                    file.as_ref().map(|f| f.path.as_path()),
                )?));
            }
            let since = self
                .launched
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let mark = Mark::new(format!("{NEW}{since}"));
            self.pending = Some((mark.clone(), prompt));
            Ok(mark)
        })
    }

    fn events(&mut self, mark: &Mark) -> BoxStream<'static, Result<Event, AgentError>> {
        let roots = self.roots.clone();
        if let Some(since) = mark.as_str().strip_prefix(NEW) {
            let Ok(since) = since.parse::<u64>() else {
                return stream::iter([Err(AgentError::UnknownMark(mark.as_str().to_owned()))])
                    .boxed();
            };
            let started = UNIX_EPOCH + Duration::from_millis(since);
            // Another handle has no prompt, and matches by launch time and
            // folder alone.
            let prompt = match self.pending.take() {
                Some((pending, prompt)) if pending == *mark => Some(prompt),
                _ => None,
            };
            let cwd = self.cwd.clone();
            let found = self.session_id.clone();
            return follow(
                move || {
                    let known = found
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    let file = match known {
                        Some(id) => rollout(&roots, &id),
                        None => find_new_codex_tui(&roots, &cwd, started, prompt.as_deref()),
                    };
                    if let Some(file) = &file {
                        *found
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some(file.id.clone());
                    }
                    Ok(file)
                },
                0,
            );
        }
        let from = match parse_offset(mark) {
            Ok(from) => from,
            Err(error) => return stream::iter([Err(error)]).boxed(),
        };
        let Some(id) = self.known() else {
            return stream::iter([Err(AgentError::Unsupported {
                agent: "codex".into(),
                what: "follow a turn of a session whose id is not known".into(),
            })])
            .boxed();
        };
        follow(move || Ok(rollout(&roots, &id)), from)
    }

    fn session_id(&self) -> Option<String> {
        self.known()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bare_startup_composer_is_starting() {
        assert!(starting(
            "  >_ OpenAI Codex\n› Ask Codex to do anything\n\n  ? for shortcuts"
        ));
        assert!(!starting(
            "› Ask Codex to do anything\n  model · /work\n  ? for shortcuts"
        ));
    }

    #[tokio::test]
    async fn the_first_mark_names_the_launch_and_later_ones_an_offset() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots::new(dir.path(), dir.path(), dir.path());
        let mut turns = CodexTurns {
            roots,
            cwd: dir.path().to_owned(),
            launched: UNIX_EPOCH + Duration::from_millis(1_700_000_000_000),
            session_id: Arc::new(Mutex::new(None)),
            pending: None,
        };
        let mark = turns.mark("Review.").await.unwrap();
        assert_eq!(mark.as_str(), "new:1700000000000");
        assert_eq!(turns.pending.as_ref().unwrap().1, "Review.");

        *turns.session_id.lock().unwrap() = Some("abc".into());
        assert_eq!(turns.mark("Again.").await.unwrap().as_str(), "0");
        assert_eq!(turns.session_id().as_deref(), Some("abc"));
    }
}
