#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const ID: &str = "deadbeef-0000-0000-0000-000000000000";
const WAIT: Duration = Duration::from_secs(12);

struct Fixture {
    _root: tempfile::TempDir,
    cwd: PathBuf,
    path: String,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let cwd = root_path.join("workspace");
        let bin = root_path.join("bin");
        fs::create_dir(&cwd).unwrap();
        fs::create_dir(&bin).unwrap();
        for provider in ["claude", "codex"] {
            fs::create_dir(root_path.join(provider)).unwrap();
            let fixture = include_str!("../../due-core/tests/fixtures/session-agent.sh").replace(
                r#"*) finish completed "turn $count" ;;"#,
                r#"*)
      if [ -f "$DUE_SESSION_FIXTURE_DIR/review-reply" ]; then
        IFS= read -r reply < "$DUE_SESSION_FIXTURE_DIR/review-reply"
        finish completed "$reply"
      elif [ ! -f "$DUE_SESSION_FIXTURE_DIR/hold-turn" ]; then
        finish completed '[{\"severity\":\"high\",\"title\":\"Finding '"$count"'\",\"detail\":\"Reviewer detail\",\"evidence\":\"fixture.rs:1\",\"fingerprint\":\"fixture-'"$count"'\"}]'
      fi
      ;;"#,
            );
            let prefix = format!(
                "#!/bin/bash\nexport DUE_SESSION_FIXTURE_DIR=\"${{0%/*}}/../{provider}\"\nprintf '%s' \"${{DUE_WORKER_DEPTH:-0}}\" > \"$DUE_SESSION_FIXTURE_DIR/depth\"\n"
            );
            executable(&bin.join(provider), &(prefix + &fixture));
        }
        executable(
            &bin.join("git"),
            r#"#!/bin/sh
case " $* " in
    *" diff "*) exec /bin/cat "$PWD/tracked-diff" ;;
    *) exit 1 ;;
esac
"#,
        );
        Self {
            _root: root,
            cwd,
            path: format!("{}:/usr/bin:/bin", bin.display()),
        }
    }

    fn root(&self) -> &Path {
        self.cwd.parent().unwrap()
    }

    fn command(&self, action: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_seguimi"));
        command
            .arg(action)
            .env_clear()
            .current_dir(self.root())
            .env("PATH", &self.path)
            .env("HOME", self.root().join("home"))
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("XDG_STATE_HOME", self.root().join("xdg-state"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_CACHE_HOME", self.root().join("cache"))
            .env("XDG_RUNTIME_DIR", self.root().join("runtime"))
            .env("SEGUIMI_STATE_DIR", self.root().join("state"))
            .env("SEGUIMI_CONFIG", self.root().join("seguimi.toml"))
            .env("TMPDIR", self.root())
            .env(
                "DUE_TEST_MANAGED_SETTINGS",
                self.root().join("managed-settings.json"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0);
        command
    }

    fn transcript(&self, provider: &str) -> PathBuf {
        let path = match provider {
            "claude" => self
                .root()
                .join("home/.claude/projects/test")
                .join(format!("{ID}.jsonl")),
            "codex" => self
                .root()
                .join("home/.codex/sessions/2026/12/02")
                .join(format!("rollout-2026-12-02T10-00-00-{ID}.jsonl")),
            _ => unreachable!(),
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            let metadata = if provider == "codex" {
                format!(
                    "{}\n",
                    json!({"type":"session_meta","payload":{"cwd": self.cwd}})
                )
            } else {
                String::new()
            };
            fs::write(&path, metadata).unwrap();
        }
        path
    }

    fn payload(&self, provider: &str, event: &str) -> Value {
        json!({
            "session_id": ID,
            "transcript_path": self.transcript(provider),
            "cwd": self.cwd,
            "hook_event_name": event,
            "source": "startup",
            "permission_mode": "default",
        })
    }

    fn hook(&self, provider: &str, event: &str) -> Option<Value> {
        self.hook_input(&self.payload(provider, event).to_string(), |_| {})
    }

    fn hook_input(&self, payload: &str, config: impl FnOnce(&mut Command)) -> Option<Value> {
        let mut command = self.command("hook");
        config(&mut command);
        let mut child = start_hook(&mut command, payload);
        read_hook(&mut child)
    }

    fn state_file(&self, id: &str) -> PathBuf {
        self.root()
            .join("state/followers")
            .join(format!("{id}.json"))
    }

    fn state(&self, id: &str) -> Value {
        serde_json::from_slice(&fs::read(self.state_file(id)).unwrap()).unwrap()
    }

    fn seed(&self, mode: &str, findings: usize) {
        let file = self.state_file(ID);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let findings: Vec<_> = (1..=findings)
            .map(|i| {
                json!({
                    "severity": "high",
                    "title": format!("Marker {i:02}"),
                    "detail": "detail",
                    "evidence": "evidence",
                    "fingerprint": format!("mark-{i:02}"),
                    "disposition": "open",
                    "delivered": false,
                    "offered": false,
                    "blocked": false,
                })
            })
            .collect();
        fs::write(file, json!({
            "id": ID,
            "target": {"id": ID, "provider": "claude", "transcript_path": self.transcript("claude"), "cwd": self.cwd},
            "reviewer": {"provider": "codex", "native_args": [], "ephemeral": true},
            "settings": {"delivery": mode, "notes_per_delivery": 1},
            "paused": false,
            "cursor": 0,
            "findings": findings,
        }).to_string()).unwrap();
    }

    fn registered(&self) -> Vec<Value> {
        let Ok(entries) = fs::read_dir(self.root().join("state/hosts")) else {
            return Vec::new();
        };
        entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .map(|path| serde_json::from_slice(&fs::read(path).unwrap()).unwrap())
            .collect()
    }

    fn provider_log(&self, provider: &str) -> Vec<Value> {
        fs::read_to_string(self.root().join(provider).join("input.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn assert_stopped(&self, provider: &str) {
        let dir = self.root().join(provider);
        assert!(dir.join("exited").is_file(), "{provider} did not exit");
        assert!(!process_alive(provider_pid(&dir).unwrap()));
    }

    fn assert_no_provider(&self) {
        for provider in ["claude", "codex"] {
            assert!(!self.root().join(provider).join("pid").exists());
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The MCP child normally closes both providers through Engine shutdown.
        // A provider PID also gives the test a fallback after a failed shutdown.
        for provider in ["claude", "codex"] {
            if let Some(pid) = provider_pid(&self.root().join(provider))
                && process_alive(pid)
            {
                // SAFETY: the executable in this fixture wrote its own PID.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                let deadline = Instant::now() + Duration::from_secs(2);
                while process_alive(pid) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
}

fn provider_pid(directory: &Path) -> Option<i32> {
    fs::read_to_string(directory.join("pid"))
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 1)
}

fn process_alive(pid: i32) -> bool {
    // SAFETY: signal zero only checks whether a process exists.
    (unsafe { libc::kill(pid, 0) }) == 0
}

fn executable(path: &Path, source: &str) {
    fs::write(path, source).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct OwnedChild(Child);

impl OwnedChild {
    fn wait(&mut self, duration: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + duration;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if self.wait(WAIT).is_none() {
            // SAFETY: this PID is the group leader of the child we started.
            unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }
}

fn start_hook(command: &mut Command, payload: &str) -> OwnedChild {
    let mut child = OwnedChild(command.spawn().unwrap());
    child
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child
}

fn read_hook(child: &mut OwnedChild) -> Option<Value> {
    assert!(child.wait(WAIT).expect("hook timed out").success());
    let mut output = String::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    (!output.is_empty()).then(|| serde_json::from_str(&output).unwrap())
}

fn added_context(output: &Value) -> &str {
    output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
}

#[test]
fn hook_registers_and_removes_both_hosts_and_ignores_invalid_or_reviewer_input() {
    let fixture = Fixture::new();
    for provider in ["claude", "codex"] {
        let body = fixture.payload(provider, "SessionStart").to_string();
        assert!(
            fixture
                .hook_input(&body, |command| {
                    command.args(["--provider", provider]);
                })
                .is_none()
        );
        let entries = fixture.registered();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["provider"], provider);
        assert_eq!(entries[0]["id"], ID);
        assert_eq!(entries[0]["cwd"], json!(fixture.cwd));
        assert!(fixture.hook(provider, "SessionEnd").is_none());
        assert!(fixture.registered().is_empty());
    }
    let body = fixture.payload("claude", "SessionStart").to_string();
    for (name, value) in [
        ("DUE_WORKER_DEPTH", "1"),
        ("SEGUIMI_REVIEWER", ""),
        ("SEGUIMI_HOOKS_ENABLED", "false"),
    ] {
        assert!(
            fixture
                .hook_input(&body, |command| {
                    command.env(name, value);
                })
                .is_none()
        );
        assert!(fixture.registered().is_empty());
    }
    assert!(fixture.hook_input("invalid json", |_| {}).is_none());
    assert!(
        fixture
            .hook_input(&"x".repeat(1024 * 1024 + 1), |_| {})
            .is_none()
    );
    assert!(fixture.registered().is_empty());
    fixture.assert_no_provider();
}

#[test]
fn hook_push_offer_quiet_and_blocks_a_finding_once() {
    let fixture = Fixture::new();
    fixture.seed("push", 2);
    assert!(fixture.hook("codex", "UserPromptSubmit").is_none());
    let first = fixture.hook("claude", "UserPromptSubmit").unwrap();
    assert_eq!(
        first["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    assert!(added_context(&first).starts_with("[seguimi] high: Marker 01"));
    assert_eq!(
        added_context(&first),
        format!("[seguimi] high: Marker 01 (seguimi://findings/{ID}-1)")
    );
    assert_eq!(fixture.state(ID)["findings"][0]["status"], "delivered");
    let second = fixture.hook("claude", "PostToolUse").unwrap();
    assert_eq!(second["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    assert!(added_context(&second).contains("Marker 02"));
    assert!(fixture.hook("claude", "PostToolUse").is_none());

    let mut reasons = Vec::new();
    for _ in 0..2 {
        let stop = fixture.hook("claude", "Stop").unwrap();
        assert_eq!(stop["decision"], "block");
        reasons.push(stop["reason"].as_str().unwrap().to_owned());
    }
    assert_ne!(reasons[0], reasons[1]);
    assert!(
        reasons
            .iter()
            .all(|reason| reason.contains("\ndetail") && reason.contains("seguimi://findings/"))
    );
    assert!(fixture.hook("claude", "Stop").is_none());
    assert_eq!(fixture.state(ID)["findings"][0]["blocked"], true);

    fixture.seed("offer", 2);
    let offer = fixture.hook("claude", "PostToolUse").unwrap();
    assert!(added_context(&offer).contains("[seguimi] 2 new finding(s). Call updates"));
    assert_eq!(added_context(&offer).lines().count(), 1);
    assert!(fixture.hook("claude", "UserPromptSubmit").is_none());
    assert!(fixture.hook("claude", "Stop").is_none());
    assert_eq!(fixture.state(ID)["findings"][0]["offered"], true);
    assert_eq!(fixture.state(ID)["findings"][0]["delivered"], false);

    fixture.seed("quiet", 1);
    for event in ["PostToolUse", "UserPromptSubmit", "Stop"] {
        assert!(fixture.hook("claude", event).is_none());
    }
    fixture.assert_no_provider();
}

#[test]
fn concurrent_hooks_update_the_atomic_log_without_duplicate_or_lost_delivery() {
    let fixture = Fixture::new();
    const FINDINGS: usize = 20;
    fixture.seed("push", FINDINGS);
    let payload = fixture.payload("claude", "PostToolUse").to_string();
    let mut children: Vec<_> = (0..FINDINGS)
        .map(|_| start_hook(&mut fixture.command("hook"), &payload))
        .collect();
    let mut seen = std::collections::HashSet::new();
    for child in &mut children {
        // Readers can open the log while other hook processes are replacing it.
        assert_eq!(
            fixture.state(ID)["findings"].as_array().unwrap().len(),
            FINDINGS
        );
        if let Some(output) = read_hook(child) {
            assert!(seen.insert(added_context(&output).to_owned()));
        }
    }
    while let Some(output) = fixture.hook("claude", "PostToolUse") {
        assert!(seen.insert(added_context(&output).to_owned()));
    }
    assert_eq!(seen.len(), FINDINGS);
    assert!(
        fixture.state(ID)["findings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|record| record["status"] == "delivered")
    );
}

struct Peer {
    child: OwnedChild,
    output: Receiver<Value>,
    reader: Option<JoinHandle<()>>,
    next_id: u64,
    notifications: Vec<Value>,
}

impl Peer {
    fn start(fixture: &Fixture, configure: impl FnOnce(&mut Command)) -> Self {
        let mut command = fixture.command("mcp");
        configure(&mut command);
        let mut child = OwnedChild(command.spawn().unwrap());
        let stdout = child.0.stdout.take().unwrap();
        let (send, output) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if send.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut peer = Self {
            child,
            output,
            reader: Some(reader),
            next_id: 1,
            notifications: Vec::new(),
        };
        let result = peer.call(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"seguimi-test","version":"0.1"},
            }),
        );
        assert_eq!(result["serverInfo"]["name"], "seguimi");
        assert_eq!(result["capabilities"]["resources"]["subscribe"], true);
        peer.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        peer
    }

    fn send(&mut self, request: Value) {
        writeln!(self.child.0.stdin.as_mut().unwrap(), "{request}").unwrap();
    }

    fn call_raw(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let deadline = Instant::now() + WAIT;
        loop {
            let reply = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("MCP reply");
            if !reply["method"].is_null() {
                self.notifications.push(reply);
                continue;
            }
            assert_eq!(reply["id"], id, "{reply}");
            return reply;
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let reply = self.call_raw(method, params);
        assert!(reply["error"].is_null(), "{reply}");
        reply["result"].clone()
    }

    fn resource(&mut self, uri: &str) -> Value {
        let result = self.call("resources/read", json!({"uri":uri}));
        let document = &result["contents"][0];
        assert_eq!(document["uri"], uri);
        assert_eq!(document["mimeType"], "application/json");
        serde_json::from_str(document["text"].as_str().unwrap()).unwrap()
    }

    fn resource_updated(&mut self, uri: &str, timeout: Duration) -> bool {
        let matches = |frame: &Value| {
            frame["method"] == "notifications/resources/updated" && frame["params"]["uri"] == uri
        };
        if let Some(position) = self.notifications.iter().position(matches) {
            self.notifications.remove(position);
            return true;
        }
        let deadline = Instant::now() + timeout;
        while let Ok(reply) = self
            .output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if matches(&reply) {
                return true;
            }
            self.notifications.push(reply);
        }
        false
    }

    fn tool_reply(&mut self, name: &str, args: Value) -> Value {
        self.call("tools/call", json!({"name": name, "arguments": args}))
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let result = self.tool_reply(name, args);
        assert_ne!(result["isError"], true, "{name}: {result}");
        result["structuredContent"].clone()
    }

    fn follow(&mut self, args: Value) -> String {
        self.tool("follow", args)["id"].as_str().unwrap().to_owned()
    }

    fn follower(&mut self, id: &str) -> Value {
        self.tool("followers", json!({}))["followers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|follower| follower["id"] == id)
            .unwrap()
            .clone()
    }

    fn wait_reviews(&mut self, id: &str, count: usize) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let follower = self.follower(id);
            assert!(follower["error"].is_null(), "{follower}");
            assert!(follower["last_review"]["error"].is_null(), "{follower}");
            if follower["findings"]["total"] == count {
                return follower;
            }
            assert!(
                Instant::now() < deadline,
                "expected {count} findings: {follower}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn close(&mut self) -> Option<ExitStatus> {
        drop(self.child.0.stdin.take());
        let exit = self.child.wait(WAIT);
        if exit.is_some()
            && let Some(reader) = self.reader.take()
        {
            reader.join().unwrap();
        }
        exit
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        drop(self.child.0.stdin.take());
        if self.child.wait(WAIT).is_none() {
            // SAFETY: this PID is the group leader of the child we started.
            unsafe { libc::kill(-(self.child.0.id() as i32), libc::SIGKILL) };
            let _ = self.child.0.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn append(path: &Path, records: &[Value]) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        writeln!(&mut file, "{record}").unwrap();
    }
}

fn claude_prompt(cwd: &Path, text: &str) -> Value {
    json!({"type":"user", "cwd":cwd, "message":{"content":text}})
}

fn claude_end(id: &str) -> Value {
    json!({"type":"assistant","message":{"id":id,"stop_reason":"end_turn","content":[{"type":"text","text":"Completed."}]}})
}

fn requests(log: &[Value], method: &str) -> usize {
    log.iter().filter(|frame| frame["method"] == method).count()
}

#[test]
fn stdio_current_session_registration_and_delayed_auto_follow() {
    let fixture = Fixture::new();
    let mut peer = Peer::start(&fixture, |command| {
        command
            .env("SEGUIMI_REVIEWER_PROVIDER", "codex")
            .env("SEGUIMI_DELIVERY", "quiet");
    });
    let missing = peer.tool_reply("follow", json!({}));
    assert_eq!(missing["isError"], true);
    assert!(missing.to_string().contains("Pass the session ID"));
    let tools = peer.call("tools/list", json!({}));
    let tools = tools["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    assert!(tools.iter().any(|tool| tool["name"] == "finding"));
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "ack" || tool["name"] == "dismiss")
    );
    assert!(fixture.hook("codex", "SessionStart").is_none());
    let id = peer.follow(json!({}));
    assert_eq!(peer.follower(&id)["target"]["id"], ID);
    assert_eq!(peer.follower(&id)["reviewer"]["provider"], "codex");
    assert_eq!(peer.follower(&id)["settings"]["delivery"], "quiet");
    assert!(peer.close().unwrap().success());

    // A fresh MCP process can still read the saved follower for this host.
    let mut restarted = Peer::start(&fixture, |_| {});
    assert_eq!(restarted.follower(&id)["active"], false);
    assert!(restarted.tool("unfollow", json!({"id": id}))["removed"] == true);
    assert!(fixture.hook("codex", "SessionEnd").is_none());
    assert!(restarted.close().unwrap().success());

    let mut auto = Peer::start(&fixture, |command| {
        command.env("SEGUIMI_AUTO_FOLLOW", "true");
    });
    assert!(fixture.hook("codex", "SessionStart").is_none());
    let deadline = Instant::now() + WAIT;
    let id = loop {
        let followers = auto.tool("followers", json!({}));
        if let Some(entry) = followers["followers"].get(0) {
            assert_eq!(entry["target"]["id"], ID);
            assert_eq!(entry["active"], true);
            break entry["id"].as_str().unwrap().to_owned();
        }
        assert!(Instant::now() < deadline, "auto-follow did not attach");
        thread::sleep(Duration::from_millis(50));
    };

    let transcript = fixture.transcript("codex");
    append(
        &transcript,
        &[
            json!({"type":"event_msg","payload":{"type":"task_started"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Review the fake feature."}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Fake feature."}}),
        ],
    );
    assert_eq!(
        auto.wait_reviews(&id, 1)["last_review"]["reviewer_session"],
        "native-claude"
    );
    let dir = fixture.root().join("claude");
    assert!(
        fs::read_to_string(dir.join("argv"))
            .unwrap()
            .split('\0')
            .any(|flag| flag == "--strict-mcp-config")
    );
    assert_eq!(fs::read_to_string(dir.join("depth")).unwrap(), "1");
    assert!(auto.close().unwrap().success());
    fixture.assert_stopped("claude");
}

#[test]
fn stdio_reviews_follow_up_on_one_worker_and_leave_findings_for_tools() {
    let fixture = Fixture::new();
    let path = fixture.transcript("claude");
    append(
        &path,
        &[
            claude_prompt(&fixture.cwd, "Baseline prompt"),
            claude_end("baseline"),
        ],
    );
    let profile = fixture.root().join("review.json");
    fs::write(profile, r#"{"schema_version":1,"provider":"codex","model":"fixture-model","native_args":["-c","approval_policy=\"never\""]}"#).unwrap();
    fs::write(
        fixture.root().join("seguimi.toml"),
        "[profiles]\nreview = 'review.json'\n",
    )
    .unwrap();
    fs::write(fixture.cwd.join("tracked-diff"), "+fixture first diff").unwrap();
    let mut peer = Peer::start(&fixture, |_| {});
    let id = peer.follow(json!({
        "session": ID, "provider":"claude", "profile":"review",
        "interval_seconds":0, "tool_calls":0, "focus":"error handling"
    }));
    append(
        &path,
        &[
            claude_prompt(&fixture.cwd, "First new ask"),
            claude_end("first"),
        ],
    );
    let first = peer.wait_reviews(&id, 1);
    assert_eq!(first["last_review"]["reason"], "turn_end");
    assert_eq!(first["last_review"]["reviewer_session"], "native-codex");
    assert_eq!(first["reviewer"]["profile"], "review");
    assert_eq!(
        first["last_review"]["provenance"]["requested"]["model"],
        "fixture-model"
    );

    let offer = peer.tool("configure", json!({"id":id,"delivery":"offer"}));
    assert_eq!(offer["settings"]["delivery"], "offer");
    assert!(
        added_context(&fixture.hook("claude", "PostToolUse").unwrap()).contains("1 new finding")
    );

    append(
        &path,
        &[
            claude_prompt(&fixture.cwd, "Second ask"),
            claude_end("second"),
        ],
    );
    peer.wait_reviews(&id, 2);
    thread::sleep(Duration::from_millis(700));
    let log = fixture.provider_log("codex");
    assert_eq!(requests(&log, "thread/start"), 1);
    assert_eq!(requests(&log, "turn/start"), 2);
    let turn: Vec<_> = log
        .iter()
        .filter(|value| value["method"] == "turn/start")
        .collect();
    for turn in &turn {
        assert_eq!(turn["params"]["threadId"], "native-codex");
    }
    let first_prompt = turn[0]["params"]["input"][0]["text"].as_str().unwrap();
    assert!(first_prompt.contains("First new ask"));
    assert!(first_prompt.contains("error handling"));
    assert!(first_prompt.contains("+fixture first diff"));
    assert!(!turn[1].to_string().contains("+fixture first diff"));

    let tool = json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","name":"Read","input":{"password":"fixture-secret","path":"fixture.rs"}}]}});
    append(&path, &[claude_prompt(&fixture.cwd, "Third ask"), tool]);
    assert_eq!(peer.tool("review_now", json!({"id":id}))["queued"], true);
    assert_eq!(peer.wait_reviews(&id, 3)["last_review"]["reason"], "manual");
    let log = fixture.provider_log("codex");
    let turn = log
        .iter()
        .rev()
        .find(|value| value["method"] == "turn/start")
        .unwrap()
        .to_string();
    assert!(turn.contains("Third ask"));
    assert!(turn.contains("fixture.rs"));
    assert!(turn.contains("[redacted:"));
    assert!(!turn.contains("fixture-secret"));

    assert_eq!(peer.tool("pause", json!({"id":id}))["paused"], true);
    append(&path, &[claude_end("third")]);
    thread::sleep(Duration::from_millis(700));
    assert_eq!(requests(&fixture.provider_log("codex"), "turn/start"), 3);
    assert_eq!(peer.follower(&id)["state"], "paused");
    assert_eq!(peer.tool("resume", json!({"id":id}))["paused"], false);
    peer.wait_reviews(&id, 4);

    let page = peer.tool("updates", json!({"id":id,"after":0,"limit":1}));
    assert_eq!(page["cursor"], 1);
    assert_eq!(page["updates"][0]["status"], "new");
    assert_eq!(page["updates"][0]["finding"]["fingerprint"], "fixture-1");
    assert_eq!(
        peer.tool("finding", json!({"id":format!("{id}-1"),"action":"ack"}))["status"],
        "acked"
    );
    assert_eq!(
        peer.tool(
            "finding",
            json!({"id":format!("{id}-2"),"action":"dismiss"})
        )["status"],
        "dismissed"
    );
    let history = peer.tool("updates", json!({"id":id,"after":0}));
    assert_eq!(history["updates"][0]["status"], "seen");
    assert_eq!(history["updates"][0]["finding"]["status"], "acked");
    assert_eq!(history["updates"][1]["status"], "new");
    assert_eq!(history["cursor"], 4);
    assert_eq!(peer.tool("updates", json!({"id":id}))["updates"], json!([]));

    peer.tool("unfollow", json!({"id":id}));
    assert!(!fixture.state_file(&id).exists());
    assert_eq!(peer.tool("followers", json!({}))["followers"], json!([]));
    fixture.assert_stopped("codex");
    assert!(peer.close().unwrap().success());
}

#[test]
fn tool_and_interval_triggers_share_the_hourly_budget() {
    let fixture = Fixture::new();
    let path = fixture.transcript("claude");
    append(&path, &[claude_prompt(&fixture.cwd, "Baseline")]);
    let mut peer = Peer::start(&fixture, |_| {});
    let id = peer.follow(json!({
        "session": ID, "provider":"claude", "capture_diff":false,
        "turn_end":false, "interval_seconds":1, "tool_calls":1, "reviews_per_hour":2
    }));
    let tool = json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","name":"Edit","input":{"path":"fixture.rs"}}]}});
    append(&path, std::slice::from_ref(&tool));
    assert_eq!(
        peer.wait_reviews(&id, 1)["last_review"]["reason"],
        "tool_calls"
    );
    append(
        &path,
        &[claude_prompt(&fixture.cwd, "Interval-triggered work")],
    );
    assert_eq!(
        peer.wait_reviews(&id, 2)["last_review"]["reason"],
        "interval"
    );

    append(&path, &[tool]);
    peer.tool("review_now", json!({"id":id}));
    thread::sleep(Duration::from_millis(500));
    assert_eq!(requests(&fixture.provider_log("codex"), "turn/start"), 2);
    peer.tool("configure", json!({"id":id,"reviews_per_hour":3}));
    assert_eq!(peer.wait_reviews(&id, 3)["last_review"]["reason"], "manual");

    assert!(peer.close().unwrap().success());
    fixture.assert_stopped("codex");
}

#[test]
fn stdio_eof_interrupts_an_active_review_and_releases_its_worker() {
    let fixture = Fixture::new();
    let path = fixture.transcript("claude");
    fs::write(fixture.root().join("codex/hold-turn"), "").unwrap();
    let mut peer = Peer::start(&fixture, |_| {});
    let id = peer.follow(json!({"session":ID, "capture_diff":false}));
    append(
        &path,
        &[
            claude_prompt(&fixture.cwd, "First ask"),
            claude_end("first"),
        ],
    );
    let deadline = Instant::now() + WAIT;
    while requests(&fixture.provider_log("codex"), "turn/start") == 0 {
        assert!(Instant::now() < deadline, "review never reached the worker");
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(peer.follower(&id)["state"], "reviewing");
    append(
        &path,
        &[
            claude_prompt(&fixture.cwd, "Second ask"),
            claude_end("second"),
        ],
    );
    peer.tool("review_now", json!({"id":id}));
    thread::sleep(Duration::from_millis(500));
    assert_eq!(requests(&fixture.provider_log("codex"), "turn/start"), 1);

    assert!(peer.close().unwrap().success());
    fixture.assert_stopped("codex");
}

#[test]
fn stdio_resources_status_actions_and_review_recheck() {
    let fixture = Fixture::new();
    let transcript = fixture.transcript("claude");
    let mut peer = Peer::start(&fixture, |_| {});
    let empty = peer.call("resources/list", json!({}));
    assert_eq!(empty["resources"], json!([]));
    let response = peer.call("resources/templates/list", json!({}));
    let mut patterns: Vec<_> = response["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|template| template["uriTemplate"].as_str().unwrap())
        .collect();
    patterns.sort_unstable();
    assert_eq!(
        patterns,
        [
            "seguimi://findings/{id}",
            "seguimi://followers/{follower_id}",
            "seguimi://followers/{follower_id}/findings",
        ]
    );

    let follower = peer.follow(json!({"session": ID, "provider":"claude", "capture_diff":false}));
    let follower_uri = format!("seguimi://followers/{follower}");
    let index_uri = format!("{follower_uri}/findings");
    let finding = format!("{follower}-1");
    let uri = format!("seguimi://findings/{finding}");
    assert_eq!(peer.resource(&follower_uri)["state"], "idle");
    assert_eq!(peer.resource(&index_uri)["findings"], json!([]));
    assert_eq!(
        peer.call_raw("resources/subscribe", json!({"uri":uri}))["error"]["code"],
        -32602
    );
    peer.call("resources/subscribe", json!({"uri":index_uri}));

    let write_reply = |reply: Value| {
        let escaped = serde_json::to_string(&reply.to_string()).unwrap();
        fs::write(
            fixture.root().join("codex/review-reply"),
            format!("{}\n", &escaped[1..escaped.len() - 1]),
        )
        .unwrap();
    };
    write_reply(json!([{
        "severity":"high", "title":"Sample finding", "detail":"Actionable explanation",
        "evidence":[{"path":"example.rs","line":7},{"path":"other.rs"}], "fingerprint":"sample",
    }]));
    append(
        &transcript,
        &[
            claude_prompt(&fixture.cwd, "Review the change"),
            claude_end("one"),
        ],
    );
    assert!(peer.resource_updated(&index_uri, WAIT));
    let listed = peer.call("resources/list", json!({}));
    let mut uris: Vec<_> = listed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["uri"].as_str().unwrap())
        .collect();
    uris.sort_unstable();
    assert_eq!(uris, [follower_uri.as_str(), index_uri.as_str()]);
    assert_eq!(
        peer.resource(&index_uri)["findings"],
        json!([{
            "id":finding, "severity":"high", "status":"new", "title":"Sample finding", "uri":uri
        }])
    );
    assert_eq!(peer.resource(&follower_uri)["findings"]["total"], 1);
    let original = peer.resource(&uri);
    assert_eq!(original["id"], finding);
    assert_eq!(original["follower"], follower);
    assert_eq!(original["session"], json!({"provider":"claude", "id":ID}));
    assert_eq!(original["detail"], "Actionable explanation");
    assert_eq!(
        original["evidence"],
        json!([{"path":"example.rs","line":7},{"path":"other.rs"}])
    );
    assert_eq!(
        original["review"]["id"],
        peer.follower(&follower)["last_review"]["id"]
    );
    assert_eq!(
        original["review"]["provenance"]["cli"]["version"],
        "0.149.0"
    );
    assert_eq!(original["review"]["completed_at"], original["created_at"]);
    assert_eq!(original["updated_at"], original["created_at"]);
    assert_eq!(
        original["range"],
        json!({"start_byte":0,"end_byte":fs::metadata(&transcript).unwrap().len()})
    );
    assert_eq!(original["notes"], json!([]));
    assert_eq!(
        peer.tool("finding", json!({"id":finding,"action":"get"})),
        original
    );
    assert_eq!(peer.tool("updates", json!({"id":follower}))["cursor"], 1);
    peer.call("resources/subscribe", json!({"uri":uri}));

    let pushed = fixture.hook("claude", "PostToolUse").unwrap();
    assert_eq!(
        added_context(&pushed),
        format!("[seguimi] high: Sample finding ({uri})")
    );
    assert!(peer.resource_updated(&uri, WAIT));
    assert_eq!(peer.resource(&uri)["status"], "delivered");

    for (action, status) in [
        ("ack", "acked"),
        ("dismiss", "dismissed"),
        ("reopen", "new"),
        ("resolve", "resolved"),
    ] {
        let result = peer.tool("finding", json!({"id":finding,"action":action}));
        assert_eq!(result["status"], status);
        assert!(peer.resource_updated(&uri, WAIT));
    }
    assert_eq!(
        peer.tool_reply("finding", json!({"id":finding,"action":"note"}))["isError"],
        true
    );
    let noted = peer.tool(
        "finding",
        json!({"id":finding,"action":"note","text":"Fix is ready for recheck."}),
    );
    assert_eq!(noted["status"], "resolved");
    assert_eq!(noted["notes"][0]["text"], "Fix is ready for recheck.");
    assert!(peer.resource_updated(&uri, WAIT));
    assert_eq!(peer.tool("updates", json!({"id":follower}))["cursor"], 2);

    write_reply(
        json!({"findings":[], "rechecks":[{"id":finding,"verdict":"still_open","detail":"The error is still ignored."}]}),
    );
    peer.tool("review_now", json!({"id":follower}));
    assert!(peer.resource_updated(&uri, WAIT));
    let log = fixture.provider_log("codex");
    let prompt = log
        .iter()
        .rev()
        .find(|frame| frame["method"] == "turn/start")
        .unwrap()
        .to_string();
    assert!(
        prompt.contains("Resolved findings to recheck")
            && prompt.contains(&finding)
            && prompt.contains("Sample finding")
    );
    let reopened = peer.resource(&uri);
    assert_eq!(reopened["status"], "new");
    assert!(
        reopened["notes"][1]["text"]
            .as_str()
            .unwrap()
            .contains("The error is still ignored.")
    );
    assert_eq!(reopened["review"], original["review"]);
    let updates = peer.tool("updates", json!({"id":follower}));
    assert_eq!(updates["cursor"], 3);
    assert_eq!(updates["updates"][0]["finding"]["id"], finding);
    assert_eq!(updates["updates"][0]["status"], "new");

    peer.call("resources/unsubscribe", json!({"uri":uri}));
    let redelivered = fixture.hook("claude", "PostToolUse").unwrap();
    assert_eq!(added_context(&redelivered), added_context(&pushed));
    assert!(!peer.resource_updated(&uri, Duration::from_millis(450)));
    assert_eq!(peer.resource(&uri)["status"], "delivered");
    peer.call("resources/unsubscribe", json!({"uri":index_uri}));
    peer.tool("unfollow", json!({"id":follower}));
    assert_eq!(
        peer.call("resources/list", json!({}))["resources"],
        json!([])
    );
    assert!(peer.close().unwrap().success());
    fixture.assert_stopped("codex");
}
