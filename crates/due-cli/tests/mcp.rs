#![cfg(all(unix, feature = "mcp-stdio"))]

#[path = "fixtures/assert_stopped.rs"]
mod cleanup;
use cleanup::{INTERRUPT_GRACE, assert_stopped};

#[path = "mcp/recall.rs"]
mod recall;
#[cfg(feature = "recall")]
#[path = "../../due-recall/tests/recall/common/mod.rs"]
mod recall_fixtures;

use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime},
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::{Instant, interval, sleep, timeout},
};

// Bounds each wait so a hung server fails the test instead of the job. It is
// only reached on failure: eight fake providers starting at once have taken
// longer than 15 seconds on a loaded CI runner.
const DEADLINE: Duration = Duration::from_secs(60);
const STOP_DEADLINE: Duration = Duration::from_secs(INTERRUPT_GRACE.as_secs() + 5);

fn due_binary() -> PathBuf {
    match env::var_os("DUE_MCP_TEST_BINARY") {
        Some(path) => fs::canonicalize(path).expect("resolve DUE_MCP_TEST_BINARY"),
        None => env!("CARGO_BIN_EXE_due").into(),
    }
}

fn due_command(root: &Path) -> Command {
    let mut command = Command::new(due_binary());
    command
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("TMPDIR", root);
    session_roots(&mut command, root);
    command
}

struct Peer {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl Peer {
    fn start(root: &Path, catalog: Option<&Path>) -> Self {
        Self::start_with(root, catalog, |_| {})
    }

    fn start_with(
        root: &Path,
        catalog: Option<&Path>,
        configure: impl FnOnce(&mut Command),
    ) -> Self {
        Self::start_binary(due_binary(), root, catalog, configure)
    }

    fn start_binary(
        binary: PathBuf,
        root: &Path,
        catalog: Option<&Path>,
        configure: impl FnOnce(&mut Command),
    ) -> Self {
        let cwd = root.join("worker-cwd");
        fs::create_dir(&cwd).unwrap();
        let mut command = Command::new(binary);
        command
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", root);
        session_roots(&mut command, root);
        command
            .env_remove("DUE_WORKER_DEPTH")
            .env_remove("DUE_MAX_WORKER_DEPTH")
            .args(["mcp", "--cwd"])
            .arg(&cwd)
            .current_dir(root)
            .env("DUE_MCP_CLAUDE_BINARY", fake_provider(&root.join("claude")))
            .env("DUE_MCP_CODEX_BINARY", fake_provider(&root.join("codex")))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        if let Some(path) = catalog {
            command.arg("--profiles").arg(path);
        }
        configure(&mut command);
        command.env(
            "DUE_TEST_MANAGED_SETTINGS",
            root.join("managed-settings.json"),
        );
        let mut child = command.spawn().unwrap();
        Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            next_id: 1,
        }
    }

    async fn initialize(&mut self) -> Value {
        let initialized = self.initialize_as("2025-11-25").await;
        assert_eq!(initialized["protocolVersion"], "2025-11-25");
        initialized
    }

    async fn initialize_as(&mut self, version: &str) -> Value {
        let initialized = self
            .call(
                "initialize",
                json!({
                    "protocolVersion":version,"capabilities":{},
                    "clientInfo":{"name":"due-mcp-test","version":"0.1"}
                }),
            )
            .await;
        assert_eq!(initialized["serverInfo"]["name"], "due-mcp");
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        initialized
    }

    async fn cancel(&mut self, request: u64) {
        self.send(
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":request}}),
        )
        .await;
    }

    async fn send(&mut self, message: Value) {
        timeout(
            DEADLINE,
            self.input.write_all(format!("{message}\n").as_bytes()),
        )
        .await
        .expect("writing MCP request timed out")
        .unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await;
        id
    }

    async fn receive(&mut self) -> Value {
        let line = timeout(DEADLINE, self.output.next_line())
            .await
            .expect("reading MCP response timed out")
            .unwrap()
            .expect("unexpected MCP EOF");
        serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("invalid MCP frame: {error}: {line}"))
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let response = self.receive().await;
        assert_eq!(response["id"], id, "{response}");
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    async fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let result = self
            .call("tools/call", json!({"name":name,"arguments":arguments}))
            .await;
        assert_ne!(result["isError"], true, "{result}");
        let value = result["structuredContent"].clone();
        assert!(value.is_object(), "{result}");
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(value, text);
        value
    }

    async fn awaiting_input(&mut self, run: &Value) -> Value {
        timeout(DEADLINE, async {
            loop {
                let snapshot = self.tool("inspect", json!({"run":run})).await;
                assert_ne!(snapshot["state"], "finished", "{snapshot}");
                if snapshot["state"] == "awaiting_input" {
                    return snapshot;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("provider did not request approval")
    }

    async fn read_all(&mut self, session: &Value, after: &mut u64) -> Vec<Value> {
        let mut items = Vec::new();
        loop {
            let page = self
                .tool(
                    "read_items",
                    json!({"session":session,"after":after,"limit":2}),
                )
                .await;
            let page_items = page["items"].as_array().unwrap();
            assert!(page_items.len() <= 2);
            for item in page_items {
                assert_eq!(item["session"], *session);
                *after += 1;
                assert_eq!(item["cursor"], *after);
                items.push(item.clone());
            }
            assert_eq!(page["cursor"], *after);
            if page["cursor"] == page["latest_cursor"] {
                assert_eq!(page["closed"], false);
                return items;
            }
            assert!(!page_items.is_empty(), "{page}");
        }
    }
}

const RESIDENT_TOOLS: [&str; 9] = [
    "follow_up",
    "inspect",
    "interrupt",
    "read_items",
    "release_run",
    "release_session",
    "respond",
    "spawn",
    "wait",
];

#[cfg(feature = "recall")]
const RECALL_TOOLS: &[&str] = &[
    "recall_find",
    "recall_index",
    "recall_search",
    "recall_sessions",
];
#[cfg(not(feature = "recall"))]
const RECALL_TOOLS: &[&str] = &[];

fn tool_names(listed: &Value) -> Vec<&str> {
    let mut names: Vec<_> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    names
}

fn fake_provider(directory: &Path) -> std::path::PathBuf {
    fs::create_dir(directory).unwrap();
    fs::write(
        directory.join("native"),
        include_bytes!("../../due-core/tests/fixtures/session-agent.sh"),
    )
    .unwrap();
    let executable = directory.join("provider");
    fs::write(
        &executable,
        r#"#!/bin/sh
export DUE_SESSION_FIXTURE_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)"
if [ -f "$DUE_SESSION_FIXTURE_DIR/capture-names" ]; then
    printf '%s' "$DUE_WORKER_DEPTH" > "$DUE_SESSION_FIXTURE_DIR/depth"
    /bin/bash -c 'compgen -e' > "$DUE_SESSION_FIXTURE_DIR/variable-names"
fi
exec /bin/bash "$DUE_SESSION_FIXTURE_DIR/native" "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    executable
}

fn oneshot_peer(root: &Path, provider: &str, mode: &str) -> Peer {
    oneshot_peer_with(root, provider, mode, |_| {})
}

fn set_interrupt_grace(command: &mut Command) {
    command.env(
        "DUE_TEST_STOP_GRACE_MS",
        INTERRUPT_GRACE.as_millis().to_string(),
    );
}

fn interruptible_peer(root: &Path) -> Peer {
    oneshot_peer_with(root, "codex", "interruptible", set_interrupt_grace)
}

fn oneshot_peer_with(
    root: &Path,
    provider: &str,
    mode: &str,
    configure: impl FnOnce(&mut Command),
) -> Peer {
    let fixture = root.join("oneshot");
    fs::create_dir(&fixture).unwrap();
    fs::write(
        fixture.join("native"),
        include_bytes!("fixtures/fake-agent.sh"),
    )
    .unwrap();
    let executable = fixture.join("provider");
    fs::write(
        &executable,
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = --version ]; then exec /bin/sh "$DUE_MCP_FIXTURE_DIR/native" "$@"; fi
export DUE_TEST_DIR="$(/usr/bin/mktemp -d "$DUE_MCP_FIXTURE_DIR/run.XXXXXX")"
if [ -f "$DUE_MCP_FIXTURE_DIR/finish" ]; then export DUE_TEST_MODE=success; fi
exec /bin/sh "$DUE_MCP_FIXTURE_DIR/native" "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let binary = if provider == "claude" {
        env!("CARGO_BIN_EXE_due").into()
    } else {
        due_binary()
    };
    Peer::start_binary(binary, root, None, |command| {
        command
            .env(
                format!("DUE_MCP_{}_BINARY", provider.to_uppercase()),
                executable,
            )
            .env("DUE_MCP_FIXTURE_DIR", fixture)
            .env("DUE_TEST_PROVIDER", provider)
            .env("DUE_TEST_MODE", mode);
        configure(command);
    })
}

fn fixture_runs(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(root.join("oneshot"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("run."))
        .map(|entry| entry.path())
        .collect()
}

async fn started_runs(root: &Path, n: usize) -> Vec<PathBuf> {
    timeout(DEADLINE, async {
        loop {
            let runs: Vec<_> = fixture_runs(root)
                .into_iter()
                .filter(|run| run.join("pids").is_file())
                .collect();
            if runs.len() == n {
                return runs;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("provider did not start")
}

#[tokio::test]
async fn stdio_negotiates_only_the_original_protocol_versions() {
    for (requested, expected) in [
        ("2025-03-26", "2025-03-26"),
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2026-07-28", "2025-11-25"),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(workspace.path(), None);
        let initialized = peer.initialize_as(requested).await;
        assert_eq!(initialized["protocolVersion"], expected);
        if requested != expected {
            let request = peer
                .request(
                    "ping",
                    json!({"_meta":{
                        "io.modelcontextprotocol/protocolVersion":requested,
                        "io.modelcontextprotocol/clientCapabilities":{}
                    }}),
                )
                .await;
            let response = peer.receive().await;
            assert_eq!(response["id"], request, "{response}");
            assert_eq!(response["error"]["code"], -32022, "{response}");
        }
    }
}

#[tokio::test]
async fn skill_manifests_and_resources_match_the_cli() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    let initialized = peer.initialize().await;
    assert!(
        initialized["capabilities"]["extensions"]["io.modelcontextprotocol/skills"].is_object()
    );
    let catalog = due_command(workspace.path())
        .args(["skills", "list", "--all", "--output", "json"])
        .output()
        .await
        .unwrap();
    assert!(catalog.status.success());
    let catalog: Value = serde_json::from_slice(&catalog.stdout).unwrap();
    let mut expected: std::collections::BTreeMap<_, _> = catalog["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (format!("skill://due/{}", f["path"].as_str().unwrap()), f))
        .collect();
    let listed = peer.call("skills/list", json!({})).await;
    for skill in listed["skills"].as_array().unwrap() {
        let entry = expected[skill["uri"].as_str().unwrap()];
        assert_eq!(skill["frontmatter"]["name"], entry["name"]);
        assert_eq!(skill["frontmatter"]["description"], entry["description"]);
        assert_eq!(skill["frontmatter"]["metadata"]["kind"], entry["kind"]);
        for file in skill["resources"].as_array().unwrap() {
            let uri = file["uri"].as_str().unwrap();
            let path = expected.remove(uri).unwrap()["path"].as_str().unwrap();
            let shown = due_command(workspace.path())
                .args(["skills", "show", path])
                .output()
                .await
                .unwrap();
            assert!(shown.status.success(), "{path}");
            let read = peer.call("resources/read", json!({"uri": uri})).await;
            let content = &read["contents"][0];
            assert_eq!(content["uri"], uri);
            assert_eq!(
                content["text"].as_str().unwrap().as_bytes(),
                shown.stdout,
                "{uri}"
            );
            assert_eq!(file["size"], shown.stdout.len());
            assert_eq!(
                file["digest"],
                tower_mcp::skills::sha256_digest(&shown.stdout)
            );
        }
    }
    assert!(
        expected.is_empty(),
        "missing resources: {:?}",
        expected.keys()
    );
}

#[tokio::test]
async fn new_tools_advertise_their_input_schemas() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let listed = peer.call("tools/list", json!({})).await;
    for (name, mut properties, required) in [
        (
            "run",
            vec![
                "provider",
                "prompt",
                "access",
                "model",
                "effort",
                "cwd",
                "timeout_ms",
                "resume",
            ],
            vec!["provider", "prompt"],
        ),
        (
            "session_list",
            vec![
                "n",
                "hours",
                "here",
                "all",
                "state",
                "exclude",
                "files",
                "prompt_chars",
            ],
            vec![],
        ),
        ("session_show", vec!["id"], vec!["id"]),
        (
            "session_last",
            vec!["id", "n", "turn", "steps", "chars", "types", "no_harness"],
            vec!["id"],
        ),
        ("session_wait", vec!["id", "timeout_ms"], vec!["id"]),
    ] {
        let tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap();
        let schema = &tool["inputSchema"];
        let mut keys: Vec<_> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        properties.sort_unstable();
        assert_eq!(keys, properties, "{name}");
        assert_eq!(schema["additionalProperties"], false, "{name}");
        if required.is_empty() {
            assert!(schema.get("required").is_none(), "{schema}");
        } else {
            assert_eq!(schema["required"], json!(required));
        }
        if name == "session_list" {
            let description = tool["description"].as_str().unwrap();
            let states = due_session::State::ALL
                .map(due_session::State::name)
                .join(" ");
            for (field, values) in [
                ("state", states.as_str()),
                ("turn", "open closed null"),
                ("holder", "null"),
                (
                    "holder.kind",
                    "pilot tui desktop headless server ? <entrypoint>",
                ),
                (
                    "refusal",
                    "turn-open not-at-prompt taken exited open-elsewhere null",
                ),
            ] {
                for value in values.split_whitespace() {
                    assert!(
                        description.lines().any(|line| {
                            let mut words = line.split_whitespace();
                            words.next() == Some(field)
                                && words.next() == Some(value)
                                && words.next().is_some()
                        }),
                        "missing definition for {field} {value}"
                    );
                }
            }
        }
        if name == "run" {
            assert_eq!(tool["execution"]["taskSupport"], "optional");
            assert_eq!(
                schema["properties"]["provider"]["enum"],
                json!(["claude", "codex"])
            );
            assert_eq!(
                schema["properties"]["effort"]["enum"],
                json!(["low", "medium", "high"])
            );
            assert_eq!(schema["properties"]["access"]["default"], "read");
            assert_eq!(
                schema["$defs"]["AccessMode"]["enum"],
                json!(["read", "edit", "inherit"])
            );
        } else {
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
        }
    }
}

#[tokio::test]
async fn resident_workers_inherit_only_non_marker_variables() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = Peer::start_with(root, None, |command| {
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("DUE_MCP_CLAUDE_BINARY", root.join("claude/provider"))
            .env("DUE_MCP_CODEX_BINARY", root.join("codex/provider"))
            .env("DUE_WORKER_DEPTH", "2")
            .env("DUE_MAX_WORKER_DEPTH", "3")
            .env("RAW_SETTING", OsStr::from_bytes(b"\xff"))
            .env("CLAUDE_CODE_CUSTOM_BRIDGE_URL", "fixture-marker")
            .env("CLAUDE_CODE_TERMINAL_MCP_TOOLS", "fixture-switch")
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .env("CODEX_THREAD_ID", "fixture-marker")
            .env("CUSTOM_TOKEN", "fixture-token")
            .env("TMUX_PANE", "fixture-pane");
    });
    peer.initialize().await;
    for provider in ["claude", "codex"] {
        fs::write(root.join(provider).join("capture-names"), []).unwrap();
        let started = peer
            .tool(
                "spawn",
                json!({"provider":provider,"prompt":"first","access":"inherit"}),
            )
            .await;
        let done = peer
            .tool("wait", json!({"runs":[started["run"]],"timeout_ms":10000}))
            .await;
        assert_eq!(done["runs"][0]["result"]["text"], "turn 1", "{done}");
        assert_eq!(
            fs::read_to_string(root.join(provider).join("depth")).unwrap(),
            "3"
        );
        let names = fs::read_to_string(root.join(provider).join("variable-names")).unwrap();
        for absent in [
            "CLAUDE_CODE_CUSTOM_BRIDGE_URL",
            "CODEX_THREAD_ID",
            "CLAUDE_CODE_TERMINAL_MCP_TOOLS",
        ] {
            assert!(!names.lines().any(|name| name == absent));
        }
        for kept in [
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CUSTOM_TOKEN",
            "TMUX_PANE",
            "RAW_SETTING",
        ] {
            assert!(names.lines().any(|name| name == kept));
        }
        peer.tool("release_session", json!({"session":started["session"]}))
            .await;
    }
}

#[tokio::test]
async fn worker_depth_refuses_run_and_spawn_before_launch() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let fixture = root.join("refusal-fixture");
    let binary = fake_provider(&fixture);
    let mut peer = Peer::start_with(root, None, |command| {
        command
            .env_clear()
            .env("HOME", root)
            .env("PATH", "/usr/bin:/bin")
            .env("DUE_MCP_CODEX_BINARY", binary)
            .env("DUE_WORKER_DEPTH", "3")
            .env("DUE_MAX_WORKER_DEPTH", "3");
    });
    peer.initialize().await;
    for name in ["run", "spawn"] {
        let response = peer
            .call(
                "tools/call",
                json!({
                    "name":name, "arguments":{"provider":"codex","prompt":"start"}
                }),
            )
            .await;
        assert_eq!(response["isError"], true);
        let error = &response["structuredContent"]["error"];
        assert_eq!(error["kind"], "worker_depth_limit");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("DUE_WORKER_DEPTH=3"));
        assert!(message.contains("DUE_MAX_WORKER_DEPTH=3"));
        assert!(!fixture.join("argv").exists());
    }
}

#[tokio::test]
async fn run_reports_removed_names_for_read_and_inherit_access() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let binary = root.join("fixture-provider");
    fs::write(&binary, include_bytes!("fixtures/fake-agent.sh")).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    let mut peer = Peer::start_binary(env!("CARGO_BIN_EXE_due").into(), root, None, |command| {
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", root)
            .env("HOME", root)
            .env("CODEX_SESSION_ID", "fixture-session")
            .env("DUE_MCP_CLAUDE_BINARY", &binary)
            .env("DUE_TEST_DIR", root)
            .env("DUE_TEST_PROVIDER", "claude")
            .env("DUE_TEST_MODE", "capture_environment")
            .env(
                "DATABASE_URL",
                "postgresql://test:fixture-password@db.invalid",
            )
            .env("AWS_BEARER_TOKEN_BEDROCK", "fixture-cloud-token")
            .env("CLAUDE_CODE_USE_BEDROCK", "1")
            .env("MAX_THINKING_TOKENS", "1024");
    });
    peer.initialize().await;
    let response = peer.call("tools/call", json!({
        "name":"run", "arguments":{"provider":"claude","prompt":"Do one turn.","access":"read"}
    })).await;
    assert_ne!(response["isError"], true, "{response}");
    let result = &response["structuredContent"];
    assert_eq!(result["status"], "succeeded");
    assert_eq!(
        result["env"]["removed"],
        json!([
            "AWS_BEARER_TOKEN_BEDROCK",
            "CODEX_SESSION_ID",
            "DATABASE_URL"
        ])
    );
    assert_eq!(
        result["env"]["cloud_auth"],
        json!([{"switch":"CLAUDE_CODE_USE_BEDROCK","pass":["AWS_BEARER_TOKEN_BEDROCK"]}])
    );
    let names = fs::read_to_string(root.join("variable-names")).unwrap();
    assert!(names.lines().any(|name| name == "MAX_THINKING_TOKENS"));
    for absent in [
        "DATABASE_URL",
        "AWS_BEARER_TOKEN_BEDROCK",
        "CODEX_SESSION_ID",
    ] {
        assert!(!names.lines().any(|name| name == absent));
    }
    for value in ["fixture-password", "fixture-cloud-token"] {
        assert!(!response.to_string().contains(value));
    }

    let response = peer.call("tools/call", json!({
        "name":"run", "arguments":{"provider":"claude","prompt":"Do one turn.","access":"inherit"}
    })).await;
    let result = &response["structuredContent"];
    assert_eq!(result["status"], "succeeded");
    assert_eq!(
        result["env"],
        json!({"set":{"DUE_WORKER_DEPTH":"1"}, "removed":["CODEX_SESSION_ID"]})
    );
    assert_eq!(result["access"], "inherit");
    let names = fs::read_to_string(root.join("variable-names")).unwrap();
    assert!(!names.lines().any(|name| name == "CODEX_SESSION_ID"));
    for kept in ["DATABASE_URL", "AWS_BEARER_TOKEN_BEDROCK"] {
        assert!(names.lines().any(|name| name == kept));
    }
}

#[tokio::test]
async fn run_returns_the_answer_and_applies_the_requested_access_and_cwd() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = oneshot_peer(root, "codex", "success");
    peer.initialize().await;
    let cwd = root.join("worker-cwd").canonicalize().unwrap();
    let relative = cwd.join("relative");
    let absolute = cwd.join("absolute");
    fs::create_dir(&relative).unwrap();
    fs::create_dir(&absolute).unwrap();
    let absolute = absolute.canonicalize().unwrap();

    let mut seen = Vec::new();
    for (options, expected_cwd, policy, timeout_ms) in [
        (
            json!({}),
            cwd.as_path(),
            Some(r#"sandbox_mode="read-only""#),
            1_800_000,
        ),
        (
            json!({"access":"edit","cwd":"relative","timeout_ms":14_400_001}),
            relative.as_path(),
            Some(r#"sandbox_mode="workspace-write""#),
            14_400_000,
        ),
        (
            json!({"access":"inherit","cwd":absolute,"timeout_ms":1_200_000}),
            absolute.as_path(),
            None,
            1_200_000,
        ),
    ] {
        let mut args = json!({"provider":"codex","prompt":"Do one turn."});
        args.as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let response = peer
            .call("tools/call", json!({"name":"run","arguments":args}))
            .await;
        assert_ne!(response["isError"], true, "{response}");
        assert_eq!(
            response["content"],
            json!([{"type":"text","text":"FINAL ANSWER"}])
        );
        let result = &response["structuredContent"];
        assert_eq!(result["status"], "succeeded");
        assert_eq!(result["timeout_ms"], timeout_ms);
        assert_eq!(result["provider"], "codex");
        assert_eq!(result["text"], "FINAL ANSWER");
        assert_eq!(
            result.get("timeout_clamped"),
            (timeout_ms == 14_400_000).then_some(&Value::Bool(true))
        );
        assert_eq!(result["session_id"], "codex-test-thread");
        assert_eq!(result["usage"]["input_tokens"], 120);
        assert_eq!(result["error"], Value::Null);
        assert!(result["schema_version"].is_number());
        assert!(result["duration_ms"].is_number());

        let invocation = fixture_runs(root)
            .into_iter()
            .find(|run| !seen.contains(run))
            .unwrap();
        assert_eq!(
            fs::read_to_string(invocation.join("cwd")).unwrap().trim(),
            expected_cwd.to_str().unwrap()
        );
        assert_eq!(
            fs::read_to_string(invocation.join("stdin")).unwrap(),
            "Do one turn."
        );
        let argv = fs::read_to_string(invocation.join("argv")).unwrap();
        let argv: Vec<_> = argv.split_terminator('\0').collect();
        if let Some(policy) = policy {
            assert!(
                argv.windows(2).any(|args| args == ["-c", policy]),
                "{argv:?}"
            );
            assert!(argv.contains(&r#"approval_policy="never""#), "{argv:?}");
            assert!(argv.contains(&"--ignore-user-config"), "{argv:?}");
        } else {
            for flag in [
                "-c",
                "--disable",
                "--ignore-user-config",
                "--ignore-rules",
                "--skip-git-repo-check",
            ] {
                assert!(!argv.contains(&flag), "{argv:?}");
            }
        }
        seen.push(invocation);
    }

    let outside = cwd.with_file_name("worker-cwd-sibling");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, cwd.join("symlink-outside")).unwrap();
    for path in [
        "..",
        outside.to_str().unwrap(),
        "symlink-outside",
        "missing",
    ] {
        let invalid = peer
            .call(
                "tools/call",
                json!({
                    "name":"run",
                    "arguments":{"provider":"codex","prompt":"Do one turn.","access":"edit","cwd":path}
                }),
            )
            .await;
        assert_eq!(invalid["isError"], true, "{invalid}");
        let error = &invalid["structuredContent"]["error"];
        assert_eq!(error["kind"], "invalid_input", "{path}");
        assert!(
            invalid["structuredContent"].get("status").is_none(),
            "{invalid}"
        );
        assert!(
            !error["message"].as_str().unwrap().contains("--cwd"),
            "{error}"
        );
    }
    assert_eq!(fixture_runs(root).len(), seen.len());
}

#[tokio::test]
async fn worker_tools_refuse_only_resolved_host_plugin_caches() {
    let workspace = tempfile::tempdir().unwrap();
    let home = workspace.path();
    const CLAUDE: (&str, &str) = ("CLAUDE_CONFIG_DIR", "custom-claude");
    const CODEX: (&str, &str) = ("CODEX_HOME", "custom-codex");
    for (i, (parent, overrides, blocked)) in [
        (".claude/plugins/cache", &[][..], true),
        (".codex/plugins/cache", &[], true),
        (".claude/plugins/cache", &[CLAUDE, CODEX], true),
        (".codex/plugins/cache", &[CLAUDE, CODEX], true),
        ("custom-claude/plugins/cache", &[CLAUDE], true),
        ("custom-codex/plugins/cache", &[CODEX], true),
        ("custom-claude/plugins/cache", &[CODEX], false),
        ("custom-codex/plugins/cache", &[CLAUDE], false),
        ("custom-codex/plugins/cache-backup", &[CODEX], false),
        ("project/plugins/cache", &[CLAUDE, CODEX], false),
    ]
    .into_iter()
    .enumerate()
    {
        let install = home.join(parent).join(format!("plugin/version-{i}"));
        fs::create_dir_all(&install).unwrap();
        let root = home.join(format!("workspace-{i}"));
        symlink(&install, &root).unwrap();
        let mut peer = oneshot_peer_with(&root, "codex", "success", |command| {
            command
                .env("HOME", home)
                .env_remove(CLAUDE.0)
                .env_remove(CODEX.0);
            for (var, dir) in overrides {
                command.env(var, home.join(dir));
            }
        });
        peer.initialize().await;
        let run = peer.call("tools/call", json!({
            "name":"run", "arguments":{"provider":"codex","prompt":"Review.","access":"edit"}
        })).await;
        if blocked {
            let spawn = peer
                .call(
                    "tools/call",
                    json!({
                        "name":"spawn", "arguments":{"provider":"claude","prompt":"Review."}
                    }),
                )
                .await;
            for response in [run, spawn] {
                assert_eq!(response["isError"], true);
                let result = &response["structuredContent"];
                assert!(result.get("status").is_none());
                assert_eq!(result["error"]["kind"], "invalid_input");
                assert!(
                    result["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("--cwd")
                );
            }
            assert!(fixture_runs(&root).is_empty());
            assert!(!root.join("claude/argv").exists());
        } else {
            assert_eq!(run["structuredContent"]["status"], "succeeded");
        }
    }
}

#[tokio::test]
async fn run_rejects_net_input_before_launch() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = oneshot_peer(workspace.path(), "codex", "success");
    peer.initialize().await;
    let tools = peer.call("tools/list", json!({})).await;
    let run_tool = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "run")
        .unwrap();
    assert!(run_tool["inputSchema"]["properties"].get("net").is_none());
    let response = peer.call("tools/call", json!({
        "name": "run",
        "arguments": {"provider": "codex", "prompt": "Do one turn.", "access": "read", "net": true},
    })).await;
    assert_eq!(response["isError"], true, "{response}");
    let error = &response["structuredContent"]["error"];
    assert_eq!(error["kind"], "invalid_input");
    assert!(error["message"].as_str().unwrap().contains("net"));
    assert!(fixture_runs(workspace.path()).is_empty());
}

#[tokio::test]
async fn run_rejects_resume_ids_that_look_like_options() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = oneshot_peer(workspace.path(), "claude", "success");
    peer.initialize().await;
    let rejected = peer
        .call(
            "tools/call",
            json!({
                "name":"run", "arguments":{"provider":"claude","prompt":"Resume.","resume":"-x"}
            }),
        )
        .await;
    assert_eq!(rejected["isError"], true, "{rejected}");
    let document = &rejected["structuredContent"];
    assert_eq!(document["error"]["kind"], "invalid_input");
    assert!(document.get("status").is_none(), "{rejected}");
    assert!(fixture_runs(workspace.path()).is_empty());
}

#[tokio::test]
async fn run_defaults_to_claude_read_access() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = oneshot_peer(root, "claude", "success");
    peer.initialize().await;
    let response = peer
        .call(
            "tools/call",
            json!({
                "name":"run", "arguments":{"provider":"claude","prompt":"Read the workspace."}
            }),
        )
        .await;
    assert_eq!(
        response["structuredContent"]["status"], "succeeded",
        "{response}"
    );
    let argv = fs::read_to_string(fixture_runs(root)[0].join("argv")).unwrap();
    let argv: Vec<_> = argv.split_terminator('\0').collect();
    assert!(
        argv.windows(2)
            .any(|args| args == ["--tools", "Read,Glob,Grep,Bash"])
    );
    assert!(
        argv.windows(2)
            .any(|args| args == ["--permission-mode", "dontAsk"])
    );
    let settings = argv
        .windows(2)
        .find(|args| args[0] == "--settings")
        .unwrap()[1];
    let settings: Value = serde_json::from_str(settings).unwrap();
    assert_eq!(settings["sandbox"]["enabled"], true);
    let cwd = root.join("worker-cwd").canonicalize().unwrap();
    let deny_write = settings["sandbox"]["filesystem"]["denyWrite"]
        .as_array()
        .unwrap();
    assert!(deny_write.contains(&json!(format!("/{}/**", cwd.display()))));
}

#[tokio::test]
async fn run_provider_failure_returns_the_full_tool_result() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = oneshot_peer(workspace.path(), "claude", "nonzero_terminal");
    peer.initialize().await;
    let response = peer
        .call(
            "tools/call",
            json!({
                "name":"run","arguments":{"provider":"claude","prompt":"Do one turn."}
            }),
        )
        .await;
    assert_eq!(response["isError"], true);
    let result = &response["structuredContent"];
    assert_eq!(result["status"], "failed");
    assert_eq!(result["error"]["kind"], "provider");
    assert_eq!(result["error"]["provider_exit_code"], 9);
    assert_eq!(result["session_id"], "claude-test-session");
    assert_eq!(result["text"], "PARTIAL ANSWER");
    assert_eq!(response["content"][0]["text"], result["text"]);
}

#[tokio::test]
async fn run_provider_timeout_returns_the_full_tool_result() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = oneshot_peer(workspace.path(), "codex", "interruptible");
    peer.initialize().await;
    let response = peer
        .call(
            "tools/call",
            json!({
                "name":"run",
                "arguments":{"provider":"codex","prompt":"Wait for the deadline.","timeout_ms":1000}
            }),
        )
        .await;
    assert_eq!(response["isError"], true, "{response}");
    let result = &response["structuredContent"];
    assert_eq!(result["provider"], "codex");
    assert_eq!(result["status"], "timed_out");
    assert_eq!(result["timeout_ms"], 1000);
    assert_eq!(
        result["error"]["message"],
        "Codex exceeded its execution timeout (1s)"
    );
    assert_eq!(result["error"]["kind"], "timeout");
}

// Linux only: on hosted macOS runners the provider never starts while the
// injected clock library is loaded, although the test passes on a local Mac.
// The unit tests in due-mcp cover the wall-clock decision on every platform.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn wall_clock_timeout_settles_provider_processes_for_direct_calls_and_tasks() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let clock = root.join("wall-clock.so");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wall-clock.c");
    let (library_flag, loader) = ("-shared", "LD_PRELOAD");
    let mut compiler = Command::new("cc");
    session_roots(&mut compiler, root);
    assert!(
        compiler
            .args([library_flag, "-fPIC", "-o"])
            .arg(&clock)
            .arg(source)
            .status()
            .await
            .unwrap()
            .success()
    );

    for task in [false, true] {
        let dir = tempfile::tempdir_in(root).unwrap();
        let jump = dir.path().join("wake");
        let mut peer = oneshot_peer_with(dir.path(), "codex", "interruptible", |command| {
            set_interrupt_grace(command);
            command.env(loader, &clock).env("DUE_TEST_WALL_JUMP", &jump);
        });
        peer.initialize().await;
        let mut args = json!({"name":"run","arguments":{"provider":"codex","prompt":"Wait."}});
        if task {
            args["task"] = json!({});
        }
        let request = peer.request("tools/call", args).await;
        let runs = started_runs(dir.path(), 1).await;
        fs::write(jump, "").unwrap();
        let frame = peer.receive().await;
        assert_eq!(frame["id"], request);
        let response = if task {
            task_result(&mut peer, &frame["result"]["task"]["taskId"]).await
        } else {
            frame["result"].clone()
        };
        assert_eq!(response["isError"], true);
        let result = &response["structuredContent"];
        assert_eq!(result["status"], "timed_out");
        assert_eq!(result["error"]["kind"], "timeout");
        assert_eq!(
            result["error"]["message"],
            "run exceeded its wall-clock deadline (1800000 ms)"
        );
        assert_stopped(&runs[0]);
    }
}

#[tokio::test]
async fn cancelling_run_request_stops_the_provider() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = interruptible_peer(root);
    peer.initialize().await;
    let request = peer
        .request(
            "tools/call",
            json!({
                "name":"run","arguments":{"provider":"codex","prompt":"Wait for cancellation."}
            }),
        )
        .await;
    let runs = started_runs(root, 1).await;
    peer.cancel(request).await;
    timeout(DEADLINE, async {
        while !runs[0].join("interrupt").is_file() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cancellation did not reach the provider");
    peer.call("ping", json!({})).await;
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert_stopped(&runs[0]);
}

#[tokio::test]
async fn run_rejects_excess_concurrency_and_eof_settles_active_runs() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = interruptible_peer(root);
    peer.initialize().await;
    let arguments = json!({
        "name":"run","arguments":{"provider":"codex","prompt":"Wait for shutdown."}
    });
    let mut task_arguments = arguments.clone();
    task_arguments["task"] = json!({});
    let task = peer.call("tools/call", task_arguments).await;
    assert!(task["task"]["taskId"].is_string(), "{task}");
    let mut requests = Vec::new();
    for _ in 0..7 {
        requests.push(peer.request("tools/call", arguments.clone()).await);
    }
    let runs = started_runs(root, 8).await;
    let rejected = peer.call("tools/call", arguments).await;
    assert_eq!(rejected["isError"], true);
    assert_eq!(rejected["structuredContent"]["error"]["kind"], "busy");
    assert_eq!(fixture_runs(root).len(), 8);

    drop(peer.input);
    for _ in 0..7 {
        let line = timeout(DEADLINE, peer.output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        let id = response["id"].as_u64().unwrap();
        let index = requests.iter().position(|request| *request == id).unwrap();
        requests.swap_remove(index);
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["structuredContent"]["status"],
            "cancelled"
        );
        assert_eq!(
            response["result"]["structuredContent"]["error"]["kind"],
            "cancelled"
        );
    }
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    for run in runs {
        assert_stopped(&run);
    }
}

#[tokio::test]
async fn a_run_slot_reopens_and_resident_tools_keep_their_capacity() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = interruptible_peer(root);
    peer.initialize().await;
    let resident = peer
        .tool(
            "spawn",
            json!({"provider":"claude","prompt":"ask","access":"inherit"}),
        )
        .await;
    peer.awaiting_input(&resident["run"]).await;

    let run_call = json!({"name":"run","arguments":{"provider":"codex","prompt":"Hold."}});
    let mut runs = Vec::new();
    for _ in 0..8 {
        runs.push(peer.request("tools/call", run_call.clone()).await);
    }
    let fixtures = started_runs(root, 8).await;
    let rejected = peer.call("tools/call", run_call.clone()).await;
    assert_eq!(rejected["isError"], true);
    assert_eq!(rejected["structuredContent"]["error"]["kind"], "busy");
    assert!(rejected["structuredContent"].get("status").is_none());

    let mut waits = Vec::new();
    for _ in 0..14 {
        waits.push(
            peer.request(
                "tools/call",
                json!({
                    "name":"wait","arguments":{"runs":[resident["run"]],"timeout_ms":10000}
                }),
            )
            .await,
        );
    }
    let interrupt = peer
        .request(
            "tools/call",
            json!({
                "name":"interrupt","arguments":{"run":resident["run"]}
            }),
        )
        .await;
    timeout(Duration::from_secs(5), async {
        let mut interrupted = false;
        for _ in 0..15 {
            let response = peer.receive().await;
            let result = &response["result"];
            assert_ne!(result["isError"], true, "{response}");
            let id = response["id"].as_u64().unwrap();
            if id == interrupt {
                assert_eq!(result["structuredContent"]["result"]["status"], "cancelled");
                interrupted = true;
            } else {
                let index = waits.iter().position(|request| *request == id).unwrap();
                waits.swap_remove(index);
                assert_eq!(
                    result["structuredContent"]["condition_met"], true,
                    "{response}"
                );
            }
        }
        assert!(interrupted && waits.is_empty());
    })
    .await
    .expect("runs blocked resident waits or controls");

    fs::write(root.join("oneshot/finish"), "").unwrap();
    peer.cancel(runs[0]).await;
    timeout(STOP_DEADLINE, async {
        loop {
            let response = peer.call("tools/call", run_call.clone()).await;
            if response["structuredContent"]["error"]["kind"] != "busy" {
                assert_eq!(
                    response["structuredContent"]["status"], "succeeded",
                    "{response}"
                );
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the cancelled run did not free its slot");
    assert_eq!(fixture_runs(root).len(), 9);
    let stopped: Vec<_> = fixtures
        .iter()
        .filter(|run| run.join("interrupt").is_file())
        .collect();
    assert_eq!(stopped.len(), 1);
    assert_stopped(stopped[0]);

    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn server_shutdown_signal_interrupts_a_blocking_run() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = interruptible_peer(root);
    peer.initialize().await;
    peer.request(
        "tools/call",
        json!({
            "name":"run", "arguments":{"provider":"codex","prompt":"Wait for shutdown."}
        }),
    )
    .await;
    let runs = started_runs(root, 1).await;
    let pid = peer.child.id().unwrap().to_string();
    assert!(
        Command::new("/bin/kill")
            .args(["-TERM", &pid])
            .status()
            .await
            .unwrap()
            .success()
    );
    assert!(
        timeout(STOP_DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert_stopped(&runs[0]);
}

async fn task_result(peer: &mut Peer, id: &Value) -> Value {
    timeout(DEADLINE, async {
        loop {
            let status = peer.call("tasks/get", json!({"taskId": id})).await;
            if status["status"] != "working" {
                assert_eq!(status["status"], "completed", "{status}");
                return status["result"].clone();
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("task did not complete")
}

#[tokio::test]
async fn run_as_a_task_returns_the_answer() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = oneshot_peer(workspace.path(), "claude", "success");
    peer.initialize().await;
    for (requested_ms, expected_ms, clamped) in [
        (None, 1_800_000, false),
        (Some(14_400_000), 14_400_000, false),
        (Some(14_400_001), 14_400_000, true),
    ] {
        let mut args = json!({"provider":"claude","prompt":"Do one turn."});
        if let Some(ms) = requested_ms {
            args["timeout_ms"] = json!(ms);
        }
        let started = peer
            .call(
                "tools/call",
                json!({"name":"run", "arguments":args, "task":{}}),
            )
            .await;
        let id = &started["task"]["taskId"];
        assert!(id.is_string(), "{started}");
        let result = task_result(&mut peer, id).await;
        assert_ne!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["status"], "succeeded");
        assert_eq!(result["structuredContent"]["timeout_ms"], expected_ms);
        assert_eq!(
            result["structuredContent"].get("timeout_clamped"),
            clamped.then_some(&Value::Bool(true))
        );
        assert_eq!(result["content"][0]["text"], "FINAL ANSWER");
    }
}

#[tokio::test]
async fn cancelling_run_task_stops_the_provider_and_preserves_its_result() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = interruptible_peer(root);
    peer.initialize().await;
    let started = peer
        .call(
            "tools/call",
            json!({
                "name":"run","arguments":{"provider":"codex","prompt":"Wait for cancellation."},
                "task":{}
            }),
        )
        .await;
    let runs = started_runs(root, 1).await;
    let id = &started["task"]["taskId"];
    peer.call("tasks/cancel", json!({"taskId":id})).await;
    let result = task_result(&mut peer, id).await;
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(result["structuredContent"]["status"], "cancelled");
    assert_eq!(result["structuredContent"]["error"]["kind"], "cancelled");
    assert_stopped(&runs[0]);
}

fn session_roots(command: &mut Command, root: &Path) {
    command
        .env("HOME", root)
        .env("CLAUDE_CONFIG_DIR", root.join("claude-config"))
        .env("CODEX_HOME", root.join("codex-home"))
        .env("PILOT_STATE_DIR", root.join("pilot-state"));
}

async fn cli_session(root: &Path, args: &[&str], exit_code: i32) -> Value {
    let output = due_command(root)
        .current_dir(root.join("worker-cwd"))
        .arg("session")
        .args(args)
        .args(["--output", "json"])
        .output()
        .await
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn session_tools_match_the_cli_and_report_refusals_and_open_turns() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = Peer::start(root, None);
    let cwd = root.join("worker-cwd").canonicalize().unwrap();
    let project = root.join("claude-config/projects/-work");
    fs::create_dir_all(&project).unwrap();
    let closed_id = "aaaa1111-48aa-4aa3-a81b-f6e7f07c8fb1";
    let open_id = "aaaa2222-48aa-4aa3-a81b-f6e7f07c8fb1";
    let secret = "sk-ant-fake-abcdefghijklmnopqrstuvwxyz";
    let prompt = json!({
        "type": "user", "cwd": cwd, "timestamp": "2026-11-28T10:00:00.000Z",
        "message": {"content": format!("TOKEN={secret}.")}
    });
    let answer = json!({
        "type": "assistant", "cwd": cwd, "timestamp": "2026-11-28T10:00:03.000Z",
        "message": {"id": "m1", "stop_reason": "end_turn", "content": [{"type": "text","text": format!("Done with {secret}.")}]}
    });
    // The bare key crosses show's 60-unit cut. Its redaction fits exactly.
    let prefix = "Investigate the failure using this key: ";
    let open_prompt = json!({
        "type": "user", "cwd": "/other", "message": {"content": format!("{prefix}{secret}")}
    });
    // Future mtimes keep the reported age stable across the CLI and MCP calls.
    let future = SystemTime::now() + Duration::from_secs(3600);
    for (id, transcript, mtime) in [
        (closed_id, format!("{prompt}\n{answer}\n"), future),
        (
            open_id,
            format!("{open_prompt}\n"),
            future + Duration::from_secs(10),
        ),
    ] {
        let path = project.join(format!("{id}.jsonl"));
        fs::write(&path, transcript).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }
    peer.initialize().await;

    for (tool, input, command) in [
        ("session_list", json!({}), vec!["list"]),
        (
            "session_list",
            json!({"n":1,"hours":1.5,"here":true}),
            vec!["list", "-n", "1", "--hours", "1.5", "--here"],
        ),
        ("session_list", json!({"all":true}), vec!["list", "--all"]),
        (
            "session_show",
            json!({"id":"aaaa1111"}),
            vec!["show", "aaaa1111"],
        ),
        ("session_show", json!({"id":open_id}), vec!["show", open_id]),
        (
            "session_last",
            json!({"id":closed_id}),
            vec!["last", closed_id],
        ),
        (
            "session_last",
            json!({"id":closed_id,"n":2,"turn":1,"steps":true,"chars":20,"no_harness":true}),
            vec![
                "last",
                closed_id,
                "-n",
                "2",
                "--turn",
                "1",
                "--steps",
                "--chars",
                "20",
                "--no-harness",
            ],
        ),
        (
            "session_last",
            json!({"id":closed_id,"types":["prompt","answer"]}),
            vec!["last", closed_id, "--types", "prompt,answer"],
        ),
        (
            "session_wait",
            json!({"id":closed_id,"timeout_ms":0}),
            vec!["wait", closed_id, "--timeout", "0s"],
        ),
    ] {
        let actual = peer.tool(tool, input).await;
        let mut expected = cli_session(root, &command, 0).await;
        match tool {
            "session_show" => {
                let preview = &expected["sessions"][0]["last_prompt"];
                if command[1] == open_id {
                    assert_eq!(preview, &format!("{prefix}[redacted:anthropic]"));
                } else {
                    assert_eq!(preview, "TOKEN=[redacted:anthropic].");
                }
            }
            "session_wait" => {
                assert_eq!(expected["text"], format!("Done with {secret}."));
                expected["text"] = json!("Done with [redacted:anthropic].");
            }
            _ => {}
        }
        assert_eq!(actual, expected, "{tool} {command:?}");
        let text = actual.to_string();
        assert!(!text.contains(secret), "{actual}");
        assert!(text.contains("[redacted:"), "{actual}");
        if command.contains(&"--here") {
            assert_eq!(actual["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(actual["sessions"][0]["session_id"], closed_id);
        }
    }

    for (input, flags, ids) in [
        (
            json!({"state":["at-rest"],"n":1}),
            vec!["--state", "at-rest", "-n", "1"],
            vec![closed_id],
        ),
        (
            json!({"state":["working","at-rest"],"exclude":"aaaa"}),
            vec![
                "--state",
                "working",
                "--state",
                "at-rest",
                "--exclude",
                "aaaa",
            ],
            vec![open_id, closed_id],
        ),
        (
            json!({"state":["working","at-rest"],"exclude":open_id,"files":true,"prompt_chars":12}),
            vec![
                "--state",
                "working",
                "--state",
                "at-rest",
                "--exclude",
                open_id,
                "--files",
                "--prompt-chars",
                "12",
            ],
            vec![closed_id],
        ),
    ] {
        let files = input["files"] == true;
        let actual = peer.tool("session_list", input).await;
        let mut command = vec!["list"];
        command.extend(flags);
        assert_eq!(actual, cli_session(root, &command, 0).await);
        let rows = actual["sessions"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["session_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ids
        );
        for row in rows {
            if files {
                assert_eq!(
                    row["file"],
                    json!(project.join(format!("{closed_id}.jsonl")))
                );
                // The cut falls inside the redaction marker following TOKEN=.
                assert_eq!(row["last_prompt"], "TOKEN=[redac...");
            } else {
                assert!(row.get("file").is_none());
            }
        }
    }
    for input in [
        json!({"state":[]}),
        json!({"state":["busy"]}),
        json!({"prompt_chars":0}),
        json!({"prompt_chars":256}),
    ] {
        let result = peer
            .call(
                "tools/call",
                json!({"name":"session_list","arguments":input}),
            )
            .await;
        assert_eq!(result["isError"], true, "{input}: {result}");
    }

    for id in ["missing-id", "aaaa", secret] {
        let response = peer
            .call(
                "tools/call",
                json!({
                    "name":"session_show", "arguments":{"id":id}
                }),
            )
            .await;
        assert_eq!(response["isError"], true, "{response}");
        let mut expected = cli_session(root, &["show", id], 3).await;
        if id == secret {
            expected["message"] = json!("No session starts with [redacted:anthropic].");
        }
        expected["kind"] = json!("refused");
        assert_eq!(response["structuredContent"]["error"], expected);
    }

    let invalid = peer
        .call(
            "tools/call",
            json!({
                "name":"session_wait", "arguments":{"id":open_id,"timeout_ms":10001}
            }),
        )
        .await;
    assert_eq!(
        invalid["structuredContent"]["error"]["kind"],
        "invalid_input"
    );
    let began = Instant::now();
    let open = peer
        .tool("session_wait", json!({"id":open_id,"timeout_ms":200}))
        .await;
    assert!(began.elapsed() >= Duration::from_millis(200));
    assert!(began.elapsed() < Duration::from_secs(4));
    assert_eq!(open["end"], "open");
    assert_eq!(open["waited"], true);
    assert_eq!(open["text"], Value::Null);
}

#[tokio::test]
async fn session_tools_reject_paths_in_ids() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = Peer::start(root, None);
    let file = root.join("outside.jsonl");
    fs::write(
        &file,
        r#"{"type":"user","message":{"content":"Outside the roots."}}"#,
    )
    .unwrap();
    peer.initialize().await;
    for name in ["session_show", "session_last", "session_wait"] {
        for id in [
            file.to_str().unwrap(),
            "directory/id",
            r"directory\id",
            "id.jsonl",
            "id.zst",
        ] {
            let result = peer
                .call("tools/call", json!({"name":name,"arguments":{"id":id}}))
                .await;
            assert_eq!(result["isError"], true, "{result}");
            assert_eq!(
                result["structuredContent"]["error"],
                json!({"kind":"invalid_input","message":"id must be a full session ID or a unique prefix"}),
                "{name} accepted {id}"
            );
        }
    }
}

#[tokio::test]
async fn cancelled_session_wait_holds_its_slot_until_blocking_io_finishes() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let ps_dir = root.join("ps-fixture");
    fs::create_dir(&ps_dir).unwrap();
    let ps = ps_dir.join("ps");
    fs::write(
        &ps,
        r#"#!/bin/sh
: > "$DUE_TEST_PS_DIR/started.$$"
while [ -d "$DUE_TEST_PS_DIR" ] && [ ! -f "$DUE_TEST_PS_DIR/release" ]; do
    /bin/sleep 0.01
done
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&ps, fs::Permissions::from_mode(0o755)).unwrap();
    let paths = std::iter::once(ps_dir.clone())
        .chain(env::split_paths(&env::var_os("PATH").unwrap()).collect::<Vec<_>>());
    let mut peer = Peer::start_with(root, None, |command| {
        command
            .env("PATH", env::join_paths(paths).unwrap())
            .env("DUE_TEST_PS_DIR", &ps_dir);
    });
    let id = "aaaa1111-48aa-4aa3-a81b-f6e7f07c8fb1";
    let project = root.join("claude-config/projects/-work");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{id}.jsonl")),
        "{\"type\":\"user\",\"message\":{\"content\":\"Still working.\"}}\n",
    )
    .unwrap();
    let records = root.join("claude-config/sessions");
    fs::create_dir_all(&records).unwrap();
    fs::write(
        records.join("123.json"),
        json!({"sessionId":id,"pid":123}).to_string(),
    )
    .unwrap();
    peer.initialize().await;

    let mut waits = Vec::new();
    for _ in 0..4 {
        waits.push(
            peer.request(
                "tools/call",
                json!({
                    "name":"session_wait","arguments":{"id":id,"timeout_ms":10000}
                }),
            )
            .await,
        );
    }
    timeout(Duration::from_secs(3), async {
        loop {
            let started = fs::read_dir(&ps_dir)
                .unwrap()
                .filter(|entry| {
                    entry
                        .as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("started.")
                })
                .count();
            if started == waits.len() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("session waits did not reach the fixture holder lookup");

    let last = json!({"name":"session_last","arguments":{"id":id}});
    peer.cancel(waits[0]).await;
    for _ in 0..5 {
        let result = peer.call("tools/call", last.clone()).await;
        assert_eq!(
            result["structuredContent"]["error"]["kind"], "busy",
            "{result}"
        );
        sleep(Duration::from_millis(30)).await;
    }

    fs::write(ps_dir.join("release"), "").unwrap();
    timeout(Duration::from_secs(2), async {
        loop {
            let result = peer.call("tools/call", last.clone()).await;
            if result["structuredContent"]["error"]["kind"] != "busy" {
                assert_eq!(
                    result["structuredContent"]["turns"][0]["end"], "open",
                    "{result}"
                );
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cancelled session wait did not exit when holder lookup returned");

    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn spawn_reports_access_policy_and_filters_the_resident_environment() {
    for access in ["read", "edit", "inherit"] {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let mut peer = Peer::start_with(&root, None, |command| {
            command
                .env("CODEX_SESSION_ID", "fixture-session")
                .env("DUE_FIXTURE_TOKEN", "synthetic-token-value")
                .env(
                    "DATABASE_URL",
                    "postgresql://fixture:synthetic-password@db.invalid",
                )
                .env("DUE_FIXTURE_LABEL", "kept");
        });
        let user_settings = root.join("claude-config/settings.json");
        fs::create_dir(user_settings.parent().unwrap()).unwrap();
        fs::write(
            &user_settings,
            r#"{"permissions":{"deny":["Bash(git push:*)"]}}"#,
        )
        .unwrap();
        let project_settings = root.join("worker-cwd/.claude/settings.json");
        fs::create_dir(project_settings.parent().unwrap()).unwrap();
        fs::write(
            &project_settings,
            r#"{"permissions":{"deny":["Bash(curl:*)"]}}"#,
        )
        .unwrap();
        for provider in ["claude", "codex"] {
            fs::write(root.join(provider).join("capture-names"), "").unwrap();
        }
        fs::write(
            root.join("codex/mcp-servers"),
            r#"[{"name":"user-server","enabled":true},{"name":"off","enabled":false}]"#,
        )
        .unwrap();
        let reported = if access == "inherit" {
            json!({})
        } else {
            fs::write(
                root.join("codex/thread-policy"),
                r#""sandbox":{"type":"readOnly"},"approvalPolicy":"never""#,
            )
            .unwrap();
            json!({"sandbox":{"type":"readOnly"},"approval_policy":"never"})
        };
        peer.initialize().await;

        for provider in ["claude", "codex"] {
            let fixture = root.join(provider);
            let mut input = json!({"provider":provider,"prompt":"first"});
            if access != "read" {
                input["access"] = json!(access);
            }
            let started = peer.tool("spawn", input).await;
            assert_eq!(started["access"], access, "{started}");
            assert_eq!(started["state"], "starting");
            assert!(started.get("reported_policy").is_none());
            let first = finished_by_polling(&mut peer, &started["run"]).await;
            assert_eq!(first["text"], "turn 1");
            assert_eq!(first["env"], started["env"]);
            assert_eq!(first["access"], access);
            let inspected = peer.tool("inspect", json!({"run":started["run"]})).await;
            assert_eq!(inspected["saved_session"]["worker"]["access"], access);
            let filtered = access != "inherit";
            assert_eq!(started["env"]["set"]["DUE_WORKER_DEPTH"], "1");
            assert_eq!(fs::read_to_string(fixture.join("depth")).unwrap(), "1");
            let names = fs::read_to_string(fixture.join("variable-names")).unwrap();
            let names: Vec<_> = names.lines().collect();
            assert!(names.contains(&"DUE_FIXTURE_LABEL"));
            assert!(!names.contains(&"CODEX_SESSION_ID"));
            assert_eq!(names.contains(&"DATABASE_URL"), !filtered);
            assert_eq!(names.contains(&"DUE_FIXTURE_TOKEN"), !filtered);
            let removed = if filtered {
                json!(["CODEX_SESSION_ID", "DATABASE_URL", "DUE_FIXTURE_TOKEN"])
            } else {
                json!(["CODEX_SESSION_ID"])
            };
            assert_eq!(started["env"]["removed"], removed);
            let serialized = started.to_string();
            assert!(!serialized.contains("synthetic-token-value"));
            assert!(!serialized.contains("synthetic-password"));

            let argv = fs::read_to_string(fixture.join("argv")).unwrap();
            let argv: Vec<_> = argv.split_terminator('\0').collect();
            if provider == "claude" {
                assert!(
                    argv.windows(2)
                        .any(|pair| pair == ["--input-format", "stream-json"])
                );
                assert!(
                    argv.windows(2)
                        .any(|pair| pair == ["--permission-prompt-tool", "stdio"])
                );
                assert!(!argv.contains(&"--permission-prompts"));
                assert_eq!(names.contains(&"CLAUDE_CODE_DISABLE_AUTO_MEMORY"), filtered);
                if filtered {
                    assert!(
                        argv.windows(2)
                            .any(|pair| pair == ["--permission-mode", "dontAsk"])
                    );
                    assert_eq!(
                        started["native_policy"],
                        json!({"permission_mode":"dontAsk","sandbox_enabled":true})
                    );
                    let settings = argv
                        .windows(2)
                        .find(|pair| pair[0] == "--settings")
                        .unwrap()[1];
                    let settings: Value = serde_json::from_str(settings).unwrap();
                    assert_eq!(settings["sandbox"]["enabled"], true);
                    assert_eq!(settings["sandbox"]["failIfUnavailable"], true);
                    assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
                    let deny_write = settings["sandbox"]["filesystem"]["denyWrite"]
                        .as_array()
                        .unwrap();
                    assert_eq!(
                        deny_write
                            .contains(&json!(format!("/{}/**", root.join("worker-cwd").display()))),
                        access == "read"
                    );
                    assert_eq!(
                        settings["permissions"]["deny"],
                        json!(["Bash(git push:*)", "Bash(curl:*)"])
                    );
                    assert_eq!(
                        started["deny_files"],
                        json!([
                            {"path":user_settings,"status":"applied","count":1},
                            {"path":project_settings,"status":"applied","count":1}
                        ])
                    );
                } else {
                    assert!(!argv.contains(&"--permission-mode"));
                    assert!(!argv.contains(&"--settings"));
                }
            } else {
                assert!(argv.contains(&"app-server"));
                let request: Value =
                    serde_json::from_slice(&fs::read(fixture.join("thread-open-request")).unwrap())
                        .unwrap();
                assert_eq!(request["method"], "thread/start");
                assert_eq!(inspected["reported_policy"], reported);
                if filtered {
                    let mode = if access == "read" {
                        "read-only"
                    } else {
                        "workspace-write"
                    };
                    let sandbox_arg = format!("sandbox_mode=\"{mode}\"");
                    assert_eq!(request["params"]["sandbox"], mode);
                    assert_eq!(request["params"]["approvalPolicy"], "never");
                    assert!(argv.windows(2).any(|pair| pair == ["-c", &sandbox_arg]));
                    assert!(
                        argv.windows(2)
                            .any(|pair| pair == ["-c", r#"approval_policy="never""#])
                    );
                    assert!(
                        argv.windows(2)
                            .any(|pair| pair == ["-c", "mcp_servers.user-server.enabled=false"])
                    );
                    assert!(!argv.iter().any(|arg| arg.starts_with("mcp_servers.off.")));
                    let probe = fs::read(fixture.join("mcp-argv")).unwrap();
                    let probe: Vec<_> = probe
                        .split(|byte| *byte == 0)
                        .filter(|arg| !arg.is_empty())
                        .map(|arg| std::str::from_utf8(arg).unwrap())
                        .collect();
                    assert_eq!(probe[probe.len() - 3..], ["mcp", "list", "--json"]);
                    assert!(
                        probe
                            .windows(2)
                            .any(|pair| pair == ["--disable", "plugins"])
                    );
                    assert_eq!(
                        started["native_policy"],
                        json!({"sandbox_mode":mode,"approval_policy":"never","mcp_servers_disabled":1})
                    );
                } else {
                    assert!(!fixture.join("mcp-argv").exists());
                    assert!(!argv.contains(&"-c"));
                    assert!(request["params"].get("sandbox").is_none());
                    assert!(request["params"].get("approvalPolicy").is_none());
                }
            }
            if provider == "codex" || !filtered {
                assert_eq!(started["deny_files"], json!([]));
            }
            if !filtered {
                assert!(started.get("native_policy").is_none());
            }

            let second = peer
                .tool(
                    "follow_up",
                    json!({"session":started["session"],"prompt":"next"}),
                )
                .await;
            for field in [
                "access",
                "env",
                "deny_files",
                "native_policy",
                "reported_policy",
            ] {
                assert_eq!(second[field], inspected[field]);
            }
            assert_eq!(
                finished_by_polling(&mut peer, &second["run"]).await["text"],
                "turn 2"
            );
            peer.tool("release_session", json!({"session":started["session"]}))
                .await;
        }
        drop(peer.input);
        assert!(
            timeout(DEADLINE, peer.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[tokio::test]
async fn spawn_returns_while_native_initialize_is_waiting() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    let fixture = workspace.path().join("codex");
    fs::write(fixture.join("hold-initialize"), "").unwrap();
    peer.initialize().await;
    let spawn = peer
        .request(
            "tools/call",
            json!({"name":"spawn","arguments":{"provider":"codex","prompt":"first"}}),
        )
        .await;
    timeout(DEADLINE, async {
        while !fixture.join("initialize-waiting").is_file() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("fixture did not receive initialize");

    let response = timeout(Duration::from_secs(5), peer.receive()).await;
    fs::write(fixture.join("release-initialize"), "").unwrap();
    let response = response.expect("spawn waited for native initialization");
    assert_eq!(response["id"], spawn);
    let started = &response["result"]["structuredContent"];
    assert_eq!(started["state"], "starting", "{response}");
    assert_eq!(started["native_policy"]["sandbox_mode"], "read-only");
    assert_eq!(started["env"]["set"]["DUE_WORKER_DEPTH"], "1");
    assert_eq!(started["deny_files"], json!([]));
    assert!(started.get("reported_policy").is_none());
    assert_eq!(
        finished_by_polling(&mut peer, &started["run"]).await["text"],
        "turn 1"
    );
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn spawn_rejects_broader_codex_policy_before_starting_a_turn() {
    for (policy, reported, expected) in [
        (
            r#""sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never""#,
            json!({"sandbox":{"type":"dangerFullAccess"},"approval_policy":"never"}),
            "dangerFullAccess",
        ),
        (
            r#""approvalPolicy":"on-request""#,
            json!({"approval_policy":"on-request"}),
            "on-request",
        ),
        // A response without either field leaves the policy unconfirmed.
        ("", json!({}), "Reported sandbox unreported"),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let mut peer = Peer::start(workspace.path(), None);
        let fixture = workspace.path().join("codex");
        fs::write(fixture.join("thread-policy"), policy).unwrap();
        peer.initialize().await;
        let started = peer
            .tool(
                "spawn",
                json!({"provider":"codex","prompt":"must not start"}),
            )
            .await;
        let result = finished_by_polling(&mut peer, &started["run"]).await;
        assert_eq!(result["status"], "failed", "{result}");
        assert_eq!(result["error"]["kind"], "provider");
        let message = result["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("Requested sandbox read-only and approvalPolicy never"),
            "{message}"
        );
        assert!(message.contains("Reported sandbox"), "{message}");
        assert!(message.contains(expected), "{message}");
        assert!(fixture.join("exited").is_file());
        let input = fs::read_to_string(fixture.join("input.jsonl")).unwrap();
        assert!(!input.contains("turn/start"), "{input}");
        let inspected = peer.tool("inspect", json!({"run":started["run"]})).await;
        assert_eq!(inspected["reported_policy"], reported);
        peer.tool("release_session", json!({"session":started["session"]}))
            .await;
    }
}

#[tokio::test]
async fn read_claude_automatically_denies_permission_requests() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let started = peer
        .tool(
            "spawn",
            json!({"provider":"claude","access":"read","prompt":"ask"}),
        )
        .await;
    let result = finished_by_polling(&mut peer, &started["run"]).await;
    assert_eq!(result["text"], "permission denied");
    let inspected = peer.tool("inspect", json!({"run":started["run"]})).await;
    assert_eq!(inspected["interactions"], json!([]));
    let items = peer.read_all(&started["session"], &mut 0).await;
    assert!(items.iter().any(|item| item["kind"] == "permission_denied"
        && item["data"]["method"] == "can_use_tool"
        && item["data"]["request_id"] == "permission-1"));
    assert!(items.iter().all(|item| item["kind"] != "interaction"));
    peer.tool("release_session", json!({"session":started["session"]}))
        .await;
}

#[tokio::test]
async fn malformed_claude_settings_refuse_spawn_before_launch() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut peer = Peer::start(root, None);
    fs::create_dir(root.join("claude-config")).unwrap();
    fs::write(root.join("claude-config/settings.json"), "{invalid JSON").unwrap();
    peer.initialize().await;
    for access in ["read", "edit"] {
        let result = peer.call("tools/call", json!({"name":"spawn","arguments":{"provider":"claude","access":access,"prompt":"first"}})).await;
        assert_eq!(result["isError"], true);
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["kind"], "invalid_input", "{error}");
        assert!(error["message"].as_str().unwrap().contains("settings.json"));
        assert!(!root.join("claude/argv").exists());
    }
}

#[tokio::test]
async fn profile_access_defaults_to_read_and_can_allow_edits() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let catalog = root.join("profiles.json");
    fs::write(
        &catalog,
        json!({"schema_version":1,"profiles":[
            {"name":"reviewer","provider":"codex"},
            {"name":"editor","provider":"codex","access":"edit"},
            {"name":"claude-editor","provider":"claude","access":"edit"}
        ]})
        .to_string(),
    )
    .unwrap();
    let mut peer = Peer::start_with(root, Some(&catalog), |command| {
        command
            .env("PROFILE_FIXTURE_TOKEN", "synthetic")
            .env("PROFILE_FIXTURE_LABEL", "kept");
    });
    for provider in ["claude", "codex"] {
        fs::write(root.join(provider).join("capture-names"), "").unwrap();
    }
    peer.initialize().await;
    for (profile, provider, access) in [
        ("reviewer", "codex", "read"),
        ("editor", "codex", "edit"),
        ("claude-editor", "claude", "edit"),
    ] {
        let fixture = root.join(provider);
        let started = peer
            .tool("spawn", json!({"profile":profile,"prompt":"first"}))
            .await;
        assert_eq!(started["access"], access);
        assert_eq!(started["env"]["removed"], json!(["PROFILE_FIXTURE_TOKEN"]));
        assert!(started.get("reported_policy").is_none());
        assert_eq!(
            finished_by_polling(&mut peer, &started["run"]).await["text"],
            "turn 1"
        );
        let argv = fs::read_to_string(fixture.join("argv")).unwrap();
        let argv: Vec<_> = argv.split_terminator('\0').collect();
        if provider == "codex" {
            let sandbox = if access == "edit" {
                "workspace-write"
            } else {
                "read-only"
            };
            assert_eq!(started["native_policy"]["sandbox_mode"], sandbox);
            let sandbox_arg = format!("sandbox_mode=\"{sandbox}\"");
            assert!(argv.windows(2).any(|pair| pair == ["-c", &sandbox_arg]));
        } else {
            assert_eq!(started["native_policy"]["permission_mode"], "dontAsk");
            assert!(
                argv.windows(2)
                    .any(|pair| pair == ["--tools", "Read,Glob,Grep,Edit,Write,Bash"])
            );
        }
        let names = fs::read_to_string(fixture.join("variable-names")).unwrap();
        assert!(names.lines().any(|name| name == "PROFILE_FIXTURE_LABEL"));
        assert!(!names.lines().any(|name| name == "PROFILE_FIXTURE_TOKEN"));
        peer.tool("release_session", json!({"session":started["session"]}))
            .await;
    }
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn stdio_drives_two_resident_sessions_and_settles_on_eof() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let listed = peer.call("tools/list", json!({})).await;
    let spawn = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "spawn")
        .unwrap();
    assert_eq!(
        spawn["inputSchema"]["required"],
        json!(["prompt", "provider"])
    );
    assert!(spawn["inputSchema"]["properties"].get("profile").is_none());
    assert_eq!(
        spawn["inputSchema"]["properties"]["access"]["default"],
        "read"
    );
    let release = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "release_session")
        .unwrap();
    assert_eq!(release["inputSchema"]["required"], json!(["session"]));
    let mut expected = RESIDENT_TOOLS.to_vec();
    expected.extend([
        "run",
        "session_last",
        "session_list",
        "session_show",
        "session_wait",
    ]);
    expected.extend_from_slice(RECALL_TOOLS);
    expected.sort_unstable();
    assert_eq!(tool_names(&listed), expected);

    let claude = peer
        .tool(
            "spawn",
            json!({"provider":"claude","prompt":"first","access":"inherit"}),
        )
        .await;
    let codex = peer
        .tool("spawn", json!({"provider":"codex","prompt":"first"}))
        .await;
    assert_ne!(claude["session"], codex["session"]);
    let first = peer
        .tool(
            "wait",
            json!({"runs":[claude["run"],codex["run"]],"timeout_ms":10000}),
        )
        .await;
    assert_eq!(first["condition_met"], true, "{first}");
    for snapshot in first["runs"].as_array().unwrap() {
        assert_eq!(snapshot["result"]["text"], "turn 1");
    }

    let mut cursors = [0, 0];
    for (index, initial) in [&claude, &codex].into_iter().enumerate() {
        let session = &initial["session"];
        let second = peer
            .tool("follow_up", json!({"session":session,"prompt":"ask"}))
            .await;
        assert_eq!(second["session"], *session);
        assert_ne!(second["run"], initial["run"]);
        let pending = peer.awaiting_input(&second["run"]).await;
        let observed = peer
            .tool("wait", json!({"runs":[second["run"]],"timeout_ms":0}))
            .await;
        assert_eq!(observed["condition_met"], false);
        let token = &pending["interactions"][0]["id"];
        let items = peer.read_all(session, &mut cursors[index]).await;
        let interaction = items
            .iter()
            .find(|item| item["kind"] == "interaction")
            .unwrap();
        assert_eq!(interaction["run"], second["run"]);
        assert_eq!(interaction["interaction"], *token);
        assert!(interaction["data"]["request"].is_object());
        assert!(
            items
                .iter()
                .any(|item| item["run"] == initial["run"] && item["kind"] == "run_finished")
        );
        assert!(
            items
                .iter()
                .any(|item| item["data"].to_string().contains("fixturePayload"))
        );

        let (reply, expected) = if index == 0 {
            (json!({"behavior":"allow"}), "permission allowed")
        } else {
            (json!({"decision":"decline"}), "permission denied")
        };
        let receipt = peer
            .tool("respond", json!({"interaction":token,"response":reply}))
            .await;
        assert_eq!(receipt["interaction"], *token);
        let finished = peer
            .tool("wait", json!({"runs":[second["run"]],"timeout_ms":10000}))
            .await;
        assert_eq!(finished["condition_met"], true);
        assert_eq!(finished["runs"][0]["result"]["text"], expected);

        let tail = peer.read_all(session, &mut cursors[index]).await;
        assert!(
            tail.iter()
                .any(|item| item["run"] == second["run"] && item["kind"] == "run_finished")
        );
        let stale = peer
            .call(
                "tools/call",
                json!({
                    "name":"respond","arguments":{"interaction":token,"response":reply}
                }),
            )
            .await;
        assert_eq!(stale["isError"], true);
        assert_eq!(
            stale["structuredContent"]["error"]["kind"],
            "unknown_interaction"
        );
    }

    let interrupted = peer
        .tool(
            "follow_up",
            json!({"session":claude["session"],"prompt":"ask"}),
        )
        .await;
    peer.awaiting_input(&interrupted["run"]).await;
    let cancelled = peer
        .tool("interrupt", json!({"run":interrupted["run"]}))
        .await;
    assert_eq!(cancelled["result"]["status"], "cancelled", "{cancelled}");

    let held = peer
        .tool(
            "follow_up",
            json!({"session":codex["session"],"prompt":"ask"}),
        )
        .await;
    peer.awaiting_input(&held["run"]).await;
    let wait_id = peer
        .request(
            "tools/call",
            json!({
                "name":"wait","arguments":{"runs":[held["run"]],"timeout_ms":10000}
            }),
        )
        .await;
    drop(peer.input);
    let response = timeout(DEADLINE, peer.output.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["id"], wait_id);
    assert_eq!(
        response["result"]["structuredContent"]["runs"][0]["result"]["status"], "cancelled",
        "{response}"
    );
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    for provider in ["claude", "codex"] {
        let fixture = workspace.path().join(provider);
        assert!(fixture.join("exited").is_file());
        let cwd = fs::read_to_string(fixture.join("native-cwd")).unwrap();
        assert_eq!(
            Path::new(cwd.trim()),
            workspace.path().join("worker-cwd").canonicalize().unwrap()
        );
    }
}

#[tokio::test]
async fn saturated_waits_leave_room_to_interrupt() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let held = peer
        .tool("spawn", json!({"provider":"codex","prompt":"ask"}))
        .await;
    peer.awaiting_input(&held["run"]).await;

    let mut waits = Vec::new();
    for _ in 0..16 {
        waits.push(
            peer.request(
                "tools/call",
                json!({"name":"wait","arguments":{"runs":[held["run"]],"timeout_ms":10000}}),
            )
            .await,
        );
    }
    // Requests are handled concurrently. Wait for the two refusals, so every
    // wait has been admitted or refused before the interrupt is sent.
    for _ in 0..2 {
        let response = peer.receive().await;
        let id = response["id"].as_u64().unwrap();
        assert!(waits.contains(&id), "{response}");
        waits.retain(|wait| *wait != id);
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["structuredContent"]["error"]["kind"], "busy",
            "{response}"
        );
    }
    let interrupt = peer
        .request(
            "tools/call",
            json!({"name":"interrupt","arguments":{"run":held["run"]}}),
        )
        .await;
    timeout(Duration::from_secs(5), async {
        let mut interrupted = false;
        for _ in 0..=waits.len() {
            let response = peer.receive().await;
            let result = &response["result"];
            if response["id"] == interrupt {
                assert_eq!(
                    result["structuredContent"]["result"]["status"], "cancelled",
                    "{response}"
                );
                interrupted = true;
            } else {
                let id = response["id"].as_u64().unwrap();
                waits.retain(|wait| *wait != id);
                assert_eq!(
                    result["structuredContent"]["condition_met"], true,
                    "{response}"
                );
            }
        }
        assert!(interrupted);
        assert!(waits.is_empty());
    })
    .await
    .expect("interrupt queued behind the observation deadlines");

    peer.tool("release_session", json!({"session":held["session"]}))
        .await;
    assert!(workspace.path().join("codex/exited").is_file());
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn cancelling_wait_frees_capacity_and_leaves_run_active() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let held = peer
        .tool("spawn", json!({"provider":"codex","prompt":"ask"}))
        .await;
    let pending = peer.awaiting_input(&held["run"]).await;

    let mut waits = Vec::new();
    for _ in 0..15 {
        waits.push(
            peer.request(
                "tools/call",
                json!({"name":"wait","arguments":{"runs":[held["run"]],"timeout_ms":10000}}),
            )
            .await,
        );
    }
    let busy = peer.receive().await;
    assert_eq!(
        busy["result"]["structuredContent"]["error"]["kind"], "busy",
        "{busy}"
    );
    waits.retain(|id| busy["id"] != *id);
    assert_eq!(waits.len(), 14);
    let cancelled = waits.pop().unwrap();
    peer.send(json!({
        "jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":cancelled}
    }))
    .await;

    timeout(Duration::from_secs(3), async {
        loop {
            // The notification and tool requests can reach their handlers in
            // either order. Try a short observation until a permit is free.
            let replacement = peer
                .call(
                    "tools/call",
                    json!({"name":"wait","arguments":{"runs":[held["run"]],"timeout_ms":1}}),
                )
                .await;
            let content = &replacement["structuredContent"];
            if replacement["isError"] != true {
                assert_eq!(content["condition_met"], false, "{replacement}");
                assert_eq!(
                    content["runs"][0]["state"], "awaiting_input",
                    "{replacement}"
                );
                break;
            }
            assert_eq!(content["error"]["kind"], "busy", "{replacement}");
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cancelled wait held its permit until the original deadline");

    let reply = peer
        .request(
            "tools/call",
            json!({"name":"respond","arguments":{
                "interaction":pending["interactions"][0]["id"],
                "response":{"decision":"cancel"}
            }}),
        )
        .await;
    let mut reply_pending = true;
    for _ in 0..=waits.len() {
        let response = peer.receive().await;
        let result = &response["result"]["structuredContent"];
        if response["id"] == reply {
            assert!(reply_pending, "{response}");
            reply_pending = false;
            assert_eq!(result["interaction"], pending["interactions"][0]["id"]);
        } else {
            let position = waits
                .iter()
                .position(|id| response["id"] == *id)
                .unwrap_or_else(|| panic!("unexpected wait response: {response}"));
            waits.swap_remove(position);
            assert_eq!(result["condition_met"], true, "{response}");
        }
    }
    assert!(!reply_pending);
    assert!(waits.is_empty());
    assert_eq!(
        peer.tool("release_session", json!({"session":held["session"]}))
            .await,
        json!({"released":true})
    );
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(peer.output.next_line().await.unwrap().is_none());
}

#[tokio::test]
async fn release_run_reclaims_mcp_capacity_with_live_context_and_items() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;

    let mut latest = peer
        .tool("spawn", json!({"provider":"codex","prompt":"first"}))
        .await;
    let session = latest["session"].clone();
    for turn in 1..=64 {
        let finished = peer
            .tool("wait", json!({"runs":[latest["run"]],"timeout_ms":10000}))
            .await;
        assert_eq!(finished["condition_met"], true, "{finished}");
        assert_eq!(
            finished["runs"][0]["result"]["text"],
            format!("turn {turn}")
        );
        if turn < 64 {
            latest = peer
                .tool("follow_up", json!({"session":session,"prompt":"next"}))
                .await;
        }
    }
    let capacity = peer
        .call(
            "tools/call",
            json!({
                "name":"follow_up","arguments":{"session":session,"prompt":"next"}
            }),
        )
        .await;
    assert_eq!(capacity["isError"], true, "{capacity}");
    assert_eq!(capacity["structuredContent"]["error"]["kind"], "capacity");

    let first_page = peer
        .tool("read_items", json!({"session":session,"limit":1}))
        .await;
    let cursor = first_page["latest_cursor"].as_u64().unwrap();
    let retired = latest["run"].clone();
    assert_eq!(
        peer.tool("release_run", json!({"run":retired})).await,
        json!({"released":true})
    );
    let after_release = peer
        .tool("read_items", json!({"session":session,"after":cursor-16}))
        .await;
    assert_eq!(after_release["latest_cursor"], cursor);
    assert_eq!(after_release["closed"], false);
    assert!(
        after_release["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["kind"] == "run_finished" && item["run"] == retired })
    );
    for (name, arguments) in [
        ("inspect", json!({"run":retired})),
        ("wait", json!({"runs":[retired],"timeout_ms":0})),
    ] {
        let result = peer
            .call("tools/call", json!({"name":name,"arguments":arguments}))
            .await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["error"]["kind"], "unknown_run");
    }

    let follow = peer
        .tool("follow_up", json!({"session":session,"prompt":"next"}))
        .await;
    let done = peer
        .tool("wait", json!({"runs":[follow["run"]],"timeout_ms":10000}))
        .await;
    assert_eq!(done["runs"][0]["result"]["text"], "turn 65");
    let page = peer
        .tool("read_items", json!({"session":session,"after":cursor}))
        .await;
    assert!(page["latest_cursor"].as_u64().unwrap() > cursor);
    assert_eq!(page["closed"], false);
    peer.tool("release_session", json!({"session":session}))
        .await;
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(workspace.path().join("codex/exited").is_file());
}

#[tokio::test]
async fn stdio_releases_settled_workers_and_handles_eof_during_release() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let first = peer
        .tool("spawn", json!({"provider":"claude","prompt":"first"}))
        .await;
    let other = peer
        .tool("spawn", json!({"provider":"codex","prompt":"ask"}))
        .await;
    let done = peer
        .tool("wait", json!({"runs":[first["run"]],"timeout_ms":10000}))
        .await;
    assert_eq!(done["condition_met"], true, "{done}");
    let pending = peer.awaiting_input(&other["run"]).await;
    let release = peer
        .tool("release_session", json!({"session":first["session"]}))
        .await;
    assert_eq!(release, json!({"released":true}));
    assert!(workspace.path().join("claude/exited").is_file());
    for (name, arguments, kind) in [
        ("inspect", json!({"run":first["run"]}), "unknown_run"),
        (
            "read_items",
            json!({"session":first["session"]}),
            "unknown_session",
        ),
    ] {
        let result = peer
            .call("tools/call", json!({"name":name,"arguments":arguments}))
            .await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(
            result["structuredContent"]["error"]["kind"], kind,
            "{result}"
        );
    }

    peer.tool(
        "respond",
        json!({
            "interaction":pending["interactions"][0]["id"],
            "response":{"decision":"decline"}
        }),
    )
    .await;
    let done = peer
        .tool("wait", json!({"runs":[other["run"]],"timeout_ms":10000}))
        .await;
    assert_eq!(done["runs"][0]["result"]["text"], "permission denied");

    let follow = peer
        .tool(
            "follow_up",
            json!({"session":other["session"],"prompt":"second"}),
        )
        .await;
    let done = peer
        .tool("wait", json!({"runs":[follow["run"]],"timeout_ms":10000}))
        .await;
    assert_eq!(done["runs"][0]["result"]["text"], "turn 2");
    let fixture = workspace.path().join("codex");
    fs::write(fixture.join("hold-close"), "").unwrap();
    peer.request(
        "tools/call",
        json!({"name":"release_session","arguments":{"session":other["session"]}}),
    )
    .await;
    timeout(DEADLINE, async {
        while !fixture.join("close-waiting").is_file() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("release did not close provider stdin");
    drop(peer.input);
    fs::write(fixture.join("release-close"), "").unwrap();
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(fixture.join("exited").is_file());
}

async fn finished_by_polling(peer: &mut Peer, run: &Value) -> Value {
    timeout(DEADLINE, async {
        loop {
            let observation = peer
                .tool("wait", json!({"runs":[run],"timeout_ms":0}))
                .await;
            if observation["condition_met"] == true {
                return observation["runs"][0]["result"].clone();
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("run did not finish")
}

#[tokio::test]
async fn stalled_interrupt_does_not_block_sibling_approval_or_deadline() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let fixture = workspace.path().join("codex");
    fs::write(fixture.join("release-start"), "").unwrap();
    let codex = peer
        .tool("spawn", json!({"provider":"codex","prompt":"startup-ask"}))
        .await;
    let claude = peer
        .tool(
            "spawn",
            json!({"provider":"claude","prompt":"ask","access":"inherit"}),
        )
        .await;
    let codex_pending = peer.awaiting_input(&codex["run"]).await;
    let claude_pending = peer.awaiting_input(&claude["run"]).await;
    let waiting = peer
        .tool(
            "wait",
            json!({"runs":[codex["run"],claude["run"]],"timeout_ms":1}),
        )
        .await;
    assert_eq!(waiting["condition_met"], false);
    let interrupt = peer
        .request(
            "tools/call",
            json!({"name":"interrupt","arguments":{"run":codex["run"]}}),
        )
        .await;
    // The fixture withholds acknowledgement until its exact approval is answered.
    timeout(DEADLINE, async {
        let mut cursor = 0;
        loop {
            if peer
                .read_all(&codex["session"], &mut cursor)
                .await
                .iter()
                .any(|item| item["data"]["method"] == "fixture/interrupt-waiting")
            {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("fixture did not receive interrupt");

    let mut waits = Vec::new();
    for _ in 0..15 {
        waits.push(
            peer.request(
                "tools/call",
                json!({
                    "name":"wait","arguments":{"runs":[codex["run"]],"timeout_ms":10000}
                }),
            )
            .await,
        );
    }
    // An interrupt is itself a long request. Reserve space for responses even
    // when all observation slots are occupied.
    let busy = timeout(Duration::from_secs(3), peer.receive())
        .await
        .expect("stalled interrupt and waits consumed every request slot");
    let busy_id = busy["id"].as_u64().unwrap();
    waits.retain(|id| *id != busy_id);
    assert_eq!(waits.len(), 14, "{busy}");
    assert_eq!(
        busy["result"]["structuredContent"]["error"]["kind"], "busy",
        "{busy}"
    );

    peer.tool(
        "respond",
        json!({
            "interaction":claude_pending["interactions"][0]["id"],
            "response":{"behavior":"deny","message":"fixture denial"}
        }),
    )
    .await;
    let done = finished_by_polling(&mut peer, &claude["run"]).await;
    assert_eq!(done["text"], "permission denied");

    let held = peer
        .tool(
            "follow_up",
            json!({"session":claude["session"],"prompt":"hold","timeout_ms":500}),
        )
        .await;
    let expired = finished_by_polling(&mut peer, &held["run"]).await;
    assert_eq!(expired["status"], "timed_out", "{expired}");

    let release = peer
        .call(
            "tools/call",
            json!({
                "name":"release_session","arguments":{"session":claude["session"]}
            }),
        )
        .await;
    assert_eq!(
        release["structuredContent"]["error"]["kind"], "busy",
        "{release}"
    );

    let reply = peer
        .request(
            "tools/call",
            json!({
                "name":"respond","arguments":{
                    "interaction":codex_pending["interactions"][0]["id"],
                    "response":{"decision":"cancel"}
                }
            }),
        )
        .await;
    let mut ids = waits.clone();
    ids.extend([interrupt, reply]);
    for _ in 0..ids.len() {
        let response = peer.receive().await;
        let id = response["id"].as_u64().unwrap();
        let before = ids.len();
        ids.retain(|expected| *expected != id);
        assert_eq!(ids.len() + 1, before, "{response}");
        let result = &response["result"]["structuredContent"];
        if id == interrupt {
            assert_eq!(result["result"]["status"], "cancelled", "{response}");
        } else if id == reply {
            assert_eq!(
                result["interaction"], codex_pending["interactions"][0]["id"],
                "{response}"
            );
        } else {
            assert_eq!(result["condition_met"], true, "{response}");
        }
    }

    for worker in [claude, codex] {
        assert_eq!(
            peer.tool("release_session", json!({"session":worker["session"]}))
                .await,
            json!({"released":true})
        );
    }
    assert!(workspace.path().join("claude/exited").is_file());
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(fixture.join("exited").is_file());
}

#[tokio::test]
async fn broken_stdout_settles_a_worker_with_stdin_open() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let run = peer
        .tool("spawn", json!({"provider":"codex","prompt":"ask"}))
        .await;
    peer.awaiting_input(&run["run"]).await;

    drop(peer.output);
    // A sibling spawn can briefly retain a copy of the read end on Darwin.
    // Keep making the server write until it observes that all readers are gone.
    let status = timeout(DEADLINE, async {
        let mut probes = interval(Duration::from_millis(100));
        loop {
            tokio::select! {
                status = peer.child.wait() => break status.unwrap(),
                _ = probes.tick() => {
                    let ping = json!({"jsonrpc":"2.0","id":peer.next_id,"method":"ping"});
                    peer.next_id += 1;
                    if let Err(error) = peer.input.write_all(format!("{ping}\n").as_bytes()).await {
                        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
                        break peer.child.wait().await.unwrap();
                    }
                }
            }
        }
    })
    .await
    .expect("server did not stop after the stdout failure");
    assert_eq!(status.code(), Some(1));
    assert!(workspace.path().join("codex/exited").is_file());
}

#[tokio::test]
async fn profile_selection_freezes_native_options_across_follow_up() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let catalog = root.join("profiles.json");
    let profiles = json!({
        "schema_version": 1,
        "profiles": [
            {"name":"worker","provider":"claude","model":"fixture-claude","access":"inherit",
             "native_args":["--restricted","--strict-mcp-config","--tools","Read,Edit"]},
            {"name":"reviewer","provider":"codex","model":"fixture-codex","access":"inherit",
             "native_args":["-c","sandbox_mode=\"read-only\"","-c","approval_policy=\"never\""]}
        ]
    });
    fs::write(&catalog, profiles.to_string()).unwrap();
    let mut peer = Peer::start(root, Some(&catalog));
    let initialized = peer.initialize().await;
    let instructions = initialized["instructions"].as_str().unwrap();
    let resident_instructions = "Spawn a worker, then use its run and session references to inspect, wait, follow up, or read items. Release completed runs to free their slots while keeping the session. Use inspect to find pending interactions and respond with an explicit provider-native decision. Release idle sessions after collecting their results and items.";
    assert_eq!(instructions, resident_instructions);
    let listed = peer.call("tools/list", json!({})).await;
    let spawn = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "spawn")
        .unwrap();
    let schema = &spawn["inputSchema"];
    assert_eq!(schema["required"], json!(["prompt", "profile"]));
    assert_eq!(
        schema["properties"]["profile"]["enum"],
        json!(["reviewer", "worker"])
    );
    assert!(schema["properties"].get("provider").is_none());
    assert!(schema["properties"].get("access").is_none());
    assert_eq!(tool_names(&listed), RESIDENT_TOOLS);
    // Skills are static resources. Catalog mode still exposes no session templates.
    assert!(initialized["capabilities"]["resources"].is_object());
    let templates = peer.call("resources/templates/list", json!({})).await;
    assert_eq!(templates["resourceTemplates"], json!([]));

    for (name, arguments) in [
        (
            "run",
            json!({"provider":"claude","prompt":"No catalog profile."}),
        ),
        ("session_show", json!({"id":"aaaa"})),
    ] {
        let id = peer
            .request("tools/call", json!({"name":name,"arguments":arguments}))
            .await;
        let response = peer.receive().await;
        assert_eq!(response["id"], id, "{response}");
        assert_eq!(
            response["error"]["message"],
            format!("Unknown tool: {name}")
        );
    }

    // Invalid selectors cannot spawn a process, even when a provider is valid.
    for arguments in [
        json!({"profile":"../worker","prompt":"first"}),
        json!({"provider":"claude","prompt":"first"}),
        json!({"provider":"claude","profile":"worker","prompt":"first"}),
        json!({"profile":"worker","access":"read","prompt":"first"}),
        json!({"prompt":"first"}),
    ] {
        let result = peer
            .call("tools/call", json!({"name":"spawn","arguments":arguments}))
            .await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(
            result["structuredContent"]["error"]["kind"],
            "invalid_input"
        );
    }
    for provider in ["claude", "codex"] {
        assert!(!root.join(provider).join("argv").exists());
    }
    // The catalog belongs to the server for this connection and is loaded once.
    fs::write(&catalog, "changed after initialization").unwrap();
    for (profile, provider, arguments) in [
        (
            "worker",
            "claude",
            &[
                "--restricted",
                "--strict-mcp-config",
                "--tools",
                "Read,Edit",
            ][..],
        ),
        (
            "reviewer",
            "codex",
            &[
                "-c",
                "sandbox_mode=\"read-only\"",
                "-c",
                "approval_policy=\"never\"",
            ][..],
        ),
    ] {
        let started = peer
            .tool("spawn", json!({"profile":profile,"prompt":"first"}))
            .await;
        assert_eq!(started["provider"], provider);
        assert_eq!(started["access"], "inherit");
        let first = peer
            .tool("wait", json!({"runs":[started["run"]],"timeout_ms":10000}))
            .await;
        assert_eq!(first["runs"][0]["result"]["text"], "turn 1");
        assert_eq!(
            first["runs"][0]["saved_session"]["worker"]["native_args"],
            json!(arguments)
        );
        let argv_path = root.join(provider).join("argv");
        let argv = fs::read_to_string(&argv_path).unwrap();
        let tokens: Vec<_> = argv.split_terminator('\0').collect();
        assert!(
            tokens
                .windows(arguments.len())
                .any(|window| window == arguments),
            "{tokens:?}"
        );

        let followed = peer
            .tool(
                "follow_up",
                json!({"session":started["session"],"prompt":"follow up"}),
            )
            .await;
        let second = peer
            .tool("wait", json!({"runs":[followed["run"]],"timeout_ms":10000}))
            .await;
        assert_ne!(followed["run"], started["run"]);
        assert_eq!(followed["session"], started["session"]);
        assert_eq!(
            second["runs"][0]["result"]["session_id"],
            first["runs"][0]["result"]["session_id"]
        );
        assert_eq!(
            second["runs"][0]["saved_session"]["worker"]["native_args"],
            json!(arguments)
        );
        assert_eq!(fs::read_to_string(argv_path).unwrap(), argv);
    }
    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn invalid_catalog_is_rejected_before_mcp_startup() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("profiles.json");
    let worker = json!({"name":"worker","provider":"claude"});
    for (profiles, expected) in [
        (json!([]), "at least one profile"),
        (json!([worker, worker]), "duplicate profile"),
        (
            json!([{"name":"../worker","provider":"claude"}]),
            "profile names",
        ),
        (
            json!([{"name":"worker","provider":"claude","binary":"/bin/sh"}]),
            "unknown field",
        ),
        (
            json!([{"name":"worker","provider":"claude","native_args":["--resume","other"]}]),
            "unsupported by resident",
        ),
        (
            json!([{"name":"worker","provider":"claude","access":"inherit","native_args":["--restricted=false"]}]),
            "does not take a value",
        ),
        (
            json!([{"name":"reviewer","provider":"codex","access":"inherit","native_args":["-c","sandbox_mode=\"invalid\""]}]),
            "invalid value",
        ),
        (
            json!([{"name":"worker","provider":"claude","access":"read","native_args":["--permission-mode","bypassPermissions"]}]),
            "invalid profile \"worker\": native option --permission-mode conflicts with --access. Set access: inherit to keep native arguments",
        ),
        (
            json!([{"name":"reviewer","provider":"codex","native_args":["-csandbox_mode=\"danger-full-access\""]}]),
            "invalid profile \"reviewer\": native -c configuration key sandbox_mode conflicts with --access. Set access: inherit to keep native arguments",
        ),
        (
            json!([{"name":"editor","provider":"codex","access":"edit","native_args":["--config=approval_policy=\"on-request\""]}]),
            "invalid profile \"editor\": native --config configuration key approval_policy conflicts with --access. Set access: inherit to keep native arguments",
        ),
    ] {
        fs::write(
            &catalog,
            json!({"schema_version":1,"profiles":profiles}).to_string(),
        )
        .unwrap();
        let output = timeout(
            DEADLINE,
            due_command(root.path())
                .arg("mcp")
                .arg("--profiles")
                .arg(&catalog)
                .current_dir(root.path())
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(expected), "{stderr}");
    }
}

#[tokio::test]
async fn stdio_releases_an_abnormally_exited_worker_and_reports_its_diagnostic() {
    let workspace = tempfile::tempdir().unwrap();
    let mut peer = Peer::start(workspace.path(), None);
    peer.initialize().await;
    let crashed = peer
        .tool(
            "spawn",
            json!({"provider":"codex","prompt":"native-exit-error"}),
        )
        .await;
    let sibling = peer
        .tool("spawn", json!({"provider":"claude","prompt":"first"}))
        .await;
    let done = peer
        .tool(
            "wait",
            json!({"runs":[crashed["run"],sibling["run"]],"timeout_ms":10000}),
        )
        .await;
    assert_eq!(done["condition_met"], true, "{done}");
    assert_eq!(done["runs"][0]["result"]["status"], "failed");
    assert_eq!(done["runs"][1]["result"]["status"], "succeeded");

    let release = peer
        .tool("release_session", json!({"session":crashed["session"]}))
        .await;
    assert_eq!(release["released"], true);
    assert!(
        release["exit_error"]
            .as_str()
            .is_some_and(|error| error.contains("exit code 17")),
        "{release}"
    );
    let stale = peer
        .call(
            "tools/call",
            json!({"name":"inspect","arguments":{"run":crashed["run"]}}),
        )
        .await;
    assert_eq!(stale["structuredContent"]["error"]["kind"], "unknown_run");
    let follow = peer
        .tool(
            "follow_up",
            json!({"session":sibling["session"],"prompt":"second"}),
        )
        .await;
    let done = peer
        .tool("wait", json!({"runs":[follow["run"]],"timeout_ms":10000}))
        .await;
    assert_eq!(done["runs"][0]["result"]["text"], "turn 2");

    drop(peer.input);
    assert!(
        timeout(DEADLINE, peer.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(peer.output.next_line().await.unwrap().is_none());
}
