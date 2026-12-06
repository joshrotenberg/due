//! The session tools against real tmux, with the Shell agent, called
//! through an in-process MCP client.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use regia::server::{MIN_TMUX, tmux_version};
use regia::transport::Socket;
use regia::{Fleet, Server, Shell};
use regia_mcp::{Plugins, Tools};
use serde_json::{Value, json};
use tower_mcp::TestClient;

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

    fn fleet(&self, plugins: &Plugins) -> Fleet {
        Fleet::builder(self.server.clone(), plugins.registry()).build()
    }

    /// A client of a server with these plugins.
    async fn client(&self, plugins: Plugins) -> TestClient {
        self.client_of(Tools::new(self.fleet(&plugins), plugins))
            .await
    }

    async fn client_of(&self, tools: Tools) -> TestClient {
        let mut client = TestClient::from_router(tools.router());
        client.initialize().await;
        client
    }

    /// The directory sessions start in, as tmux reports it.
    fn cwd(&self) -> String {
        self.dir.path().to_str().unwrap().to_owned()
    }

    fn start_shell(&self, name: &str) -> Value {
        json!({"name": name, "plugin": "shell", "cwd": self.cwd()})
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

fn shell() -> Plugins {
    Plugins::new().with(Shell::new())
}

/// A shell plugin that runs `script` instead of an interactive shell.
fn script(script: &str) -> Plugins {
    Plugins::new().with(Shell::new().program("/bin/sh", vec!["-c".into(), script.into()]))
}

async fn call(client: &mut TestClient, tool: &str, arguments: Value) -> Value {
    within(client.call_tool_json(tool, arguments)).await
}

/// The `error` object of a failed call.
async fn error(client: &mut TestClient, tool: &str, arguments: Value) -> Value {
    let result = within(client.call_tool_expect_error(tool, arguments)).await;
    let error = result["structuredContent"]["error"].clone();
    assert!(error["kind"].is_string(), "not a regia error: {result}");
    assert!(error["message"].is_string(), "no message: {result}");
    error
}

fn names(listing: &Value) -> Vec<&str> {
    listing["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["name"].as_str().unwrap())
        .collect()
}

/// Call `status` until the session's state is `state`.
async fn until_state(client: &mut TestClient, name: &str, state: &str) -> Value {
    within(async {
        loop {
            let status = client.call_tool_json("status", json!({"name": name})).await;
            if status["status"]["state"] == state {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
}

#[tokio::test]
async fn the_tools_are_listed_with_their_schemas() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = TestClient::from_router(Tools::new(run.fleet(&shell()), shell()).router());
    let hello = client.initialize().await;
    assert_eq!(hello["serverInfo"]["name"], "regia");
    assert!(
        hello["instructions"]
            .as_str()
            .unwrap()
            .contains("Start one with start")
    );

    let tools = client.list_tools().await;
    let mut listed: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        ["capture", "kill", "list", "start", "status", "stop"]
    );
    let tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
    for tool in &tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
        assert!(!tool["description"].as_str().unwrap().is_empty(), "{tool}");
    }
    let start = &tool("start")["inputSchema"];
    assert_eq!(start["required"], json!(["name", "plugin"]));
    for field in ["name", "plugin", "cwd", "labels", "resume", "timeout_ms"] {
        let described = &start["properties"][field]["description"];
        assert!(described.is_string(), "{field} has no description");
    }
    assert!(tool("list")["inputSchema"].get("required").is_none());
    for name in ["list", "status", "capture"] {
        assert_eq!(tool(name)["annotations"]["readOnlyHint"], true, "{name}");
    }
    for name in ["stop", "kill"] {
        assert_eq!(tool(name)["annotations"]["destructiveHint"], true, "{name}");
    }
}

#[tokio::test]
async fn a_prefix_names_every_tool_and_the_instructions() {
    let Some(run) = Running::start().await else {
        return;
    };
    let tools = Tools::new(run.fleet(&shell()), shell()).prefix("regia_");
    assert!(tools.instructions().contains("Start one with regia_start"));
    let built: Vec<_> = tools.build().into_iter().map(|tool| tool.name).collect();
    assert_eq!(
        built,
        [
            "regia_start",
            "regia_list",
            "regia_status",
            "regia_capture",
            "regia_stop",
            "regia_kill"
        ]
    );

    let mut client = run.client_of(tools).await;
    call(&mut client, "regia_start", run.start_shell("a")).await;
    let listing = call(&mut client, "regia_list", json!({})).await;
    assert_eq!(names(&listing), ["a"]);
}

#[tokio::test]
async fn a_session_is_started_listed_and_described() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    let started = call(
        &mut client,
        "start",
        json!({
            "name": "a",
            "plugin": "shell",
            "cwd": run.cwd(),
            "labels": {"role": "impl"},
        }),
    )
    .await;
    assert_eq!(started["name"], "a");
    assert_eq!(started["plugin"], "shell");
    assert_eq!(started["cwd"], run.cwd());
    assert_eq!(started["labels"], json!({"role": "impl"}));
    assert_eq!(started["alive"], true);
    assert_eq!(started["status"], json!({"state": "ready"}));
    let created = started["created"].as_str().unwrap();
    assert!(humantime_like(created), "{created}");
    assert!(started.get("unknown_plugin").is_none());
    assert!(started.get("session_id").is_none());

    call(
        &mut client,
        "start",
        json!({"name": "b", "plugin": "shell", "cwd": run.cwd(), "labels": {"role": "review"}}),
    )
    .await;

    // With no arguments at all, every session.
    let all = call(&mut client, "list", Value::Null).await;
    assert_eq!(names(&all), ["a", "b"]);
    assert_eq!(all["sessions"][0], started);
    let reviewers = call(&mut client, "list", json!({"labels": {"role": "review"}})).await;
    assert_eq!(names(&reviewers), ["b"]);
    let named = call(&mut client, "list", json!({"names": ["a", "nobody"]})).await;
    assert_eq!(names(&named), ["a"]);
    let shells = call(
        &mut client,
        "list",
        json!({"plugin": "shell", "ready": true}),
    )
    .await;
    assert_eq!(names(&shells), ["a", "b"]);
    let others = call(&mut client, "list", json!({"plugin": "claude"})).await;
    assert_eq!(names(&others), [] as [&str; 0]);

    let status = call(&mut client, "status", json!({"name": "a"})).await;
    assert_eq!(status["name"], "a");
    assert_eq!(status["status"], json!({"state": "ready"}));
    assert_eq!(status["keyboard"], json!({"person": false, "watchers": 0}));
    assert!(status.get("last_turn").is_none());
}

/// `2026-12-06T10:00:00Z`.
fn humantime_like(time: &str) -> bool {
    time.len() == 20 && time.ends_with('Z') && time.as_bytes()[10] == b'T'
}

#[tokio::test]
async fn status_follows_the_program_and_its_last_turn() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    call(&mut client, "start", run.start_shell("a")).await;

    // Another handle, as another process would have.
    let fleet = run.fleet(&shell());
    let session = within(fleet.get("a")).await.unwrap();
    let turn = within(session.submit("echo one")).await.unwrap();
    within(turn.wait()).await.unwrap();
    let status = until_state(&mut client, "a", "ready").await;
    assert_eq!(status["last_turn"], turn.turn_ref().to_string());

    within(session.submit("sleep 30")).await.unwrap();
    let busy = until_state(&mut client, "a", "busy").await;
    assert_eq!(busy["alive"], true);
    let ready = call(&mut client, "list", json!({"ready": true})).await;
    assert_eq!(names(&ready), [] as [&str; 0]);
    let alive = call(&mut client, "list", json!({"alive": true})).await;
    assert_eq!(alive["sessions"][0]["status"], json!({"state": "busy"}));
}

#[tokio::test]
async fn capture_returns_the_screen_and_its_scrollback() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    call(&mut client, "start", run.start_shell("a")).await;
    let fleet = run.fleet(&shell());
    let session = within(fleet.get("a")).await.unwrap();
    let turn = within(session.submit("seq 1 60")).await.unwrap();
    within(turn.wait()).await.unwrap();
    until_state(&mut client, "a", "ready").await;

    let screen = within(client.call_tool("capture", json!({"name": "a"}))).await;
    assert!(!screen.is_error);
    assert!(screen.structured_content.is_none());
    let text = screen.all_text();
    let lines: Vec<_> = text.lines().collect();
    assert!(lines.contains(&"60"), "{text}");
    assert!(!lines.contains(&"1"), "{text}");
    assert_eq!(lines.last().unwrap().trim_end(), "regia$", "{text}");

    let scrolled = within(client.call_tool("capture", json!({"name": "a", "history": 100}))).await;
    let text = scrolled.all_text();
    let lines: Vec<_> = text.lines().collect();
    for n in ["1", "30", "60"] {
        assert!(lines.contains(&n), "{text}");
    }

    let too_much = error(
        &mut client,
        "capture",
        json!({"name": "a", "history": 10_001}),
    )
    .await;
    assert_eq!(too_much["kind"], "invalid_input");
    let nobody = error(&mut client, "capture", json!({"name": "nobody"})).await;
    assert_eq!(nobody["kind"], "not_found");
    // The server's own tmux session is not a regia session.
    let listing = Command::new("tmux")
        .arg("-S")
        .arg(run.dir.path().join("tmux"))
        .args(["list-sessions", "-F", "#{session_name}"])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
    let own = listing.lines().find(|name| *name != "a").unwrap();
    let hidden = error(&mut client, "capture", json!({"name": own})).await;
    assert_eq!(hidden["kind"], "not_found");
}

#[tokio::test]
async fn stop_lets_the_program_exit_and_reports_its_status() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    call(&mut client, "start", run.start_shell("a")).await;
    let stopped = call(&mut client, "stop", json!({"name": "a"})).await;
    assert_eq!(stopped, json!({"name": "a", "exit": 0, "killed": false}));
    assert_eq!(
        names(&call(&mut client, "list", json!({})).await),
        [] as [&str; 0]
    );
    let gone = error(&mut client, "stop", json!({"name": "a"})).await;
    assert_eq!(
        gone,
        json!({"kind": "not_found", "message": "no session named \"a\""})
    );
    assert_eq!(
        error(&mut client, "status", json!({"name": "a"})).await["kind"],
        "not_found"
    );

    // The name is free again.
    call(&mut client, "start", run.start_shell("a")).await;
    let long = error(
        &mut client,
        "stop",
        json!({"name": "a", "timeout_ms": 600_001}),
    )
    .await;
    assert_eq!(long["kind"], "invalid_input");
}

#[tokio::test]
async fn stop_kills_a_program_that_does_not_exit_in_time() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    call(&mut client, "start", run.start_shell("a")).await;
    // The quit keys reach `cat`, which ends, but the shell behind it
    // then waits out the sleep.
    let fleet = run.fleet(&shell());
    let session = within(fleet.get("a")).await.unwrap();
    within(session.submit("trap '' HUP INT; cat; sleep 30"))
        .await
        .unwrap();
    until_state(&mut client, "a", "busy").await;

    let stopped = call(&mut client, "stop", json!({"name": "a", "timeout_ms": 500})).await;
    assert_eq!(stopped, json!({"name": "a", "killed": true}));
    assert_eq!(
        names(&call(&mut client, "list", json!({})).await),
        [] as [&str; 0]
    );
}

#[tokio::test]
async fn an_exited_program_is_listed_until_its_session_ends() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    call(&mut client, "start", run.start_shell("a")).await;
    let fleet = run.fleet(&shell());
    let session = within(fleet.get("a")).await.unwrap();
    within(session.submit("exit 3")).await.unwrap();

    let exited = until_state(&mut client, "a", "exited").await;
    assert_eq!(exited["alive"], false);
    assert_eq!(exited["status"], json!({"state": "exited", "exit": 3}));
    let all = call(&mut client, "list", json!({})).await;
    assert_eq!(
        all["sessions"][0]["status"],
        json!({"state": "exited", "exit": 3})
    );
    let alive = call(&mut client, "list", json!({"alive": true})).await;
    assert_eq!(names(&alive), [] as [&str; 0]);

    let stopped = call(&mut client, "stop", json!({"name": "a"})).await;
    assert_eq!(stopped, json!({"name": "a", "exit": 3, "killed": false}));
    assert_eq!(
        names(&call(&mut client, "list", json!({})).await),
        [] as [&str; 0]
    );
}

#[tokio::test]
async fn kill_ends_a_session_at_once() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    call(&mut client, "start", run.start_shell("a")).await;
    call(&mut client, "start", run.start_shell("b")).await;
    let killed = call(&mut client, "kill", json!({"name": "a"})).await;
    assert_eq!(killed, json!({"name": "a", "killed": true}));
    assert_eq!(names(&call(&mut client, "list", json!({})).await), ["b"]);
    let again = error(&mut client, "kill", json!({"name": "a"})).await;
    assert_eq!(again["kind"], "not_found");
}

#[tokio::test]
async fn a_session_of_an_unknown_plugin_is_listed_and_can_be_killed() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut owner = run.client(shell()).await;
    call(&mut owner, "start", run.start_shell("a")).await;

    // A server on the same tmux server, without the shell plugin.
    let mut stranger = run.client(Plugins::new()).await;
    let listing = call(&mut stranger, "list", json!({})).await;
    let session = &listing["sessions"][0];
    assert_eq!(session["name"], "a");
    assert_eq!(session["plugin"], "shell");
    assert_eq!(session["unknown_plugin"], true);
    assert_eq!(session["alive"], true);
    assert!(session.get("status").is_none() && session.get("error").is_none());
    let ready = call(&mut stranger, "list", json!({"ready": true})).await;
    assert_eq!(names(&ready), [] as [&str; 0]);

    let status = call(&mut stranger, "status", json!({"name": "a"})).await;
    assert_eq!(status["unknown_plugin"], true);
    assert!(status.get("keyboard").is_none());
    let screen = within(stranger.call_tool("capture", json!({"name": "a"}))).await;
    assert!(screen.all_text().contains("regia$"));

    let stop = error(&mut stranger, "stop", json!({"name": "a"})).await;
    assert_eq!(stop["kind"], "unknown_plugin");
    assert_eq!(stop["plugin"], "shell");
    let start = error(&mut stranger, "start", run.start_shell("b")).await;
    assert_eq!(start["kind"], "invalid_input");
    assert_eq!(
        start["message"],
        "no plugin named \"shell\"; this server has: "
    );

    let killed = call(&mut stranger, "kill", json!({"name": "a"})).await;
    assert_eq!(killed, json!({"name": "a", "killed": true}));
    assert_eq!(
        names(&call(&mut owner, "list", json!({})).await),
        [] as [&str; 0]
    );
}

#[tokio::test]
async fn start_refuses_arguments_it_cannot_use() {
    let Some(run) = Running::start().await else {
        return;
    };
    let mut client = run.client(shell()).await;
    let cases = [
        (
            json!({"name": "a", "plugin": "claude", "cwd": run.cwd()}),
            "no plugin named \"claude\"; this server has: shell",
        ),
        (
            json!({"name": "a", "plugin": "shell", "cwd": "relative/dir"}),
            "cwd must be an absolute path",
        ),
        (
            json!({"name": "a b", "plugin": "shell", "cwd": run.cwd()}),
            "\"a b\" is not a valid session name: use 1 to 64 letters, digits, '-' or '_'",
        ),
        (
            json!({"name": "a", "plugin": "shell", "timeout_ms": 600_001}),
            "timeout_ms must be at most 600000",
        ),
    ];
    for (arguments, message) in cases {
        let refused = error(&mut client, "start", arguments).await;
        assert_eq!(
            refused,
            json!({"kind": "invalid_input", "message": message})
        );
    }
    let missing = run.dir.path().join("nowhere");
    let refused = error(
        &mut client,
        "start",
        json!({"name": "a", "plugin": "shell", "cwd": missing}),
    )
    .await;
    assert_eq!(refused["kind"], "invalid_input");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .ends_with("is not a directory")
    );

    // Arguments of the wrong shape.
    for arguments in [
        json!({"plugin": "shell"}),
        json!({"name": "a", "plugin": "shell", "labels": ["x"]}),
        json!({"name": "a", "plugin": "shell", "dir": run.cwd()}),
        Value::Null,
    ] {
        let refused = error(&mut client, "start", arguments).await;
        assert_eq!(refused["kind"], "invalid_input", "{refused}");
    }
    assert_eq!(
        names(&call(&mut client, "list", json!({})).await),
        [] as [&str; 0]
    );

    // The shell plugin has no sessions to resume.
    let mut resume = run.start_shell("a");
    resume["resume"] = json!("abc");
    let unsupported = error(&mut client, "start", resume).await;
    assert_eq!(unsupported["kind"], "unsupported");

    call(&mut client, "start", run.start_shell("a")).await;
    let taken = error(&mut client, "start", run.start_shell("a")).await;
    assert_eq!(
        taken,
        json!({"kind": "name_taken", "message": "a session named \"a\" already exists"})
    );
}

#[tokio::test]
async fn start_reports_a_program_that_is_missing_or_exits() {
    let Some(run) = Running::start().await else {
        return;
    };
    let missing = Plugins::new().with(Shell::new().program("/nonexistent/regia-shell", Vec::new()));
    let mut client = run.client(missing).await;
    let not_found = error(&mut client, "start", run.start_shell("a")).await;
    assert_eq!(
        not_found,
        json!({
            "kind": "program_not_found",
            "message": "the program \"/nonexistent/regia-shell\" was not found",
        })
    );

    let mut client = run.client(script("echo no license; exit 3")).await;
    let exited = error(&mut client, "start", run.start_shell("a")).await;
    assert_eq!(exited["kind"], "exited_at_startup");
    assert_eq!(exited["exit"], 3);
    assert_eq!(exited["screen"], "no license");
    assert_eq!(
        names(&call(&mut client, "list", json!({})).await),
        [] as [&str; 0]
    );
}

#[tokio::test]
async fn a_start_that_runs_out_of_time_keeps_starting() {
    let Some(run) = Running::start().await else {
        return;
    };
    // Draws nothing for a while, then a prompt. A shell that is not
    // interactive drops PS1, so the script passes it on.
    let slow = script("sleep 2; PS1='regia$ ' exec /bin/sh");
    let mut client = run.client(slow).await;
    let mut arguments = run.start_shell("a");
    arguments["timeout_ms"] = json!(200);
    let timeout = error(&mut client, "start", arguments).await;
    assert_eq!(timeout["kind"], "timeout");
    assert_eq!(
        timeout["message"],
        "session \"a\" did not finish starting within 200 ms and is still starting"
    );

    let starting = call(&mut client, "status", json!({"name": "a"})).await;
    assert_eq!(starting["status"], json!({"state": "starting"}));
    let taken = error(&mut client, "start", run.start_shell("a")).await;
    assert_eq!(taken["kind"], "name_taken");
    until_state(&mut client, "a", "ready").await;

    // Without a wait the call only starts the program. One that never
    // draws is ended with kill.
    let mut client = run.client(script("sleep 30")).await;
    let mut arguments = run.start_shell("b");
    arguments["timeout_ms"] = json!(0);
    let timeout = error(&mut client, "start", arguments).await;
    assert_eq!(timeout["kind"], "timeout");
    let starting = call(&mut client, "status", json!({"name": "b"})).await;
    assert_eq!(starting["status"], json!({"state": "starting"}));
    call(&mut client, "kill", json!({"name": "b"})).await;
    assert_eq!(names(&call(&mut client, "list", json!({})).await), ["a"]);

    // One that exits after the wait ran out stays, as an exited session.
    let mut client = run.client(script("sleep 1; exit 3")).await;
    let mut arguments = run.start_shell("c");
    arguments["timeout_ms"] = json!(0);
    let timeout = error(&mut client, "start", arguments).await;
    assert_eq!(timeout["kind"], "timeout");
    let exited = until_state(&mut client, "c", "exited").await;
    assert_eq!(exited["status"], json!({"state": "exited", "exit": 3}));
}

#[tokio::test]
async fn start_keeps_to_the_fleets_session_limit() {
    let Some(run) = Running::start().await else {
        return;
    };
    let fleet = Fleet::builder(run.server.clone(), shell().registry())
        .max_sessions(1)
        .build();
    let mut client = run.client_of(Tools::new(fleet, shell())).await;
    call(&mut client, "start", run.start_shell("a")).await;
    let full = error(&mut client, "start", run.start_shell("b")).await;
    assert_eq!(full["kind"], "limit");
    assert_eq!(full["max"], 1);
    call(&mut client, "kill", json!({"name": "a"})).await;
    call(&mut client, "start", run.start_shell("b")).await;
}
