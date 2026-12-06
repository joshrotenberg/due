//! The Shell agent against real tmux.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use futures_util::StreamExt;
use regia::Server;
use regia::agent::{
    Agent, Draft, End, Event, LaunchCtx, Launched, Outcome, Shell, Status, TurnSource,
};
use regia::pane::{Keys, Pane};
use regia::server::{MIN_TMUX, tmux_version};
use regia::transport::Socket;

fn tmux_ready() -> bool {
    let version = Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let ok = tmux_version(&version).is_some_and(|v| v >= MIN_TMUX);
    if !ok {
        eprintln!("skipping real tmux test: need tmux 3.7 or newer, found {version:?}");
    }
    ok
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .expect("timed out")
}

/// A shell running in a server in a temporary directory, killed on drop.
struct Running {
    shell: Shell,
    pane: Pane,
    turns: Box<dyn TurnSource>,
    dir: tempfile::TempDir,
}

impl Running {
    async fn start() -> Option<Self> {
        if !tmux_ready() {
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let server = Server::builder("test")
            .socket(Socket::Path(dir.path().join("tmux")))
            .state_dir(dir.path().join("state"))
            .default_size(80, 24)
            .start()
            .await
            .unwrap();
        let shell = Shell::new();
        let launch = shell.launch(&LaunchCtx::new(dir.path())).unwrap();
        let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        let pane = within(server.spawn(launch.spawn("sh", dir.path()).env("PATH", path)))
            .await
            .unwrap();
        within(pane.wait_until(|s| shell.classify(s) == Status::Ready))
            .await
            .unwrap();
        let created = within(pane.state()).await.unwrap().created;
        let turns = shell.turns(&Launched {
            session_id: None,
            cwd: dir.path().to_owned(),
            pane: pane.clone(),
            created,
        });
        Some(Self {
            shell,
            pane,
            turns,
            dir,
        })
    }

    /// Run one command as a turn and return its events.
    async fn turn(&mut self, command: &str) -> Vec<Event> {
        let mark = within(self.turns.mark(command)).await.unwrap();
        let line = self.shell.input(command, &mark);
        within(self.pane.paste(&line)).await.unwrap();
        let shell = &self.shell;
        within(
            self.pane
                .wait_until(|s| shell.draft(s, &line) == Draft::Exact),
        )
        .await
        .unwrap();
        within(self.pane.send(&Keys::from(["Enter"])))
            .await
            .unwrap();

        let mut stream = self.turns.events(&mark);
        let mut events = Vec::new();
        within(async {
            while let Some(event) = stream.next().await {
                let event = event.unwrap();
                let last = matches!(event, Event::Ended(_));
                events.push(event);
                if last {
                    break;
                }
            }
        })
        .await;
        events
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(self.dir.path().join("tmux"))
            .arg("kill-server")
            .output();
    }
}

fn outcome(events: &[Event]) -> &Outcome {
    match events.last() {
        Some(Event::Ended(outcome)) => outcome,
        other => panic!("turn did not end: {other:?}"),
    }
}

#[tokio::test]
async fn a_command_is_one_turn_with_its_output_and_status() {
    let Some(mut run) = Running::start().await else {
        return;
    };
    let events = run.turn("echo hi; echo \"it's 100%\"; false").await;
    assert_eq!(events[0], Event::Accepted { prompt: None });
    assert_eq!(events[1], Event::Started);
    assert_eq!(
        &events[2..4],
        [Event::Text("hi".into()), Event::Text("it's 100%".into())]
    );
    let outcome = outcome(&events);
    assert_eq!(outcome.end, End::Ended);
    assert_eq!(outcome.text, "hi\nit's 100%");
    assert_eq!(outcome.code, Some(1));

    let shell = &run.shell;
    within(run.pane.wait_until(|s| shell.classify(s) == Status::Ready))
        .await
        .unwrap();
}

#[tokio::test]
async fn state_carries_over_between_turns() {
    let Some(mut run) = Running::start().await else {
        return;
    };
    std::fs::create_dir(run.dir.path().join("sub")).unwrap();
    let events = run.turn("cd sub && x=kept").await;
    assert_eq!(outcome(&events).code, Some(0));
    assert_eq!(outcome(&events).text, "");

    let events = run.turn("basename \"$PWD\"; echo $x").await;
    assert_eq!(outcome(&events).text, "sub\nkept");
}

#[tokio::test]
async fn multi_line_commands_and_long_output_arrive_whole() {
    let Some(mut run) = Running::start().await else {
        return;
    };
    let events = run
        .turn("for i in 1 2 3; do\n  printf 'line %s\\n' \"$i\"\ndone\nseq 1 200 | tail -n 1")
        .await;
    assert_eq!(outcome(&events).text, "line 1\nline 2\nline 3\n200");
}

#[tokio::test]
async fn an_unknown_mark_is_an_error() {
    let Some(mut run) = Running::start().await else {
        return;
    };
    let mut stream = run.turns.events(&regia::agent::Mark::new("nope"));
    assert!(matches!(
        within(stream.next()).await,
        Some(Err(regia::agent::AgentError::UnknownMark(_)))
    ));
}
