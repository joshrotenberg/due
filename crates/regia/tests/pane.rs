//! Panes against real tmux.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use futures_util::StreamExt;
use regia::Server;
use regia::pane::{Capture, Keys, PaneError, Spawn};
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

/// A started server in a temporary directory, killed on drop.
struct Running {
    server: Server,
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
        Some(Self { server, dir })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .args(["-S"])
            .arg(self.dir.path().join("tmux"))
            .arg("kill-server")
            .output();
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .expect("timed out")
}

fn path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
}

#[tokio::test]
async fn the_program_gets_exactly_the_given_environment() {
    let Some(run) = Running::start().await else {
        return;
    };
    let pane = within(
        run.server.spawn(
            Spawn::new("env", "/usr/bin/env")
                .env("REGIA_VALUE", "it's a \"value\" with $HOME")
                .env("PATH", "/usr/bin:/bin"),
        ),
    )
    .await
    .unwrap();
    assert_eq!(within(pane.exited()).await.unwrap(), Some(0));

    let screen = within(pane.capture(Capture::visible())).await.unwrap();
    let mut names: Vec<_> = screen
        .lines
        .iter()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name.to_owned()))
        .collect();
    names.sort();
    assert_eq!(names, ["PATH", "REGIA_VALUE", "TERM"], "{}", screen.text());
    assert!(
        screen.contains("REGIA_VALUE=it's a \"value\" with $HOME"),
        "{}",
        screen.text()
    );
}

#[tokio::test]
async fn typed_text_and_keys_reach_a_shell() {
    let Some(run) = Running::start().await else {
        return;
    };
    let pane = within(
        run.server.spawn(
            Spawn::new("shell", "/bin/sh")
                .env("PATH", path())
                .env("PS1", "regia$ ")
                .cwd(run.dir.path()),
        ),
    )
    .await
    .unwrap();
    within(pane.wait_until(|s| s.contains("regia$")))
        .await
        .unwrap();

    within(pane.type_text("echo typed-$((40+2))"))
        .await
        .unwrap();
    within(pane.send(&Keys::from(["Enter"]))).await.unwrap();
    let screen = within(pane.wait_until(|s| s.lines.iter().any(|l| l == "typed-42")))
        .await
        .unwrap();
    assert!(screen.cursor.1 > 0);

    let state = within(pane.state()).await.unwrap();
    assert!(state.alive);
    assert_eq!(state.size, (80, 24));
    assert!(state.pid.is_some());
    let age = std::time::SystemTime::now()
        .duration_since(state.created)
        .unwrap();
    assert!(age < Duration::from_secs(60), "{age:?}");
}

#[tokio::test]
async fn pasted_text_arrives_whole() {
    let Some(run) = Running::start().await else {
        return;
    };
    let pane = within(
        run.server
            .spawn(Spawn::new("cat", "/bin/cat").env("PATH", path())),
    )
    .await
    .unwrap();
    within(pane.paste("first line\nsecond 'line' $x\n"))
        .await
        .unwrap();
    within(pane.wait_until(|s| {
        s.lines.iter().filter(|l| *l == "first line").count() >= 1
            && s.lines.iter().any(|l| l == "second 'line' $x")
    }))
    .await
    .unwrap();
}

#[tokio::test]
async fn output_streams_and_exit_status_is_reported() {
    let Some(run) = Running::start().await else {
        return;
    };
    // The second read keeps the program alive while its output is read,
    // so the stream is not racing the program's exit.
    let pane = within(
        run.server.spawn(
            Spawn::new("job", "/bin/sh")
                .args(["-c", "read line; echo got-$line; read rest; exit 3"])
                .env("PATH", path()),
        ),
    )
    .await
    .unwrap();
    let mut output = within(pane.output()).await.unwrap();
    within(pane.type_text("abc")).await.unwrap();
    within(pane.send(&Keys::from(["Enter"]))).await.unwrap();

    let mut seen = Vec::new();
    let found = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(data) = output.next().await {
            seen.extend(data);
            if String::from_utf8_lossy(&seen).contains("got-abc") {
                return true;
            }
        }
        false
    })
    .await;
    if found != Ok(true) {
        let screen = pane.capture(Capture::visible()).await;
        let state = pane.state().await;
        panic!(
            "no got-abc in the output stream ({found:?}): output {:?}, screen {screen:?}, state {state:?}",
            String::from_utf8_lossy(&seen)
        );
    }
    within(pane.send(&Keys::from(["Enter"]))).await.unwrap();
    assert_eq!(within(pane.exited()).await.unwrap(), Some(3));
    assert!(!within(pane.state()).await.unwrap().alive);
}

#[tokio::test]
async fn sessions_are_listed_reopened_resized_and_killed() {
    let Some(run) = Running::start().await else {
        return;
    };
    let pane = within(
        run.server
            .spawn(Spawn::new("one", "/bin/cat").env("PATH", path())),
    )
    .await
    .unwrap();
    let again = within(run.server.spawn(Spawn::new("one", "/bin/cat")))
        .await
        .unwrap_err();
    assert!(matches!(again, PaneError::NameTaken(_)), "{again:?}");

    let reopened = within(run.server.pane("one")).await.unwrap();
    assert_eq!(reopened.id(), pane.id());

    within(pane.resize(100, 30)).await.unwrap();
    assert_eq!(within(pane.state()).await.unwrap().size, (100, 30));

    // The watcher is a control client; no person is attached.
    let _changes = within(pane.changes()).await.unwrap();
    let clients = within(pane.clients()).await.unwrap();
    assert!(clients.iter().all(|c| c.control), "{clients:?}");
    assert!(!clients.is_empty());

    within(pane.kill()).await.unwrap();
    assert!(matches!(within(pane.state()).await, Err(PaneError::Gone)));
    assert!(!run.dir.path().join("state/launch/one.sh").exists());
    assert!(matches!(
        within(run.server.pane("one")).await,
        Err(PaneError::Gone)
    ));
}

#[tokio::test]
async fn respawn_runs_the_program_again() {
    let Some(run) = Running::start().await else {
        return;
    };
    let pane = within(
        run.server.spawn(
            Spawn::new("again", "/bin/sh")
                .args(["-c", "echo run-$$; exit 0"])
                .env("PATH", path()),
        ),
    )
    .await
    .unwrap();
    within(pane.exited()).await.unwrap();
    let first = within(pane.capture(Capture::visible())).await.unwrap();

    within(pane.respawn()).await.unwrap();
    within(pane.exited()).await.unwrap();
    let second = within(pane.capture(Capture::visible())).await.unwrap();
    let runs = |s: &regia::pane::Screen| {
        s.lines
            .iter()
            .filter(|l| l.starts_with("run-"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(runs(&first).len(), 1, "{}", first.text());
    assert!(!runs(&second).is_empty(), "{}", second.text());
    assert_ne!(runs(&first), runs(&second));
}

#[tokio::test]
async fn killing_the_server_removes_launch_scripts() {
    let Some(run) = Running::start().await else {
        return;
    };
    within(
        run.server
            .spawn(Spawn::new("x", "/bin/cat").env("PATH", path())),
    )
    .await
    .unwrap();
    assert!(run.dir.path().join("state/launch/x.sh").exists());
    within(run.server.kill()).await.unwrap();
    assert!(!run.dir.path().join("state").exists());
}
