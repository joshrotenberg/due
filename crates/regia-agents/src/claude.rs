//! Claude Code.

use std::io;
use std::path::Path;
use std::process::Command;

use due_core::Access;
use due_session::{Machine, Provider, Roots, SessionFile, find_active};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream, StreamExt};
use regia::agent::{
    Agent, AgentError, Draft, Event, Holder, Launch, LaunchCtx, Launched, Mark, Status, TurnSource,
};
use regia::pane::{Capture, Keys, Screen};

use crate::screen::{self, View};
use crate::transcript::{follow, length, offset_mark, parse_offset};

/// Claude Code, run with Due's access policy.
///
/// The policy comes from `due-core`: Claude Code's sandbox, permission
/// rules scoped to the working directory, hooks off, and an environment
/// with credentials and the caller's tmux variables filtered out. Read
/// access is the default; [`Claude::edit`] lets it change files in the
/// working directory.
///
/// A new session gets a session id before it starts, so its transcript is
/// known from the first turn. Turns are read from that transcript.
#[derive(Debug, Clone)]
pub struct Claude {
    program: String,
    access: Access,
    net: bool,
    manual: bool,
    model: Option<String>,
    effort: Option<String>,
    args: Vec<String>,
    roots: Roots,
}

impl Default for Claude {
    fn default() -> Self {
        Self::new()
    }
}

impl Claude {
    /// `claude` from `PATH`, with read access, no network, and session
    /// files found where Claude Code keeps them (`CLAUDE_CONFIG_DIR` or
    /// `~/.claude`).
    pub fn new() -> Self {
        Self {
            program: "claude".into(),
            access: Access::Read,
            net: false,
            manual: false,
            model: None,
            effort: None,
            args: Vec::new(),
            roots: Roots::from_env(),
        }
    }

    /// The program to run instead of `claude`.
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

    /// Ask before every tool call instead of using the policy's
    /// permission mode. Each question shows as a [`Status::Dialog`].
    pub fn manual(mut self) -> Self {
        self.manual = true;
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

    /// More arguments, after the policy's.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Where to find session files and process records.
    pub fn roots(mut self, roots: Roots) -> Self {
        self.roots = roots;
        self
    }
}

impl Agent for Claude {
    fn name(&self) -> &str {
        "claude"
    }

    fn launch(&self, ctx: &LaunchCtx) -> Result<Launch, AgentError> {
        let mut args = due_core::oneshot::interactive_claude_args(
            self.access,
            &ctx.cwd,
            self.manual,
            self.net,
            &git,
        )
        .map_err(io::Error::other)?;
        let id = match &ctx.resume {
            Some(id) => {
                args.extend(["--resume".into(), id.clone()]);
                id.clone()
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                args.extend(["--session-id".into(), id.clone()]);
                id
            }
        };
        if let Some(model) = &self.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(effort) = &self.effort {
            args.extend(["--effort".into(), effort.clone()]);
        }
        args.extend(self.args.iter().cloned());
        let mut launch = Launch::new(&self.program);
        launch.args = args;
        launch.env =
            due_core::oneshot::interactive_env(due_core::Provider::Claude, std::env::vars_os());
        launch.session_id = Some(id);
        Ok(launch)
    }

    fn capture(&self) -> Capture {
        screen::capture()
    }

    fn classify(&self, screen: &Screen) -> Status {
        View::new(screen).status()
    }

    fn draft(&self, screen: &Screen, typed: &str) -> Draft {
        View::new(screen).draft(typed)
    }

    fn interrupt(&self) -> Keys {
        Keys::from(["Escape"])
    }

    /// Ctrl-U empties the composer: a typed line, or the placeholder a
    /// multi-line paste becomes.
    fn clear(&self) -> Keys {
        Keys::from(["C-u"])
    }

    /// Ctrl-C twice: the first asks to press it again, the second exits.
    fn quit(&self) -> Option<Keys> {
        Some(Keys::from(["C-c", "C-c"]))
    }

    fn turns(&self, launched: &Launched) -> Box<dyn TurnSource> {
        Box::new(ClaudeTurns {
            roots: self.roots.clone(),
            session_id: launched.session_id.clone(),
        })
    }

    /// A Claude Code process that has the session, from the records
    /// Claude Code keeps for its processes.
    fn in_use(&self, session_id: &str) -> Result<Option<Holder>, AgentError> {
        let live = due_session::claude_live(&self.roots, &Machine);
        Ok(live.get(session_id).map(|live| Holder::Process {
            pid: live.pid,
            kind: format!("claude-{}", live.kind),
        }))
    }
}

/// Turns of one Claude Code session, read from its transcript.
struct ClaudeTurns {
    roots: Roots,
    session_id: Option<String>,
}

fn transcript(roots: &Roots, id: &str) -> Option<SessionFile> {
    find_active(roots, Provider::Claude, id)
        .ok()
        .filter(|file| file.id == id)
}

impl TurnSource for ClaudeTurns {
    fn mark(&mut self, _prompt: &str) -> BoxFuture<'_, Result<Mark, AgentError>> {
        Box::pin(async move {
            let id = self.session_id.as_deref().ok_or_else(no_id)?;
            let file = transcript(&self.roots, id);
            Ok(offset_mark(length(
                file.as_ref().map(|f| f.path.as_path()),
            )?))
        })
    }

    fn events(&mut self, mark: &Mark) -> BoxStream<'static, Result<Event, AgentError>> {
        let from = match parse_offset(mark) {
            Ok(from) => from,
            Err(error) => return stream::iter([Err(error)]).boxed(),
        };
        let Some(id) = self.session_id.clone() else {
            return stream::iter([Err(no_id())]).boxed();
        };
        let roots = self.roots.clone();
        follow(move || Ok(transcript(&roots, &id)), from)
    }

    fn session_id(&self) -> Option<String> {
        self.session_id.clone()
    }
}

fn no_id() -> AgentError {
    AgentError::Unsupported {
        agent: "claude".into(),
        what: "follow a session with no session id".into(),
    }
}

/// Runs git for the policy's probe of linked Git directories.
fn git(cwd: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_session_gets_an_id_and_a_resumed_one_keeps_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let claude = Claude::new().model("opus").effort("low").arg("--verbose");
        let launch = claude.launch(&LaunchCtx::new(dir.path())).unwrap();
        let id = launch.session_id.clone().unwrap();
        assert!(uuid::Uuid::parse_str(&id).is_ok());
        let args = launch.args.join(" ");
        assert!(args.contains(&format!("--session-id {id}")), "{args}");
        assert!(args.contains("--model opus"), "{args}");
        assert!(args.ends_with("--effort low --verbose"), "{args}");
        assert_eq!(launch.program, "claude");
        assert!(!launch.env.is_empty());

        let resumed = claude
            .launch(&LaunchCtx::new(dir.path()).resume("abc"))
            .unwrap();
        assert_eq!(resumed.session_id.as_deref(), Some("abc"));
        assert!(resumed.args.join(" ").contains("--resume abc"));
    }

    #[test]
    fn a_turn_needs_a_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots::new(dir.path(), dir.path(), dir.path());
        let mut turns = ClaudeTurns {
            roots,
            session_id: None,
        };
        let mut events = turns.events(&offset_mark(0));
        let first = futures_util::FutureExt::now_or_never(events.next()).flatten();
        assert!(matches!(first, Some(Err(AgentError::Unsupported { .. }))));
    }
}
