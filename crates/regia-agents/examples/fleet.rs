//! Starts Claude Code and Codex in one fleet, sends both the same prompt,
//! and prints each answer.
//!
//! ```text
//! cargo run -p regia-agents --example fleet -- [DIR] [PROMPT]
//! ```
//!
//! DIR is the working directory for both agents (default: the current
//! one), PROMPT what to ask (default: a one-line summary of DIR). The
//! agents run with read access. A trust dialog for DIR is answered yes.
//! The tmux server is private to this run and is shut down at the end.

use std::path::{Path, PathBuf};
use std::time::Duration;

use regia::agent::Status;
use regia::{AnySession, Fleet, Query, Server};
use regia_agents::screen::trust_choice;
use regia_agents::{Claude, Codex, registry};

type Error = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let dir = args
        .next()
        .map_or_else(std::env::current_dir, |d| Ok(PathBuf::from(d)))?;
    let prompt = args
        .next()
        .unwrap_or_else(|| "In one sentence, what is in this folder?".into());

    let state = tempfile::tempdir()?;
    let server = Server::builder("fleet-example")
        .socket(regia::transport::Socket::Path(state.path().join("tmux")))
        .state_dir(state.path().join("state"))
        .start()
        .await?;
    let fleet = Fleet::builder(server, registry()).build();
    let result = run(&fleet, &dir, &prompt).await;
    fleet.shutdown().await?;
    result
}

async fn run(fleet: &Fleet, dir: &Path, prompt: &str) -> Result<(), Error> {
    fleet
        .session("claude", Claude::new().effort("low"))
        .cwd(dir)
        .label("role", "answer")
        .start()
        .await?;
    fleet
        .session("codex", Codex::new().effort("low"))
        .cwd(dir)
        .label("role", "answer")
        .start()
        .await?;
    for session in fleet.select(&Query::all().label("role", "answer")).await? {
        ready(&session).await?;
        println!("{} is ready", session.name());
    }

    let batch = fleet
        .submit(&Query::all().label("role", "answer"), prompt)
        .await?;
    for (name, result) in batch.all().await {
        match result {
            Ok(outcome) => println!("\n{name} ({:.1?}):\n{}", outcome.took, outcome.text),
            Err(error) => println!("\n{name} failed: {error}"),
        }
    }
    Ok(())
}

/// Waits for the composer, trusting the folder if asked. Another dialog
/// stops the example: someone has to look at it.
async fn ready(session: &AnySession) -> Result<(), Error> {
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            match session.status().await? {
                Status::Ready => return Ok(()),
                Status::Dialog(dialog) => match trust_choice(&dialog) {
                    Some(trust) => session.drive().await?.answer(trust).await?,
                    None => {
                        return Err(format!(
                            "{} shows a {} dialog:\n{}",
                            session.name(),
                            dialog.kind,
                            dialog.text
                        )
                        .into());
                    }
                },
                Status::Exited(code) => {
                    return Err(format!("{} exited ({code:?})", session.name()).into());
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .map_err(|_| format!("{} was not ready in 90s", session.name()))?
}
