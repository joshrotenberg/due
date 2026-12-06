//! Codex itself, through regia. Runs only with `REGIA_LIVE=1`, an installed
//! `codex`, and tmux 3.7 or newer. Each run sends two short prompts on the
//! signed-in account.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use regia::agent::{End, Status};
use regia::server::{MIN_TMUX, tmux_version};
use regia::transport::Socket;
use regia::{Server, Session};
use regia_agents::Codex;

fn live() -> bool {
    if std::env::var_os("REGIA_LIVE").is_none_or(|v| v != "1") {
        eprintln!("skipping live Codex test: set REGIA_LIVE=1");
        return false;
    }
    let version = Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let tmux = tmux_version(&version).is_some_and(|v| v >= MIN_TMUX);
    let codex = Command::new("codex").arg("--version").output().is_ok();
    if !(tmux && codex) {
        eprintln!("skipping live Codex test: need tmux 3.7+ and codex");
    }
    tmux && codex
}

async fn within<T>(secs: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(secs), future)
        .await
        .expect("timed out")
}

/// Waits until the composer is ready, trusting the new working directory
/// if Codex asks.
async fn ready(session: &Session<Codex>) {
    within(90, async {
        loop {
            match session.status().await.unwrap() {
                Status::Ready => return,
                Status::Dialog(dialog) if dialog.kind == "trust" => {
                    let trust = dialog
                        .choices
                        .iter()
                        .find(|c| c.label.starts_with("Trust") || c.label.starts_with("Yes"))
                        .expect("a choice to trust the folder");
                    let driver = session.drive().await.unwrap();
                    driver.answer(trust).await.unwrap();
                }
                Status::Exited(code) => {
                    panic!("codex exited ({code:?}): {:?}", session.capture().await)
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turns_find_the_rollout_and_are_read_back() {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let server = Server::builder("live")
        .socket(Socket::Path(dir.path().join("tmux")))
        .state_dir(dir.path().join("state"))
        .default_size(120, 40)
        .start()
        .await
        .unwrap();

    let session = within(90, server.session("codex", Codex::new()).cwd(&work).start())
        .await
        .unwrap();
    assert_eq!(
        session.session_id(),
        None,
        "Codex picks its id at the first prompt"
    );
    ready(&session).await;

    // The first turn finds the new rollout by launch time, folder and prompt.
    let turn = within(60, session.submit("Reply with only the word one."))
        .await
        .unwrap();
    assert!(turn.mark().as_str().starts_with("new:"));
    let first = within(180, turn.wait()).await.unwrap();
    eprintln!("first: {first:?}");
    assert_eq!(first.end, End::Ended, "{first:?}");
    assert!(first.text.to_lowercase().contains("one"), "{first:?}");
    let id = session
        .session_id()
        .expect("the rollout's id after the first turn");
    assert_eq!(first.session_id.as_deref(), Some(id.as_str()));

    // Later turns start at an offset in the known rollout.
    within(60, session.ready()).await.unwrap();
    let turn = within(60, session.submit("Reply with only the word two."))
        .await
        .unwrap();
    assert!(
        turn.mark().as_str().parse::<u64>().is_ok(),
        "{:?}",
        turn.mark()
    );
    let second = within(180, turn.wait()).await.unwrap();
    eprintln!("second: {second:?}");
    assert!(second.text.to_lowercase().contains("two"), "{second:?}");
    assert!(!second.text.to_lowercase().contains("one"), "{second:?}");

    // Another handle knows the id and reads both turns back.
    let other = within(30, Session::open(&server, "codex", Codex::new()))
        .await
        .unwrap();
    assert_eq!(other.session_id().as_deref(), Some(id.as_str()));
    let last = within(30, other.last_turn()).await.unwrap().unwrap();
    let again = within(30, other.turn(&last)).await.unwrap();
    assert_eq!(within(60, again.wait()).await.unwrap().text, second.text);

    let stopped = within(30, session.stop()).await.unwrap();
    assert_eq!(stopped.exit, Some(0), "{stopped:?}");
    within(30, server.kill()).await.unwrap();
}
