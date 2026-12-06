//! Turns detached, reattached and cancelled, against real tmux with the
//! Shell agent. A second `Session::open` stands in for another process:
//! it has its own turn source and none of the first handle's state.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use regia::agent::{End, Mark, Shell, Status};
use regia::server::{MIN_TMUX, tmux_version};
use regia::transport::Socket;
use regia::{Server, Session, SessionError, TurnRef};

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

/// A server in a temporary directory with one Shell session, killed on
/// drop.
struct Running {
    server: Server,
    session: Session<Shell>,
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
        let session = within(server.session("sh", Shell::new()).cwd(dir.path()).start())
            .await
            .unwrap();
        Some(Self {
            server,
            session,
            dir,
        })
    }

    async fn other(&self) -> Session<Shell> {
        within(Session::open(&self.server, "sh", Shell::new()))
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

#[tokio::test]
async fn a_detached_turn_is_picked_up_by_another_handle() {
    let Some(run) = Running::start().await else {
        return;
    };
    let turn = within(run.session.submit("sleep 1; echo late; (exit 5)"))
        .await
        .unwrap();
    let written = turn.detach().to_string();

    let other = run.other().await;
    let turn_ref: TurnRef = written.parse().unwrap();
    assert_eq!(
        within(other.last_turn()).await.unwrap(),
        Some(turn_ref.clone())
    );
    let turn = within(other.turn(&turn_ref)).await.unwrap();
    let outcome = within(turn.wait()).await.unwrap();
    assert_eq!(outcome.end, End::Ended);
    assert_eq!(outcome.text, "late");
    assert_eq!(outcome.code, Some(5));
}

#[tokio::test]
async fn a_finished_turn_is_read_back_from_the_scrollback() {
    let Some(run) = Running::start().await else {
        return;
    };
    let turn = within(run.session.submit("echo one; echo two"))
        .await
        .unwrap();
    within(turn.wait()).await.unwrap();
    let turn_ref = turn.detach();

    let other = run.other().await;
    let turn = within(other.current_turn()).await.unwrap().unwrap();
    assert_eq!(turn.turn_ref(), turn_ref);
    let outcome = within(turn.wait()).await.unwrap();
    assert_eq!(outcome.text, "one\ntwo");
    assert_eq!(outcome.code, Some(0));
}

#[tokio::test]
async fn cancel_stops_a_running_command() {
    let Some(run) = Running::start().await else {
        return;
    };
    let turn = within(run.session.submit("echo started; sleep 30"))
        .await
        .unwrap();
    let mut events = turn.events();
    within(async {
        use futures_util::StreamExt;
        while let Some(event) = events.next().await {
            if event == regia::agent::Event::Text("started".into()) {
                break;
            }
        }
    })
    .await;

    let outcome = match tokio::time::timeout(Duration::from_secs(5), turn.cancel()).await {
        Ok(result) => result.unwrap(),
        Err(_) => panic!(
            "cancel hung: status {:?}, screen {:?}",
            run.session.status().await,
            run.session.capture().await.map(|s| s.text())
        ),
    };
    assert!(
        outcome.end == End::Interrupted || outcome.code == Some(130),
        "{outcome:?}"
    );
    assert!(outcome.took < Duration::from_secs(20), "{outcome:?}");
    assert!(outcome.text.starts_with("started"), "{outcome:?}");
    assert!(turn.is_over());

    within(run.session.ready()).await.unwrap();
    let turn = within(run.session.submit("echo after")).await.unwrap();
    assert_eq!(within(turn.wait()).await.unwrap().text, "after");
}

#[tokio::test]
async fn cancel_from_another_handle_needs_the_lease() {
    let Some(run) = Running::start().await else {
        return;
    };
    let turn = within(run.session.submit("read x; echo never"))
        .await
        .unwrap();
    let other = run.other().await;
    let theirs = within(other.turn(&turn.turn_ref())).await.unwrap();

    let driver = within(run.session.drive()).await.unwrap();
    assert!(matches!(
        within(theirs.cancel()).await,
        Err(SessionError::Refused(regia::Refusal::Held(_)))
    ));
    drop(driver);

    within(theirs.cancel()).await.unwrap();
    // If the first handle's reader saw no end marker, its next submit
    // finds the shell ready and closes the stale turn as interrupted.
    within(run.session.ready()).await.unwrap();
    assert_eq!(within(run.session.status()).await.unwrap(), Status::Ready);
    let next = within(run.session.submit("echo next")).await.unwrap();
    assert_eq!(within(next.wait()).await.unwrap().text, "next");
    // Ctrl-C during the shell's own read drops the rest of the line, so
    // no done marker came and the submit above closed the turn.
    let old = turn.outcome().unwrap();
    assert_eq!(old.end, End::Interrupted, "{old:?}");
}

#[tokio::test]
async fn a_turn_of_another_session_is_refused() {
    let Some(run) = Running::start().await else {
        return;
    };
    let foreign = TurnRef::new("elsewhere", Mark::new("0123456789abcdef"));
    assert!(matches!(
        within(run.session.turn(&foreign)).await,
        Err(SessionError::OtherSession { .. })
    ));
}
