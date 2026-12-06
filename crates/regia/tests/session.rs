//! Sessions and drivers against real tmux, with the Shell agent.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use regia::agent::{End, Holder, Shell, Status};
use regia::pane::{Pane, Spawn};
use regia::server::{MIN_TMUX, tmux_version};
use regia::session::Keyboard;
use regia::transport::Socket;
use regia::{Refusal, Server, Session, SessionError};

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
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("timed out")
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

    async fn shell(&self, name: &str) -> Session<Shell> {
        within(
            self.server
                .session(name, Shell::new())
                .cwd(self.dir.path())
                .start(),
        )
        .await
        .unwrap()
    }

    /// A tmux client attached to `session`, run inside another session
    /// of the same server so that it has a terminal.
    async fn person(&self, session: &str, read_only: bool) -> Pane {
        let mut args = vec![
            "-S".to_owned(),
            self.dir.path().join("tmux").display().to_string(),
            "attach-session".to_owned(),
            "-t".to_owned(),
            format!("={session}"),
        ];
        if read_only {
            args.push("-r".into());
        }
        let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        let name = format!("person-{session}-{read_only}");
        within(
            self.server
                .spawn(Spawn::new(name, "tmux").args(args).env("PATH", path)),
        )
        .await
        .unwrap()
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

fn refusal(result: Result<impl std::fmt::Debug, SessionError>) -> Refusal {
    match result {
        Err(SessionError::Refused(refusal)) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_submitted_prompt_becomes_a_turn() {
    let Some(run) = Running::start().await else {
        return;
    };
    let session = run.shell("sh").await;
    assert_eq!(within(session.status()).await.unwrap(), Status::Ready);

    let turn = within(session.submit("echo hi; false")).await.unwrap();
    let outcome = within(turn.wait()).await.unwrap();
    assert_eq!(outcome.end, End::Ended);
    assert_eq!(outcome.text, "hi");
    assert_eq!(outcome.code, Some(1));
    let current = within(session.current_turn()).await.unwrap().unwrap();
    assert!(current.is_over());
    assert_eq!(current.turn_ref(), turn.turn_ref());

    within(session.ready()).await.unwrap();
    let turn = within(session.submit("echo again")).await.unwrap();
    assert_eq!(within(turn.wait()).await.unwrap().text, "again");
}

#[tokio::test]
async fn one_driver_at_a_time_across_handles() {
    let Some(run) = Running::start().await else {
        return;
    };
    let session = run.shell("sh").await;
    let other = within(Session::open(&run.server, "sh", Shell::new()))
        .await
        .unwrap();

    let driver = within(session.drive()).await.unwrap();
    match refusal(within(other.drive()).await) {
        Refusal::Held(Holder::Lease { pid, .. }) => assert_eq!(pid, std::process::id()),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        refusal(within(other.submit("echo x")).await),
        Refusal::Held(Holder::Lease { .. })
    ));
    drop(driver);

    let turn = within(other.submit("echo from-other")).await.unwrap();
    assert_eq!(within(turn.wait()).await.unwrap().text, "from-other");
}

#[tokio::test]
async fn a_busy_session_refuses_a_second_prompt() {
    let Some(run) = Running::start().await else {
        return;
    };
    let session = run.shell("sh").await;
    let turn = within(session.submit("sleep 1; echo slept")).await.unwrap();
    assert_eq!(
        refusal(within(session.submit("echo no")).await),
        Refusal::NotReady(Status::Busy)
    );
    // Another handle has no current turn, but the screen shows the work.
    let other = within(Session::open(&run.server, "sh", Shell::new()))
        .await
        .unwrap();
    assert_eq!(
        refusal(within(other.submit("echo no")).await),
        Refusal::NotReady(Status::Busy)
    );
    assert_eq!(within(turn.wait()).await.unwrap().text, "slept");
}

#[tokio::test]
async fn a_person_at_the_keyboard_blocks_typing() {
    let Some(run) = Running::start().await else {
        return;
    };
    let session = run.shell("sh").await;

    let watcher = run.person("sh", true).await;
    within(async {
        while within(session.keyboard()).await.unwrap().watchers == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(
        within(session.keyboard()).await.unwrap(),
        Keyboard {
            person: false,
            watchers: 1
        }
    );
    let turn = within(session.submit("echo watched")).await.unwrap();
    assert_eq!(within(turn.wait()).await.unwrap().text, "watched");
    within(session.ready()).await.unwrap();

    let person = run.person("sh", false).await;
    within(async {
        while !within(session.keyboard()).await.unwrap().person {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(
        refusal(within(session.submit("echo no")).await),
        Refusal::Held(Holder::Person)
    );
    let driver = within(session.drive()).await.unwrap();
    assert_eq!(
        refusal(within(driver.interrupt()).await),
        Refusal::Held(Holder::Person)
    );
    drop(driver);

    within(person.kill()).await.unwrap();
    within(watcher.kill()).await.unwrap();
    let turn = within(session.submit("echo mine")).await.unwrap();
    assert_eq!(within(turn.wait()).await.unwrap().text, "mine");
}

#[tokio::test]
async fn text_someone_else_typed_is_a_conflict() {
    let Some(run) = Running::start().await else {
        return;
    };
    let session = run.shell("sh").await;
    let driver = within(session.drive()).await.unwrap();
    within(driver.pane().type_text("echo stranger"))
        .await
        .unwrap();
    within(async {
        while !matches!(session.status().await.unwrap(), Status::Drafting(_)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;

    match refusal(within(driver.submit("echo mine")).await) {
        Refusal::DraftConflict { screen } => assert!(screen.contains("echo stranger")),
        other => panic!("{other:?}"),
    }
    within(driver.clear_draft()).await.unwrap();
    assert_eq!(within(session.status()).await.unwrap(), Status::Ready);
    let turn = within(driver.submit("echo mine")).await.unwrap();
    assert_eq!(within(turn.wait()).await.unwrap().text, "mine");
}

/// A paste regia recorded but never submitted, as a crash between the
/// paste and Enter would leave it.
#[tokio::test]
async fn an_unsubmitted_draft_is_recovered_for_the_same_prompt() {
    let Some(run) = Running::start().await else {
        return;
    };
    let session = run.shell("sh").await;
    let driver = within(session.drive()).await.unwrap();
    let pane = driver.pane();
    within(pane.set_option("@regia-draft-prompt", "echo recovered"))
        .await
        .unwrap();
    within(pane.set_option("@regia-draft", "echo old-draft"))
        .await
        .unwrap();
    within(pane.type_text("echo old-draft")).await.unwrap();
    within(async {
        while !matches!(session.status().await.unwrap(), Status::Drafting(_)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;

    assert!(matches!(
        refusal(within(driver.submit("echo other")).await),
        Refusal::DraftConflict { .. }
    ));
    let turn = within(driver.submit("echo recovered")).await.unwrap();
    assert_eq!(within(turn.wait()).await.unwrap().text, "recovered");
    assert_eq!(within(pane.option("@regia-draft")).await.unwrap(), None);
}

#[tokio::test]
async fn start_failures_are_typed() {
    let Some(run) = Running::start().await else {
        return;
    };
    let missing = Shell::new().program("/no/such/shell", Vec::new());
    let error = within(run.server.session("x", missing).start())
        .await
        .unwrap_err();
    assert!(matches!(error, SessionError::NotFound(_)), "{error:?}");

    let dies = Shell::new().program("/bin/sh", vec!["-c".into(), "echo boom; exit 4".into()]);
    match within(run.server.session("x", dies).start()).await {
        Err(SessionError::ExitedAtStartup { code, screen }) => {
            assert_eq!(code, Some(4));
            assert!(screen.contains("boom"), "{}", screen.text());
        }
        other => panic!("{other:?}"),
    }
    // The name is free again.
    let _session = run.shell("x").await;
    let error = within(run.server.session("x", Shell::new()).start())
        .await
        .unwrap_err();
    assert!(matches!(error, SessionError::NameTaken(_)), "{error:?}");
}

#[tokio::test]
async fn a_spawned_session_is_there_before_its_program_has_started() {
    let Some(run) = Running::start().await else {
        return;
    };
    // Draws nothing for a while, then a prompt. A shell that is not
    // interactive drops PS1, so the script passes it on.
    let slow = Shell::new().program(
        "/bin/sh",
        vec!["-c".into(), "sleep 1; PS1='regia$ ' exec /bin/sh".into()],
    );
    let session = within(run.server.session("slow", slow).cwd(run.dir.path()).spawn())
        .await
        .unwrap();
    assert_eq!(within(session.status()).await.unwrap(), Status::Starting);
    assert_eq!(within(session.started()).await.unwrap(), Status::Ready);
    // Once started, it answers at once.
    assert_eq!(within(session.started()).await.unwrap(), Status::Ready);

    // A program that exits before drawing stays, for its status to be read.
    let fails = Shell::new().program("/bin/sh", vec!["-c".into(), "exit 3".into()]);
    let session = within(
        run.server
            .session("fails", fails)
            .cwd(run.dir.path())
            .spawn(),
    )
    .await
    .unwrap();
    assert_eq!(
        within(session.started()).await.unwrap(),
        Status::Exited(Some(3))
    );
    assert_eq!(
        within(session.status()).await.unwrap(),
        Status::Exited(Some(3))
    );
    within(session.kill()).await.unwrap();
}

#[tokio::test]
async fn open_checks_the_agent_and_stop_ends_the_session() {
    let Some(run) = Running::start().await else {
        return;
    };
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    within(
        run.server
            .spawn(Spawn::new("plain", "/bin/cat").env("PATH", path)),
    )
    .await
    .unwrap();
    match within(Session::open(&run.server, "plain", Shell::new())).await {
        Err(SessionError::WrongAgent { expected, found }) => {
            assert_eq!(expected, "shell");
            assert_eq!(found, None);
        }
        other => panic!("{other:?}"),
    }

    let session = run.shell("sh").await;
    let reopened = within(Session::open(&run.server, "sh", Shell::new()))
        .await
        .unwrap();
    assert_eq!(reopened.cwd(), run.dir.path());
    let any = reopened.erase();
    assert_eq!(any.agent().name(), "shell");

    let stopped = within(session.stop()).await.unwrap();
    assert_eq!(stopped.exit, Some(0));
    assert!(matches!(
        within(session.status()).await,
        Err(SessionError::Pane(regia::PaneError::Gone))
    ));
}
