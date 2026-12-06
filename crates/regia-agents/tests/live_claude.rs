//! Claude Code itself, through regia. Runs only with `REGIA_LIVE=1`, an
//! installed `claude`, and tmux 3.7 or newer. Each run sends one short
//! prompt on the signed-in account.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use regia::agent::{Agent, End, Status};
use regia::server::{MIN_TMUX, tmux_version};
use regia::transport::Socket;
use regia::{Server, Session};
use regia_agents::Claude;
use regia_agents::screen::trust_choice;

fn live() -> bool {
    if std::env::var_os("REGIA_LIVE").is_none_or(|v| v != "1") {
        eprintln!("skipping live Claude Code test: set REGIA_LIVE=1");
        return false;
    }
    let version = Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let tmux = tmux_version(&version).is_some_and(|v| v >= MIN_TMUX);
    let claude = Command::new("claude").arg("--version").output().is_ok();
    if !(tmux && claude) {
        eprintln!("skipping live Claude Code test: need tmux 3.7+ and claude");
    }
    tmux && claude
}

async fn within<T>(secs: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(secs), future)
        .await
        .expect("timed out")
}

/// Waits until the composer is ready, answering a trust dialog for the
/// new working directory with its first choice.
async fn ready(session: &Session<Claude>) {
    within(90, async {
        loop {
            match session.status().await.unwrap() {
                Status::Ready => return,
                Status::Dialog(dialog) if dialog.kind == "trust" => {
                    let trust = trust_choice(&dialog).expect("a choice to trust the folder");
                    let driver = session.drive().await.unwrap();
                    driver.answer(trust).await.unwrap();
                }
                Status::Exited(code) => {
                    panic!("claude exited ({code:?}): {:?}", session.capture().await)
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_runs_is_read_back_and_the_session_stops() {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    eprintln!("live test directory: {}", dir.path().display());
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let server = Server::builder("live")
        .socket(Socket::Path(dir.path().join("tmux")))
        .state_dir(dir.path().join("state"))
        .default_size(120, 40)
        .start()
        .await
        .unwrap();

    let session = within(
        90,
        server.session("claude", Claude::new()).cwd(&work).start(),
    )
    .await
    .unwrap();
    let id = session
        .session_id()
        .expect("a session id before the first turn");
    ready(&session).await;
    // Claude Code writes the record of its process a moment after it
    // draws its composer.
    let holder = within(15, async {
        loop {
            if let Ok(Some(holder)) = Claude::new().in_use(&id) {
                return holder;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    assert!(
        matches!(holder, regia::agent::Holder::Process { .. }),
        "the running TUI holds its session: {holder:?}"
    );

    let turn = within(60, session.submit("Reply with only the word ok."))
        .await
        .unwrap();
    let outcome = within(180, turn.wait()).await.unwrap();
    eprintln!("outcome: {outcome:?}");
    assert_eq!(outcome.end, End::Ended, "{outcome:?}");
    assert!(outcome.text.to_lowercase().contains("ok"), "{outcome:?}");
    assert_eq!(outcome.session_id.as_deref(), Some(id.as_str()));

    // Another handle reads the finished turn back from the transcript.
    let other = within(30, Session::open(&server, "claude", Claude::new()))
        .await
        .unwrap();
    assert_eq!(other.session_id().as_deref(), Some(id.as_str()));
    let turn_ref = within(30, other.last_turn()).await.unwrap().unwrap();
    let again = within(30, other.turn(&turn_ref)).await.unwrap();
    assert_eq!(within(60, again.wait()).await.unwrap().text, outcome.text);

    let stopped = within(30, session.stop()).await.unwrap();
    assert_eq!(stopped.exit, Some(0), "{stopped:?}");
    assert_eq!(stopped.session_id.as_deref(), Some(id.as_str()));
    within(30, server.kill()).await.unwrap();
}
