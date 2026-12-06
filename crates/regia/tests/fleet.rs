//! Fleets against real tmux, with the Shell agent.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::process::Command;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use regia::agent::{End, Shell, Status};
use regia::fleet::{BatchError, FleetError};
use regia::server::{MIN_TMUX, tmux_version};
use regia::transport::Socket;
use regia::{Fleet, Query, Registry, Server, SessionError};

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
    tokio::time::timeout(Duration::from_secs(30), future)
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

    fn fleet(&self) -> regia::fleet::FleetBuilder {
        Fleet::builder(self.server.clone(), Registry::new().with(Shell::new()))
    }

    async fn shell(&self, fleet: &Fleet, name: &str, role: &str) {
        within(
            fleet
                .session(name, Shell::new())
                .cwd(self.dir.path())
                .label("role", role)
                .start(),
        )
        .await
        .unwrap();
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
async fn sessions_are_listed_selected_and_opened_by_name() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().build();
    run.shell(&fleet, "a", "impl").await;
    run.shell(&fleet, "b", "review").await;
    run.shell(&fleet, "c", "review").await;

    // Another handle, as another process would have.
    let other = run.fleet().build();
    let infos = within(other.list()).await.unwrap();
    let names: Vec<_> = infos.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["a", "b", "c"]);
    let a = &infos[0];
    assert_eq!(a.agent, "shell");
    assert!(a.known && a.alive);
    assert_eq!(a.cwd, run.dir.path());
    assert_eq!(
        a.labels,
        BTreeMap::from([("role".to_owned(), "impl".to_owned())])
    );

    let reviewers = within(other.select(&Query::all().label("role", "review")))
        .await
        .unwrap();
    let names: Vec<_> = reviewers.iter().map(|s| s.name().to_owned()).collect();
    assert_eq!(names, ["b", "c"]);
    let ready = within(other.select(&Query::all().ready())).await.unwrap();
    assert_eq!(ready.len(), 3);

    let b = within(other.get_as::<Shell>("b")).await.unwrap();
    assert_eq!(
        within(b.labels())
            .await
            .unwrap()
            .get("role")
            .map(String::as_str),
        Some("review")
    );
    assert!(matches!(
        within(other.get("missing")).await,
        Err(FleetError::NotFound(_))
    ));
    let statuses = within(other.status(&Query::all().name("a"))).await.unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(*statuses[0].1.as_ref().unwrap(), Status::Ready);
}

#[tokio::test]
async fn a_batch_reports_every_session() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().build();
    run.shell(&fleet, "a", "x").await;
    run.shell(&fleet, "b", "x").await;
    run.shell(&fleet, "busy", "x").await;
    let long = within(fleet.get("busy"))
        .await
        .unwrap()
        .submit("sleep 2")
        .await
        .unwrap();

    let batch = within(fleet.submit(&Query::all().label("role", "x"), "echo $((6*7))"))
        .await
        .unwrap();
    assert_eq!(batch.submitted().len(), 3);
    assert_eq!(batch.turns().count(), 2);
    let results = within(batch.all()).await;
    for (name, result) in &results {
        match name.as_str() {
            "busy" => assert!(
                matches!(
                    result,
                    Err(BatchError::Submit(SessionError::Refused(
                        regia::Refusal::NotReady(Status::Busy)
                    )))
                ),
                "{result:?}"
            ),
            _ => assert_eq!(result.as_ref().unwrap().text, "42"),
        }
    }
    within(long.wait()).await.unwrap();

    let batch = within(fleet.submit(&Query::all().names(["a", "b"]), "echo again"))
        .await
        .unwrap();
    let outcomes: Vec<_> = within(batch.outcomes().collect()).await;
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes
            .iter()
            .all(|(_, o)| o.as_ref().unwrap().text == "again")
    );
}

#[tokio::test]
async fn first_returns_the_fastest_and_cancels_the_rest() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().build();
    run.shell(&fleet, "fast", "race").await;
    run.shell(&fleet, "slow", "race").await;
    let fast = within(fleet.get("fast")).await.unwrap();
    within(fast.submit("sleep 0")).await.unwrap();
    within(fast.ready()).await.unwrap();

    // The same prompt; the shells decide how long it takes.
    let prompt = "if [ \"$(basename \"$PWD\")\" = fast ]; then echo won; else sleep 30; fi";
    std::fs::create_dir(run.dir.path().join("fast")).unwrap();
    std::fs::create_dir(run.dir.path().join("slow")).unwrap();
    for name in ["fast", "slow"] {
        let session = within(fleet.get(name)).await.unwrap();
        within(session.submit(&format!("cd {name}"))).await.unwrap();
        within(session.ready()).await.unwrap();
    }

    let batch = within(fleet.submit(&Query::all().label("role", "race"), prompt))
        .await
        .unwrap();
    let slow_turn = batch
        .turns()
        .find(|(name, _)| *name == "slow")
        .unwrap()
        .1
        .clone();
    let (name, outcome) = within(batch.first(true)).await.unwrap();
    assert_eq!(name, "fast");
    assert_eq!(outcome.text, "won");
    assert!(slow_turn.is_over());
    assert_ne!(slow_turn.outcome().unwrap().end, End::Lost);
}

#[tokio::test]
async fn max_sessions_is_checked_at_start() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().max_sessions(2).build();
    run.shell(&fleet, "a", "x").await;
    run.shell(&fleet, "b", "x").await;
    let error = within(fleet.session("c", Shell::new()).start())
        .await
        .unwrap_err();
    assert!(matches!(error, SessionError::Limit { max: 2 }), "{error:?}");

    // The limit counts sessions any process started.
    let other = run.fleet().max_sessions(2).build();
    let error = within(other.session("c", Shell::new()).start())
        .await
        .unwrap_err();
    assert!(matches!(error, SessionError::Limit { max: 2 }), "{error:?}");

    within(fleet.stop(&Query::all().name("a"))).await.unwrap();
    run.shell(&fleet, "c", "x").await;
}

#[tokio::test]
async fn max_active_turns_queues_submits() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().max_active_turns(1).build();
    run.shell(&fleet, "a", "x").await;
    run.shell(&fleet, "b", "x").await;

    let began = Instant::now();
    let batch = within(fleet.submit(&Query::all(), "sleep 1; echo done"))
        .await
        .unwrap();
    // The second submit waited for the first turn to end.
    assert!(
        began.elapsed() >= Duration::from_millis(900),
        "{:?}",
        began.elapsed()
    );
    let results = within(batch.all()).await;
    assert!(
        results
            .iter()
            .all(|(_, r)| r.as_ref().unwrap().text == "done")
    );
    assert!(
        began.elapsed() >= Duration::from_millis(1900),
        "{:?}",
        began.elapsed()
    );
}

#[tokio::test]
async fn unknown_agents_are_listed_but_not_opened() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().build();
    run.shell(&fleet, "a", "x").await;
    // This handle started it, so it can use it.
    assert!(within(fleet.get("a")).await.is_ok());

    let stranger = Fleet::builder(run.server.clone(), Registry::new()).build();
    let infos = within(stranger.list()).await.unwrap();
    assert_eq!(infos.len(), 1);
    assert!(!infos[0].known);
    assert!(matches!(
        within(stranger.get("a")).await,
        Err(FleetError::UnknownAgent { .. })
    ));
    assert!(
        within(stranger.select(&Query::all()))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn kill_ends_sessions_whatever_their_agent() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().build();
    run.shell(&fleet, "a", "impl").await;
    run.shell(&fleet, "b", "review").await;
    run.shell(&fleet, "c", "review").await;

    // A handle without the agent cannot open the sessions, but ends them.
    let stranger = Fleet::builder(run.server.clone(), Registry::new()).build();
    let killed = within(stranger.kill(&Query::all().label("role", "review")))
        .await
        .unwrap();
    assert_eq!(killed, ["b", "c"]);
    let again = within(stranger.kill(&Query::all().name("b")))
        .await
        .unwrap();
    assert!(again.is_empty());
    // Whether a session is ready is the agent's to say.
    let ready = within(stranger.kill(&Query::all().ready())).await.unwrap();
    assert!(ready.is_empty());
    let names: Vec<_> = within(fleet.list())
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["a"]);

    let ready = within(fleet.kill(&Query::all().ready())).await.unwrap();
    assert_eq!(ready, ["a"]);
    assert!(within(fleet.list()).await.unwrap().is_empty());
    assert!(matches!(
        within(fleet.get("a")).await,
        Err(FleetError::NotFound(_))
    ));
}

#[tokio::test]
async fn shutdown_stops_everything_and_the_server() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = run.fleet().build();
    run.shell(&fleet, "a", "x").await;
    run.shell(&fleet, "b", "x").await;
    let stopped = within(fleet.stop(&Query::all().name("a"))).await.unwrap();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].1.as_ref().unwrap().exit, Some(0));
    let names: Vec<_> = within(fleet.list())
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["b"]);

    within(fleet.shutdown()).await.unwrap();
    assert!(!run.dir.path().join("state").exists());
    assert!(within(fleet.list()).await.is_err());
}
