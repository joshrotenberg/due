#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[path = "request/editor.rs"]
mod editor;
#[path = "request/profiles.rs"]
mod profiles;

struct Fixture {
    root: TempDir,
    provider: &'static str,
}

impl Fixture {
    fn new(provider: &'static str) -> Self {
        Self::with_script(provider, include_bytes!("fixtures/fake-agent.sh"))
    }

    fn with_script(provider: &'static str, script: &[u8]) -> Self {
        let root = tempfile::tempdir().unwrap();
        for directory in ["bin", "capture", "requests", "project"] {
            fs::create_dir(root.path().join(directory)).unwrap();
        }
        let binary = root.path().join("bin/fake-provider");
        fs::write(&binary, script).unwrap();
        fs::set_permissions(binary, fs::Permissions::from_mode(0o755)).unwrap();
        Self { root, provider }
    }

    fn command(&self, mode: &str) -> Command {
        let mut command = self.run_command(mode);
        command.args(["--binary", "bin/fake-provider"]);
        command
    }

    fn run_command(&self, mode: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(
                "DUE_TEST_MANAGED_SETTINGS",
                self.root.path().join("managed-settings.json"),
            )
            .env("HOME", self.root.path().join("home"))
            .env("TMPDIR", self.root.path())
            .arg("run")
            .current_dir(self.root.path())
            .env("DUE_TEST_DIR", self.root.path().join("capture"))
            .env("DUE_TEST_PROVIDER", self.provider)
            .env("DUE_TEST_MODE", mode)
            .env("DUE_SCHEMA_DIR", self.root.path().join("capture"))
            .env("DUE_SCHEMA_PROVIDER", self.provider)
            .env("DUE_SCHEMA_MODE", mode)
            .env("DUE_SCHEMA_PAYLOAD", r#"{"answer":42,"ok":true}"#)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn request(&self, value: &Value) -> PathBuf {
        self.raw_request(&value.to_string())
    }

    fn raw_request(&self, contents: &str) -> PathBuf {
        let path = self.root.path().join("requests/turn.json");
        fs::write(&path, contents).unwrap();
        path
    }

    fn capture(&self, name: &str) -> Vec<u8> {
        fs::read(self.root.path().join("capture").join(name)).unwrap()
    }

    fn argv(&self) -> Vec<String> {
        let bytes = self.capture("argv");
        bytes
            .strip_suffix(&[0])
            .unwrap()
            .split(|byte| *byte == 0)
            .map(|part| String::from_utf8(part.to_vec()).unwrap())
            .collect()
    }

    fn was_spawned(&self) -> bool {
        self.root.path().join("capture/argv").exists()
    }
}

fn finish(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("request invocation exceeded the test deadline");
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

fn run(command: &mut Command) -> Output {
    finish(command.spawn().unwrap())
}

fn result(output: &Output, exit: i32, status: &str) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // from_slice rejects extra JSON documents or diagnostics on stdout.
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["status"], status);
    value
}

fn stable_result(mut result: Value) -> Value {
    let object = result.as_object_mut().unwrap();
    object.remove("duration_ms");
    // How many short-lived fixture processes a sample catches depends on timing.
    if let Some(cleanup) = object.get_mut("cleanup").and_then(Value::as_object_mut) {
        cleanup.remove("tracked");
    }
    result
}

fn stable_argv(mut args: Vec<String>) -> Vec<String> {
    for index in 1..args.len() {
        match args[index - 1].as_str() {
            "--output-last-message" => args[index] = "<per-run-final-file>".into(),
            "--output-schema" => args[index] = "<per-run-schema-file>".into(),
            _ => (),
        }
    }
    args
}

#[test]
fn request_and_flag_runs_share_argv_prompt_and_result_contract() {
    let prompt = "Keep $HOME, $(touch should-not-exist), `false`, and ; literal.\n日本語\n";
    let native = ["--custom-one", "a b;$HOME", "--custom-two=literal"];
    for provider in ["claude", "codex"] {
        for session in ["fresh", "resume", "ephemeral"] {
            let fixture = Fixture::new(provider);
            let mut request = json!({
                "schema_version":1, "provider":provider, "prompt":prompt,
                "model":"native-model", "effort":"high", "cwd":"project",
                "timeout":"10s", "native_args":native
            });
            let mut flags = fixture.command("success");
            flags.args([
                "--provider",
                provider,
                "--prompt",
                prompt,
                "--model",
                "native-model",
                "--effort",
                "high",
                "--cwd",
                "project",
                "--timeout",
                "10s",
                "--output",
                "json",
            ]);
            match session {
                "resume" => {
                    request["resume"] = json!("known-session");
                    flags.args(["--resume", "known-session"]);
                }
                "ephemeral" => {
                    request["ephemeral"] = json!(true);
                    flags.arg("--ephemeral");
                }
                _ => (),
            }
            flags.arg("--").args(native);
            let expected = result(&run(&mut flags), 0, "succeeded");
            let expected_argv = stable_argv(fixture.argv());
            let path = fixture.request(&request);
            let actual = result(
                &run(fixture
                    .command("success")
                    .arg("--request")
                    .arg(path)
                    .args(["--output", "json"])),
                0,
                "succeeded",
            );
            assert_eq!(stable_result(actual), stable_result(expected));
            assert_eq!(stable_argv(fixture.argv()), expected_argv);
            assert_eq!(fixture.capture("stdin"), prompt.as_bytes());
            assert!(!fixture.argv().iter().any(|argument| argument == prompt));
            assert_eq!(
                String::from_utf8(fixture.capture("cwd")).unwrap().trim(),
                fixture
                    .root
                    .path()
                    .join("project")
                    .canonicalize()
                    .unwrap()
                    .to_str()
                    .unwrap()
            );
            assert!(
                !fixture
                    .root
                    .path()
                    .join("project/should-not-exist")
                    .exists()
            );
        }
    }
}

#[test]
fn stdin_request_decodes_once_and_default_output_remains_text() {
    let prompt = "first line\n--provider other\n$HOME $(touch not-a-command) `false`;\n\u{2603}\n";
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let request = json!({"schema_version":1,"provider":provider,"prompt":prompt});
        let mut child = fixture
            .command("success")
            .args(["--request", "-"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.to_string().as_bytes())
            .unwrap();
        let output = finish(child);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"FINAL ANSWER\n");
        assert_eq!(fixture.capture("stdin"), prompt.as_bytes());
        assert!(!fixture.root.path().join("not-a-command").exists());
    }
}

#[test]
fn request_schema_paths_use_caller_cwd_and_match_flag_execution() {
    let schema = json!({"type":"object","properties":{"answer":{"type":"integer"}}});
    for provider in ["claude", "codex"] {
        let fixture = Fixture::with_script(provider, include_bytes!("fixtures/schema-agent.sh"));
        fs::write(
            fixture.root.path().join("answer.schema.json"),
            schema.to_string(),
        )
        .unwrap();
        for directory in ["requests", "project"] {
            fs::write(
                fixture
                    .root
                    .path()
                    .join(directory)
                    .join("answer.schema.json"),
                "false",
            )
            .unwrap();
        }
        let request = fixture.request(&json!({
            "schema_version":1,"provider":provider,"prompt":"structured answer",
            "cwd":"project","schema":"answer.schema.json","resume":"known-session"
        }));
        let expected = result(
            &run(fixture.command("success").args([
                "--provider",
                provider,
                "--prompt",
                "structured answer",
                "--cwd",
                "project",
                "--schema",
                "answer.schema.json",
                "--resume",
                "known-session",
                "--output",
                "json",
            ])),
            0,
            "succeeded",
        );
        let expected_argv = stable_argv(fixture.argv());
        let actual = result(
            &run(fixture.command("success").args([
                "--request",
                "requests/turn.json",
                "--output",
                "json",
            ])),
            0,
            "succeeded",
        );
        assert!(request.exists());
        assert_eq!(actual["structured_output"], json!({"answer":42,"ok":true}));
        assert_eq!(stable_result(actual), stable_result(expected));
        assert_eq!(stable_argv(fixture.argv()), expected_argv);
        assert_eq!(fixture.capture("stdin"), b"structured answer");
        assert_eq!(
            serde_json::from_slice::<Value>(&fixture.capture("schema-content")).unwrap(),
            schema
        );
    }
}

#[test]
fn request_allows_operational_flags_and_dry_run_without_spawning() {
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let path = fixture
            .request(&json!({"schema_version":1,"provider":provider,"prompt":"private prompt"}));
        let trace = fixture.root.path().join("progress.jsonl");
        let output = run(fixture
            .command("success")
            .arg("--request")
            .arg(path)
            .args([
                "--output",
                "json",
                "--dry-run",
                "--trace=json",
                "--trace-interval",
                "10ms",
                "--trace-file",
            ])
            .arg(&trace));
        let value = result(&output, 0, "planned");
        assert_eq!(value["provider"], provider);
        assert_eq!(value["invocation"]["stdin_bytes"], "private prompt".len());
        assert!(
            value["invocation"]["binary"]
                .as_str()
                .unwrap()
                .ends_with("bin/fake-provider")
        );
        assert!(!fixture.was_spawned());
        let records = fs::read_to_string(trace).unwrap();
        assert!(!records.contains("private prompt"));
        let records: Vec<Value> = records
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            records
                .iter()
                .any(|record| record["event"] == "run_finished" && record["status"] == "planned")
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .all(|line| serde_json::from_str::<Value>(line).is_ok())
        );
    }
}

#[test]
fn malformed_requests_fail_with_unknown_provider_before_trace_or_spawn() {
    let base = json!({"schema_version":1,"provider":"codex","prompt":"task"});
    let mut cases = vec![
        "{broken".to_owned(),
        "{}".to_owned(),
        format!("{base} {base}"),
        r#"{"schema_version":1,"provider":"codex","provider":"claude","prompt":"task"}"#.into(),
    ];
    for required in ["schema_version", "provider", "prompt"] {
        let mut missing = base.clone();
        missing.as_object_mut().unwrap().remove(required);
        cases.push(missing.to_string());
    }
    for (key, replacement) in [
        ("schema_version", json!(2)),
        ("schema_version", json!("1")),
        ("provider", json!("unknown-provider")),
        ("provider", Value::Null),
        ("prompt", json!(42)),
        ("prompt", json!(" \n\t")),
        ("model", json!("")),
        ("model", json!(5)),
        ("resume", json!("")),
        ("resume_check", json!("unknown")),
        ("resume_check", Value::Null),
        ("resume_check", json!(true)),
        ("effort", json!("extreme")),
        ("cwd", json!(17)),
        ("schema", json!(false)),
        ("timeout", json!("0s")),
        ("timeout", json!(10)),
        ("ephemeral", json!("true")),
        ("native_args", json!(["--flag", 17])),
        ("unexpected_key", json!("reject me")),
    ] {
        let mut value = base.clone();
        value[key] = replacement;
        cases.push(value.to_string());
    }
    // Keep the complete conflicting request as one intake validation case.
    let mut conflict = base;
    conflict["resume"] = json!("known-session");
    conflict["ephemeral"] = json!(true);
    cases.push(conflict.to_string());
    for contents in cases {
        let fixture = Fixture::new("codex");
        let path = fixture.raw_request(&contents);
        let trace = fixture.root.path().join("should-not-exist.jsonl");
        let value = result(
            &run(fixture
                .command("success")
                .arg("--request")
                .arg(path)
                .args(["--output", "json", "--trace=json", "--trace-file"])
                .arg(&trace)),
            2,
            "failed",
        );
        assert!(
            value["provider"].is_null(),
            "intake failure selected a provider: {contents}"
        );
        assert_eq!(value["error"]["kind"], "invalid_input");
        assert!(value["error"]["provider_exit_code"].is_null());
        for field in [
            "text",
            "structured_output",
            "session_id",
            "usage",
            "cost_usd",
            "duration_ms",
        ] {
            assert!(value.get(field).is_some(), "missing result field {field}");
        }
        assert!(!trace.exists(), "intake failure created trace: {contents}");
        assert!(
            !fixture.was_spawned(),
            "intake failure spawned provider: {contents}"
        );
    }
}

#[test]
fn unreadable_request_is_an_intake_failure() {
    let fixture = Fixture::new("codex");
    let output = run(fixture.command("success").args([
        "--request",
        "missing.json",
        "--output",
        "json",
        "--trace-file",
        "should-not-exist.jsonl",
    ]));
    let value = result(&output, 2, "failed");
    assert!(value["provider"].is_null());
    assert_eq!(value["error"]["kind"], "invalid_input");
    assert!(!fixture.was_spawned());
    assert!(!fixture.root.path().join("should-not-exist.jsonl").exists());
}

#[test]
fn resume_policy_profiles_can_supply_defaults_with_or_without_a_resume_id() {
    let base = json!({"schema_version":1,"provider":"codex","prompt":"Continue."});
    for (policy, profile_resume, flags, exit, status, outcome) in [
        ("require", false, &[][..], 0, "succeeded", None),
        (
            "require",
            false,
            &["--resume", "native-id"],
            3,
            "failed",
            Some("not_found"),
        ),
        ("require", true, &[], 3, "failed", Some("not_found")),
        ("enforce", true, &[], 0, "succeeded", Some("not_found")),
        ("skip", true, &[], 0, "succeeded", Some("skipped")),
        (
            "require",
            true,
            &["--resume-check", "enforce"],
            0,
            "succeeded",
            Some("not_found"),
        ),
        (
            "require",
            true,
            &["--resume-check", "skip"],
            0,
            "succeeded",
            Some("skipped"),
        ),
        (
            "require",
            true,
            &["--no-resume-check"],
            0,
            "succeeded",
            Some("skipped"),
        ),
        (
            "skip",
            true,
            &["--resume-check", "require"],
            3,
            "failed",
            Some("not_found"),
        ),
        (
            "future-mode",
            true,
            &["--resume-check", "skip"],
            0,
            "succeeded",
            Some("skipped"),
        ),
    ] {
        let fixture = Fixture::new("codex");
        let mut profile = base.clone();
        profile["resume_check"] = json!(policy);
        if profile_resume {
            profile["resume"] = json!("native-id");
        }
        let output = run(fixture
            .command("success")
            .arg("--request")
            .arg(fixture.request(&profile))
            .args(flags)
            .args(["--output", "json"]));
        let value = result(&output, exit, status);
        assert_eq!(value["resume_check"]["outcome"].as_str(), outcome);
        if exit == 3 {
            assert_eq!(value["error"]["kind"], "resume_unverified");
        }
        assert_eq!(fixture.was_spawned(), exit == 0);
    }
}

#[test]
fn partial_profile_overrides_are_validated_after_merging() {
    for provider in ["claude", "codex"] {
        let fixture = Fixture::with_script(provider, include_bytes!("fixtures/schema-agent.sh"));
        let schema = json!({"type":"object","properties":{"answer":{"type":"integer"}}});
        fs::write(fixture.root.path().join("answer.json"), schema.to_string()).unwrap();
        let path = fixture.request(&json!({
            "schema_version":1, "provider":"future-provider", "prompt":"   ",
            "model":"", "effort":"future-effort", "cwd":"missing-directory",
            "timeout":"invalid-duration", "schema":"missing-schema.json",
            "resume":"", "ephemeral":true, "native_args":["--reserved-inherited"]
        }));
        let output = run(fixture.command("success").arg("--request").arg(path).args([
            "--provider",
            provider,
            "--prompt",
            "CLI prompt",
            "--model",
            "CLI-model",
            "--effort",
            "high",
            "--cwd",
            "project",
            "--timeout",
            "10s",
            "--schema",
            "answer.json",
            "--resume",
            "CLI-session",
            "--no-ephemeral",
            "--output",
            "json",
            "--",
            "--custom-one",
            "a b;$HOME",
            "--custom-two=literal",
        ]));
        let value = result(&output, 0, "succeeded");
        assert_eq!(value["provider"], provider);
        assert_eq!(value["structured_output"], json!({"answer":42,"ok":true}));
        assert_eq!(fixture.capture("stdin"), b"CLI prompt");
        let argv = fixture.argv();
        for expected in [
            "CLI-model",
            "CLI-session",
            "--custom-one",
            "a b;$HOME",
            "--custom-two=literal",
        ] {
            assert!(
                argv.iter().any(|arg| arg == expected),
                "missing {expected}: {argv:?}"
            );
        }
        for unexpected in [
            "--reserved-inherited",
            "--ephemeral",
            "--no-session-persistence",
        ] {
            assert!(
                !argv.iter().any(|arg| arg == unexpected),
                "unexpected {unexpected}: {argv:?}"
            );
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&fixture.capture("schema-content")).unwrap(),
            schema
        );
    }
}

#[test]
fn partial_profile_inherits_values_and_can_explicitly_clear_native_args() {
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let path = fixture.request(&json!({
            "schema_version":1, "model":"profile-model", "effort":"medium",
            "ephemeral":true, "native_args":["--custom-native", "profile value"]
        }));
        for clear in [false, true] {
            let mut command = fixture.command("success");
            command.arg("--request").arg(&path).args([
                "--provider",
                provider,
                "--prompt",
                "task",
                "--output",
                "json",
                "--dry-run",
            ]);
            if clear {
                command.arg("--clear-native-args");
            }
            let value = result(&run(&mut command), 0, "planned");
            let args = value["invocation"]["args"].as_array().unwrap();
            assert!(args.contains(&json!("profile-model")));
            let ephemeral = if provider == "claude" {
                "--no-session-persistence"
            } else {
                "--ephemeral"
            };
            assert!(args.contains(&json!(ephemeral)), "{args:?}");
            assert_eq!(args.contains(&json!("--custom-native")), !clear);
            assert!(!fixture.was_spawned());
        }
        let value = result(
            &run(fixture
                .command("success")
                .arg("--request")
                .arg(&path)
                .args([
                    "--provider",
                    provider,
                    "--prompt",
                    "task",
                    "--no-ephemeral",
                    "--resume",
                    "session",
                    "--output",
                    "json",
                    "--dry-run",
                ])),
            0,
            "planned",
        );
        let args = value["invocation"]["args"].as_array().unwrap();
        assert!(args.contains(&json!("session")));
        assert!(!args.contains(&json!("--ephemeral")));
        assert!(!args.contains(&json!("--no-session-persistence")));
    }
}

#[test]
fn file_profile_prompt_can_be_replaced_from_stdin() {
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let path = fixture.request(&json!({
            "schema_version": 1, "provider": provider, "prompt": "profile text",
            "instructions": "Standing instructions"
        }));
        let mut child = fixture
            .command("success")
            .arg("--request")
            .arg(path)
            .args(["--stdin", "--output", "json"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"actual stdin prompt\n")
            .unwrap();
        result(&finish(child), 0, "succeeded");
        assert_eq!(
            fixture.capture("stdin"),
            b"Standing instructions\n\nactual stdin prompt\n"
        );
    }
}

#[test]
fn prompt_override_keeps_instructions_unless_cleared() {
    let fixture = Fixture::new("codex");
    for (instructions, clear, expected) in [
        (Some("Private rules"), false, "Private rules\n\nReplacement"),
        (Some("Private rules"), true, "Replacement"),
        (None, true, "Replacement"),
    ] {
        let mut request = json!({"schema_version": 1, "provider": "codex", "prompt": "Default"});
        if let Some(instructions) = instructions {
            request["instructions"] = json!(instructions);
        }
        let mut command = fixture.command("success");
        command
            .arg("--request")
            .arg(fixture.request(&request))
            .args([
                "--prompt",
                "Replacement",
                "--output",
                "json",
                "--trace=json",
            ]);
        if clear {
            command.arg("--no-instructions");
        }
        let output = run(&mut command);
        let value = result(&output, 0, "succeeded");
        assert!(value.get("invocation").is_none());
        assert_eq!(fixture.capture("stdin"), expected.as_bytes());
        let trace = String::from_utf8(output.stderr).unwrap();
        let ready = trace
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|record| record["event"] == "prompt_ready")
            .unwrap();
        assert_eq!(ready["prompt_bytes"], expected.len());
        assert_eq!(
            ready.get("instructions_bytes"),
            instructions
                .filter(|_| !clear)
                .map(|text| json!(text.len()))
                .as_ref()
        );
        assert!(!trace.contains("Private rules"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Private rules"));
    }
}

#[test]
fn request_checks_instruction_and_prompt_byte_limits() {
    const LIMIT: usize = 1024 * 1024;
    let fixture = Fixture::new("codex");
    for (instructions, prompt, error) in [
        (
            "é".repeat(LIMIT / 2 + 1),
            "p".into(),
            Some("instructions must leave room for a prompt within 1 MiB"),
        ),
        (
            "i".repeat(LIMIT - 2),
            "p".into(),
            Some("instructions must leave room for a prompt within 1 MiB"),
        ),
        (
            "i".into(),
            "p".repeat(LIMIT + 1),
            Some("prompt must be at most 1 MiB"),
        ),
        (
            "i".repeat(LIMIT - 3),
            "pp".into(),
            Some("combined instructions and prompt must be at most 1 MiB"),
        ),
        ("i".repeat(LIMIT - 3), "p".into(), None),
        (
            "".into(),
            "p".into(),
            Some("instructions must not be blank"),
        ),
        (
            " \t\n".into(),
            "p".into(),
            Some("instructions must not be blank"),
        ),
        ("i".into(), " \n".into(), Some("prompt must not be empty")),
    ] {
        let request = fixture.request(&json!({
            "schema_version": 1, "provider": "codex", "instructions": instructions, "prompt": prompt
        }));
        let output = run(fixture
            .command("success")
            .arg("--request")
            .arg(request)
            .args(["--dry-run", "--output", "json"]));
        if let Some(error) = error {
            let value = result(&output, 2, "failed");
            assert_eq!(value["error"]["kind"], "invalid_input");
            assert_eq!(value["error"]["message"], error);
        } else {
            let value = result(&output, 0, "planned");
            assert_eq!(value["invocation"]["stdin_bytes"], LIMIT);
        }
    }
    assert!(!fixture.was_spawned());
}

#[test]
fn stdin_profile_can_be_completed_with_cli_prompt_and_provider() {
    let fixture = Fixture::new("codex");
    let mut child = fixture
        .command("success")
        .args([
            "--request",
            "-",
            "--provider",
            "codex",
            "--prompt",
            "CLI prompt",
            "--output",
            "json",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"schema_version":1,"timeout":"10s"}"#)
        .unwrap();
    result(&finish(child), 0, "succeeded");
    assert_eq!(fixture.capture("stdin"), b"CLI prompt");
}

#[test]
fn conflicting_stdin_consumers_fail_without_waiting_for_eof() {
    let fixture = Fixture::new("codex");
    let mut child = fixture
        .command("success")
        .args([
            "--request",
            "-",
            "--stdin",
            "--provider",
            "codex",
            "--output",
            "json",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let writer = child.stdin.take().unwrap();
    // Keeping the pipe open proves rejection occurs before attempting request input.
    let value = result(&finish(child), 2, "failed");
    drop(writer);
    assert_eq!(value["error"]["kind"], "invalid_input");
    assert!(value["provider"].is_null());
    assert!(!fixture.was_spawned());
}

#[test]
fn overrides_do_not_hide_bad_types_unknown_keys_or_duplicate_keys() {
    let cases = [
        r#"{"schema_version":1,"provider":null}"#,
        r#"{"schema_version":1,"prompt":null}"#,
        r#"{"schema_version":1,"timeout":12}"#,
        r#"{"schema_version":1,"effort":true}"#,
        r#"{"schema_version":1,"model":[]}"#,
        r#"{"schema_version":1,"ephemeral":null}"#,
        r#"{"schema_version":1,"native_args":null}"#,
        r#"{"schema_version":1,"native_args":[42]}"#,
        r#"{"schema_version":1,"unknown":true}"#,
        r#"{"schema_version":1,"model":null,"model":"duplicate"}"#,
        r#"{"schema_version":1,"provider":"codex","provider":"claude"}"#,
        r#"{"schema_version":2}"#,
    ];
    for contents in cases {
        let fixture = Fixture::new("codex");
        let path = fixture.raw_request(contents);
        let value = result(
            &run(fixture.command("success").arg("--request").arg(path).args([
                "--provider",
                "codex",
                "--prompt",
                "override",
                "--timeout",
                "10s",
                "--effort",
                "high",
                "--model",
                "override",
                "--no-ephemeral",
                "--clear-native-args",
                "--output",
                "json",
                "--dry-run",
            ])),
            2,
            "failed",
        );
        assert_eq!(value["error"]["kind"], "invalid_input", "{contents}");
        assert!(!fixture.was_spawned());
    }
}

#[test]
fn merged_native_collisions_fail_and_replacement_or_clear_resolves_them() {
    for provider in ["claude", "codex"] {
        for replacement in ["none", "replace", "clear"] {
            let fixture = Fixture::new(provider);
            let path = fixture.request(&json!({
                "schema_version":1,"provider":provider,"prompt":"task", "native_args":["--model", "native-model"]
            }));
            let mut command = fixture.command("success");
            command.arg("--request").arg(path).args([
                "--model",
                "shared-model",
                "--output",
                "json",
                "--dry-run",
            ]);
            match replacement {
                "replace" => {
                    command.args(["--", "--custom=literal"]);
                }
                "clear" => {
                    command.arg("--clear-native-args");
                }
                _ => (),
            }
            let output = run(&mut command);
            if replacement == "none" {
                let value = result(&output, 2, "failed");
                assert_eq!(value["error"]["kind"], "invalid_input");
            } else {
                result(&output, 0, "planned");
            }
            assert!(!fixture.was_spawned());
        }
    }
}

#[test]
fn claude_plugin_dir_consumes_one_value_per_flag() {
    for from_request in [false, true] {
        for (native, accepted) in [
            (vec!["--plugin-dir", "./a", "injected-positional"], false),
            (vec!["--plugin-dir", "./a", "--plugin-dir", "./b"], true),
        ] {
            let fixture = Fixture::new("claude");
            let mut command = fixture.command("success");
            command.args(["--output", "json"]);
            if from_request {
                let path = fixture.request(&json!({
                    "schema_version":1,"provider":"claude","prompt":"task","native_args":native
                }));
                command.arg("--request").arg(path);
            } else {
                command
                    .args(["--provider", "claude", "--prompt", "task", "--"])
                    .args(&native);
            }
            let output = run(&mut command);
            if accepted {
                result(&output, 0, "succeeded");
                assert!(
                    fixture
                        .argv()
                        .windows(native.len())
                        .any(|args| args == native)
                );
            } else {
                let value = result(&output, 2, "failed");
                assert_eq!(value["error"]["kind"], "invalid_input");
                assert!(
                    value["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("unexpected native positional")
                );
                assert!(!fixture.was_spawned());
            }
        }
    }
}

#[test]
fn contradictory_cli_overrides_keep_normal_clap_errors() {
    let fixture = Fixture::new("codex");
    let path = fixture.request(&json!({"schema_version":1,"provider":"codex","prompt":"task"}));
    for args in [
        vec!["--ephemeral", "--no-ephemeral"],
        vec!["--clear-native-args", "--", "--custom"],
        vec!["--prompt", "one", "--stdin"],
        vec!["--trace-detail"],
    ] {
        let output = run(fixture
            .command("success")
            .arg("--request")
            .arg(&path)
            .args(["--output", "json"])
            .args(args));
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
        assert!(!fixture.was_spawned());
    }
}

#[test]
fn dry_run_checks_profile_paths_and_native_conflicts_before_spawn() {
    for (field, bad_value) in [
        ("cwd", json!("missing-project")),
        ("schema", json!("missing-schema.json")),
        ("native_args", json!(["--json"])),
        ("timeout", json!("0s")),
    ] {
        let fixture = Fixture::new("codex");
        let mut profile = json!({"schema_version":1,"provider":"codex","prompt":"task"});
        profile[field] = bad_value;
        let path = fixture.request(&profile);
        let value = result(
            &run(fixture.command("success").arg("--request").arg(path).args([
                "--dry-run",
                "--output",
                "json",
            ])),
            2,
            "failed",
        );
        assert_eq!(value["error"]["kind"], "invalid_input");
        assert!(!fixture.was_spawned());
    }
}

#[test]
fn accepted_request_failures_retain_the_selected_provider() {
    for provider in ["claude", "codex"] {
        for mode in ["native-conflict", "missing-cwd", "provider-failure"] {
            let fixture = Fixture::new(provider);
            let mut request = json!({"schema_version":1,"provider":provider,"prompt":"task"});
            match mode {
                "native-conflict" => {
                    request["native_args"] = if provider == "claude" {
                        json!(["--output-format", "json"])
                    } else {
                        json!(["--json"])
                    }
                }
                "missing-cwd" => request["cwd"] = json!("missing-project"),
                _ => (),
            }
            let path = fixture.request(&request);
            let provider_failed = mode == "provider-failure";
            let output = run(fixture
                .command(if provider_failed {
                    "nonzero"
                } else {
                    "success"
                })
                .arg("--request")
                .arg(path)
                .args(["--output", "json"]));
            let value = result(&output, if provider_failed { 1 } else { 2 }, "failed");
            assert_eq!(value["provider"], provider);
            assert_eq!(
                value["error"]["kind"],
                if provider_failed {
                    "provider"
                } else {
                    "invalid_input"
                }
            );
            assert_eq!(fixture.was_spawned(), provider_failed);
            if provider_failed {
                assert_eq!(value["error"]["provider_exit_code"], 7);
            }
        }
    }
}

#[test]
fn oversized_timeout_is_rejected_after_overlay_without_spawning() {
    const TOO_LARGE: &str = "18446744073709551615s";
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let path = fixture.request(&json!({
            "schema_version":1,"provider":provider,"prompt":"task","timeout":TOO_LARGE
        }));
        let rejected = result(
            &run(fixture
                .command("success")
                .arg("--request")
                .arg(&path)
                .args(["--output", "json", "--dry-run"])),
            2,
            "failed",
        );
        assert_eq!(rejected["error"]["kind"], "invalid_input");
        assert!(rejected["provider"].is_null());
        assert!(
            rejected["error"]["message"]
                .as_str()
                .unwrap()
                .contains("scheduling range")
        );
        // Only the merged timeout is semantic input: an explicit valid override wins.
        result(
            &run(fixture
                .command("success")
                .arg("--request")
                .arg(&path)
                .args(["--timeout", "1s", "--output", "json", "--dry-run"])),
            0,
            "planned",
        );
        let cli_error = run(fixture.command("success").args([
            "--provider",
            provider,
            "--prompt",
            "task",
            "--timeout",
            TOO_LARGE,
            "--output",
            "json",
            "--dry-run",
        ]));
        assert_eq!(cli_error.status.code(), Some(2));
        assert!(
            cli_error.stdout.is_empty(),
            "CLI syntax errors stay on stderr"
        );
        assert!(String::from_utf8_lossy(&cli_error.stderr).contains("scheduling range"));
        assert!(!fixture.was_spawned());
    }
}

#[test]
fn access_is_validated_after_overlay_and_reported_in_the_plan() {
    let fixture = Fixture::new("codex");
    for (profile_mode, flag, expected) in [
        (None, Some("read"), Some("read-only")),
        (Some("edit"), None, Some("workspace-write")),
        (Some("edit"), Some("read"), Some("read-only")),
        (Some("invalid"), Some("edit"), Some("workspace-write")),
        (Some("invalid"), None, None),
    ] {
        let mut profile = json!({"schema_version":1, "provider":"codex", "prompt":"plan"});
        if let Some(mode) = profile_mode {
            profile["access"] = json!(mode);
        }
        let mut command = fixture.command("success");
        command
            .args(["--request"])
            .arg(fixture.request(&profile))
            .args(["--dry-run", "--output", "json"])
            .env("CODEX_THREAD_ID", "private-marker");
        if let Some(mode) = flag {
            command.args(["--access", mode]);
        }
        let output = run(&mut command);
        if let Some(mode) = expected {
            let value = result(&output, 0, "planned");
            assert_eq!(
                value["invocation"]["env"],
                json!({"mode":"filter", "set":{"DUE_WORKER_DEPTH":"1"}, "removed":["CODEX_THREAD_ID"]})
            );
            assert!(!value.to_string().contains("private-marker"));
            assert!(
                value["invocation"]["args"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(format!("sandbox_mode=\"{mode}\"")))
            );
        } else {
            let value = result(&output, 2, "failed");
            assert!(
                value["error"]["message"]
                    .as_str()
                    .unwrap()
                    .starts_with("invalid request access:")
            );
        }
    }
}

#[test]
fn no_access_removes_only_calling_session_markers() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let script = r#"#!/bin/sh
[ "$RAW_SETTING" = "$(printf '\377')" ] || exit 1
"#
    .to_owned()
        + include_str!("fixtures/fake-agent.sh");
    for provider in ["claude", "codex"] {
        let fixture = Fixture::with_script(provider, script.as_bytes());
        let mut command = fixture.command("capture_environment");
        command
            .args(["--provider", provider, "-p", "test", "--output", "json"])
            .env("HOME", fixture.root.path())
            .env("CLAUDE_CODE_CUSTOM_BRIDGE", "fixture-marker-value")
            .env("CODEX_SANDBOX", "fixture-marker-value")
            .env(
                "CLAUDE_CODE_SDK_HAS_HOST_AUTH_REFRESH",
                "fixture-marker-value",
            )
            .env("CLAUDE_EFFORT", "fixture-effort")
            .env("USER_TOKEN", "ordinary")
            .env("RAW_SETTING", OsStr::from_bytes(b"\xff"));
        let output = run(&mut command);
        let executed = result(&output, 0, "succeeded");
        let names = String::from_utf8(fixture.capture("variable-names")).unwrap();
        for kept in ["RAW_SETTING", "USER_TOKEN"] {
            assert!(names.lines().any(|name| name == kept));
        }
        let markers = [
            "CLAUDE_CODE_CUSTOM_BRIDGE",
            "CLAUDE_CODE_SDK_HAS_HOST_AUTH_REFRESH",
            "CLAUDE_EFFORT",
            "CODEX_SANDBOX",
        ];
        for removed in markers {
            assert!(!names.lines().any(|name| name == removed));
        }
        let report = json!({"set": {"DUE_WORKER_DEPTH":"1"}, "removed": markers});
        assert_eq!(executed["env"], report);
        let planned = result(&run(command.arg("--dry-run")), 0, "planned");
        assert_eq!(planned["env"], report);
        assert_eq!(planned["invocation"]["env"], report);
    }
}

#[test]
fn spawned_children_receive_the_planned_environment() {
    let script = r#"#!/bin/sh
printf '%s\n' "${CODEX_THREAD_ID-unset}" "${ANTHROPIC_MODEL-unset}" "${CLAUDE_CODE_DISABLE_AUTO_MEMORY-unset}" "$DUE_WORKER_DEPTH" > "$DUE_TEST_DIR/environment"
"#.to_owned() + include_str!("fixtures/fake-agent.sh");
    for provider in ["claude", "codex"] {
        for traced in [false, true] {
            let fixture = Fixture::with_script(provider, script.as_bytes());
            for access in [false, true] {
                let mut command = fixture.command("success");
                command
                    .args(["--provider", provider, "-p", "test", "--output", "json"])
                    .env("DUE_WORKER_DEPTH", "1")
                    .env("CODEX_THREAD_ID", "parent")
                    .env("ANTHROPIC_MODEL", "model")
                    .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "0");
                if access {
                    command.args(["--access", "read"]);
                }
                if traced {
                    command.args(["--trace-file", &format!("trace-{access}.jsonl")]);
                }
                result(&run(&mut command), 0, "succeeded");
                let expected = match (access, provider) {
                    (false, _) => "unset\nmodel\n0\n2\n",
                    (true, "claude") => "unset\nunset\n1\n2\n",
                    _ => "unset\nmodel\n0\n2\n",
                };
                assert_eq!(fixture.capture("environment"), expected.as_bytes());
            }
        }
    }
}

#[test]
fn worker_depth_controls_new_runs() {
    for (caller, maximum, child_depth) in [
        (None, None, Some("1")),
        (Some("invalid"), None, Some("1")),
        (Some("2"), None, None),
        (Some("2"), Some("invalid"), None),
        (Some("2"), Some("3"), Some("3")),
        (None, Some("0"), None),
    ] {
        let fixture = Fixture::new("codex");
        let mut command = fixture.command("success");
        command.env("HOME", fixture.root.path()).args([
            "--provider",
            "codex",
            "-p",
            "test",
            "--output",
            "json",
        ]);
        if let Some(depth) = caller {
            command.env("DUE_WORKER_DEPTH", depth);
        }
        if let Some(depth) = maximum {
            command.env("DUE_MAX_WORKER_DEPTH", depth);
        }
        let output = run(&mut command);
        if let Some(depth) = child_depth {
            let value = result(&output, 0, "succeeded");
            assert_eq!(value["env"]["set"]["DUE_WORKER_DEPTH"], depth);
            assert!(fixture.was_spawned());
        } else {
            let value = result(&output, 1, "failed");
            assert_eq!(value["error"]["kind"], "worker_depth_limit");
            result(&run(command.arg("--dry-run")), 0, "planned");
            assert!(!fixture.was_spawned());
        }
    }
}

#[test]
fn net_reaches_each_provider_and_reports_the_policy_without_exposing_secrets() {
    for provider in ["claude", "codex"] {
        for mode in ["read", "edit"] {
            let fixture = Fixture::new(provider);
            let command = || {
                let mut command = fixture.command("capture_environment");
                command
                    .args([
                        "--provider",
                        provider,
                        "-p",
                        "test",
                        "--access",
                        mode,
                        "--net",
                        "--output",
                        "json",
                    ])
                    .env("DUE_FIXTURE_TOKEN", "synthetic-secret");
                command
            };
            let planned = result(&run(command().arg("--dry-run")), 0, "planned");
            assert!(!fixture.was_spawned());
            let executed = result(&run(&mut command()), 0, "succeeded");
            for reported in [&planned, &executed] {
                assert_eq!(reported["access"], mode);
                assert_eq!(reported["net"], true);
                assert_eq!(reported["env"]["removed"], json!(["DUE_FIXTURE_TOKEN"]));
                assert!(!reported.to_string().contains("synthetic-secret"));
            }
            let names = String::from_utf8(fixture.capture("variable-names")).unwrap();
            assert!(!names.lines().any(|name| name == "DUE_FIXTURE_TOKEN"));

            let plan_args: Vec<_> = planned["invocation"]["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap().to_owned())
                .collect();
            for args in [plan_args, fixture.argv()] {
                if provider == "claude" {
                    let index = args.iter().position(|arg| arg == "--settings").unwrap();
                    let settings: Value = serde_json::from_str(&args[index + 1]).unwrap();
                    let network = &settings["sandbox"]["network"];
                    assert_eq!(network["allowedDomains"], json!(["*"]));
                    assert_eq!(network["allowLocalBinding"], true);
                    assert!(network.get("allowAllUnixSockets").is_none());
                    let paths = network["allowUnixSockets"].as_array().unwrap();
                    assert_eq!(paths[0], planned["invocation"]["cwd"]);
                    assert!(paths[1].as_str().unwrap().starts_with("/tmp/claude-"));
                    assert_eq!(
                        paths.len(),
                        if settings["sandbox"]["filesystem"]
                            .get("allowWrite")
                            .is_some()
                        {
                            3
                        } else {
                            2
                        }
                    );
                    assert!(
                        planned["net_note"]
                            .as_str()
                            .unwrap()
                            .contains("network namespace")
                    );
                } else if mode == "read" {
                    assert!(
                        args.iter()
                            .any(|arg| arg == r#"default_permissions="pilot-net""#)
                    );
                    assert!(args.iter().any(|arg| arg == r#"permissions.pilot-net={extends=":read-only",network={enabled=true}}"#));
                    assert!(!args.iter().any(|arg| arg.starts_with("sandbox_mode=")));
                    assert!(planned["net_note"].as_str().unwrap().contains("unverified"));
                } else {
                    assert!(
                        args.iter()
                            .any(|arg| arg == "sandbox_workspace_write.network_access=true")
                    );
                    assert!(
                        planned.get("net_note").is_none() && executed.get("net_note").is_none()
                    );
                }
            }
        }
    }
}

#[test]
fn net_request_boolean_overlays_and_requires_access_before_launch() {
    let fixture = Fixture::new("codex");
    for (profile_net, cli_net, expected) in [
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        let profile = fixture.request(&json!({
            "schema_version": 1, "provider": "codex", "prompt": "test", "access": "edit", "net": profile_net,
        }));
        let mut command = fixture.command("success");
        command
            .arg("--request")
            .arg(profile)
            .args(["--dry-run", "--output", "json"]);
        if cli_net {
            command.arg("--net");
        }
        assert_eq!(result(&run(&mut command), 0, "planned")["net"], expected);
    }
    for (cli_net, source) in [
        (true, "--net on the command line"),
        (false, "request field net"),
    ] {
        let profile = fixture.request(&json!({
            "schema_version": 1, "provider": "codex", "prompt": "test", "net": !cli_net,
        }));
        let mut command = fixture.command("success");
        command.arg("--request").arg(profile).args([
            "--output",
            "json",
            "--trace=json",
            "--trace-file",
            "refused-net.jsonl",
        ]);
        if cli_net {
            command.arg("--net");
        }
        let output = run(&mut command);
        let value = result(&output, 2, "failed");
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(source));
        assert!(message.contains("requires --access or the request's access field"));
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stderr).unwrap()["message"],
            message
        );
        assert!(!fixture.root.path().join("refused-net.jsonl").exists());
        assert!(!fixture.was_spawned());
    }
    let invalid = fixture.request(&json!({"schema_version":1,"net":"true"}));
    let output = run(fixture
        .command("success")
        .arg("--request")
        .arg(invalid)
        .args([
            "--provider",
            "codex",
            "-p",
            "test",
            "--access",
            "read",
            "--net",
            "--output",
            "json",
        ]));
    assert!(
        result(&output, 2, "failed")["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expected a boolean")
    );
    assert!(!fixture.was_spawned());
}

#[test]
fn env_mode_overlays_the_profile_and_reports_the_selected_policy() {
    let fixture = Fixture::new("codex");
    for (profile_mode, cli_mode, expected) in [
        (None, None, "filter"),
        (Some("allowlist"), None, "allowlist"),
        (Some("allowlist"), Some("filter"), "filter"),
        (Some("filter"), Some("allowlist"), "allowlist"),
        (Some("unrecognized"), Some("allowlist"), "allowlist"),
    ] {
        let mut profile = json!({
            "schema_version": 1, "provider": "codex", "prompt": "test",
            "env": ["PASSED_SETTING"],
        });
        if let Some(mode) = profile_mode {
            profile["env_mode"] = json!(mode);
        }
        let mut command = fixture.command("success");
        command
            .arg("--request")
            .arg(fixture.request(&profile))
            .args(["--access", "read", "--dry-run", "--output", "json"])
            .env("CUSTOM_SETTING", "fixture-custom-value")
            .env("PASSED_SETTING", "fixture-passed-value");
        if let Some(mode) = cli_mode {
            command.args(["--env-mode", mode]);
        }
        let plan = result(&run(&mut command), 0, "planned");
        assert_eq!(plan["invocation"]["env"], plan["env"]);
        assert_eq!(plan["env"]["mode"], expected);
        assert_eq!(plan["env"]["passed"], json!(["PASSED_SETTING"]));
        let removed = plan["env"]["removed"].as_array().unwrap();
        assert_eq!(
            removed.contains(&json!("CUSTOM_SETTING")),
            expected == "allowlist"
        );
        assert!(!removed.contains(&json!("PATH")));
        assert!(!plan.to_string().contains("fixture-custom-value"));
        assert!(!plan.to_string().contains("fixture-passed-value"));
        assert!(!fixture.was_spawned());
    }
}

#[test]
fn allowlist_filters_the_launched_provider_environment() {
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let mut command = fixture.command("capture_environment");
        command
            .args([
                "--provider",
                provider,
                "-p",
                "test",
                "--access",
                "read",
                "--env-mode",
                "allowlist",
                "--env",
                "PASSED_SETTING",
                "--output",
                "json",
            ])
            .env("CUSTOM_SETTING", "ordinary")
            .env("PASSED_SETTING", "explicit")
            .env("LC_NUMERIC", "C");
        for name in ["DUE_TEST_DIR", "DUE_TEST_MODE", "DUE_TEST_PROVIDER"] {
            command.args(["--env", name]);
        }
        let executed = result(&run(&mut command), 0, "succeeded");
        assert_eq!(executed["env"]["mode"], "allowlist");

        let names = String::from_utf8(fixture.capture("variable-names")).unwrap();
        let has = |name| names.lines().any(|entry| entry == name);
        assert!(
            !has("CUSTOM_SETTING"),
            "{provider} received an unlisted name"
        );
        assert!(has("LC_NUMERIC"), "{provider} lost an allowlisted name");
        assert!(has("PASSED_SETTING"), "{provider} lost an explicit name");
    }
}

#[test]
fn env_mode_requires_access_even_when_filter_is_explicit() {
    let fixture = Fixture::new("codex");
    for mode in ["filter", "allowlist"] {
        for (cli, source) in [
            (true, "--env-mode on the command line"),
            (false, "request field env_mode"),
        ] {
            let mut profile = json!({"schema_version": 1, "provider": "codex", "prompt": "test"});
            if !cli {
                profile["env_mode"] = json!(mode);
            }
            let mut command = fixture.command("success");
            command
                .arg("--request")
                .arg(fixture.request(&profile))
                .args(["--output", "json", "--trace-file", "refused-env-mode.jsonl"]);
            if cli {
                command.args(["--env-mode", mode]);
            }
            let failure = result(&run(&mut command), 2, "failed");
            assert_eq!(failure["error"]["kind"], "invalid_input");
            let message = failure["error"]["message"].as_str().unwrap();
            assert!(message.starts_with(source));
            assert!(message.contains("requires --access or the request's access field"));
            assert!(!fixture.root.path().join("refused-env-mode.jsonl").exists());
            assert!(!fixture.was_spawned());
        }
    }
}

#[test]
fn request_env_mode_rejects_invalid_values_and_null() {
    let fixture = Fixture::new("codex");
    for (mode, flags, reason) in [
        (json!("unrecognized"), &[][..], "invalid request env_mode"),
        (
            Value::Null,
            &["--env-mode", "filter"][..],
            "expected a string",
        ),
    ] {
        let profile = fixture.request(&json!({
            "schema_version": 1, "provider": "codex", "prompt": "test",
            "access": "read", "env_mode": mode,
        }));
        let failure = result(
            &run(fixture
                .command("success")
                .arg("--request")
                .arg(profile)
                .args(["--dry-run", "--output", "json"])
                .args(flags)),
            2,
            "failed",
        );
        assert!(
            failure["error"]["message"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
        assert!(!fixture.was_spawned());
    }
}

#[test]
fn request_network_and_env_grants_can_be_disabled_independently() {
    for (flags, net, pass_env) in [
        (&[][..], true, true),
        (&["--no-net"][..], false, true),
        (&["--no-env"][..], true, false),
        (&["--no-net", "--no-env"][..], false, false),
    ] {
        let fixture = Fixture::new("codex");
        let profile = fixture.request(&json!({
            "schema_version": 1, "provider": "codex", "prompt": "test",
            "access": "edit", "net": true, "env": ["CUSTOM_TOKEN", "MISSING"],
        }));
        let command = || {
            let mut command = fixture.command("capture_environment");
            command
                .arg("--request")
                .arg(&profile)
                .args(["--output", "json"])
                .args(flags)
                .env("CUSTOM_TOKEN", "fixture-secret");
            command
        };
        let plan = result(&run(command().arg("--dry-run")), 0, "planned");
        assert!(!fixture.was_spawned());
        assert_eq!(plan["invocation"]["env"], plan["env"]);

        let executed = result(&run(&mut command()), 0, "succeeded");
        assert_eq!(plan["net"], net);
        assert_eq!(executed["net"], net);
        assert_eq!(plan["env"], executed["env"]);
        if pass_env {
            assert_eq!(plan["env"]["passed"], json!(["CUSTOM_TOKEN"]));
            assert_eq!(plan["env"]["not_set"], json!(["MISSING"]));
        } else {
            assert_eq!(plan["env"]["removed"], json!(["CUSTOM_TOKEN"]));
            assert!(plan["env"].get("passed").is_none());
            assert!(plan["env"].get("not_set").is_none());
        }
        let names = String::from_utf8(fixture.capture("variable-names")).unwrap();
        assert_eq!(names.lines().any(|name| name == "CUSTOM_TOKEN"), pass_env);
    }
}

#[test]
fn request_grant_overrides_conflict_with_explicit_grants() {
    let fixture = Fixture::new("codex");
    let profile = fixture.request(&json!({
        "schema_version": 1, "provider": "codex", "prompt": "test", "access": "edit",
    }));
    for (disable, enable, value) in [
        ("--no-net", "--net", &[][..]),
        ("--no-env", "--env", &["CUSTOM_TOKEN"][..]),
    ] {
        let output = run(fixture
            .command("success")
            .arg("--request")
            .arg(&profile)
            .args([disable, enable])
            .args(value));
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("cannot be used with"));
        assert!(error.contains(disable) && error.contains(enable));
        assert!(!fixture.was_spawned());
    }
}

#[test]
fn net_warns_once_before_execution_and_json_trace_stays_jsonl() {
    const WARNING: &str = "[run: With --net, commands can reach any host, connect to any service listening on localhost, and use Unix sockets under the working and temporary directories where the provider sandbox permits it.]";
    let fixture = Fixture::new("codex");
    let command = || {
        let mut command = fixture.command("success");
        command.args([
            "--provider",
            "codex",
            "-p",
            "test",
            "--access",
            "read",
            "--net",
        ]);
        command
    };
    let text_plan = run(command().arg("--dry-run"));
    assert!(text_plan.status.success());
    assert!(text_plan.stderr.is_empty());
    let plan = String::from_utf8(text_plan.stdout).unwrap();
    assert!(plan.contains("access: read\nnet: true\n"));
    assert!(plan.contains("Codex read networking is unverified"));

    let text = run(&mut command());
    assert!(text.status.success());
    assert_eq!(
        String::from_utf8(text.stderr).unwrap(),
        format!("{WARNING}\n")
    );

    let traced = run(command().args(["--trace=json", "--env", "DUE_MISSING_FIXTURE_VAR"]));
    assert!(traced.status.success());
    let records: Vec<Value> = String::from_utf8(traced.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let notices: Vec<_> = records
        .iter()
        .filter(|record| record["event"] == "network_enabled")
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["message"], WARNING);
    assert!(records.iter().any(|record| {
        record["event"] == "env_warning"
            && record["message"]
                .as_str()
                .unwrap()
                .contains("DUE_MISSING_FIXTURE_VAR")
    }));
    let started = records
        .iter()
        .find(|record| record["event"] == "process_started")
        .unwrap();
    assert!(notices[0]["seq"].as_u64().unwrap() < started["seq"].as_u64().unwrap());

    for (flag, file) in [
        (None, "file-only.jsonl"),
        (Some("--trace=text"), "text.jsonl"),
    ] {
        let mut launch = command();
        launch.args(["--output", "json", "--trace-file", file]);
        if let Some(flag) = flag {
            launch.arg(flag);
        }
        let output = run(&mut launch);
        result(&output, 0, "succeeded");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().filter(|line| *line == WARNING).count(), 1);
        let log = fs::read_to_string(fixture.root.path().join(file)).unwrap();
        let warnings: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|record| record["event"] == "network_enabled")
            .collect();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0]["message"], WARNING);
    }
}

#[test]
fn only_net_runs_strip_and_refuse_caller_service_variables() {
    let script = r#"#!/bin/sh
printf '%s%s%s' "${SSH_AUTH_SOCK+x}" "${TMUX+x}" "${TMUX_PANE+x}" > "$DUE_TEST_DIR/service-markers"
"#
    .to_owned()
        + include_str!("fixtures/fake-agent.sh");
    for provider in ["claude", "codex"] {
        let fixture = Fixture::with_script(provider, script.as_bytes());
        let names = ["SSH_AUTH_SOCK", "TMUX", "TMUX_PANE"];
        let command = || {
            let mut command = fixture.command("success");
            command.args(["--provider", provider, "-p", "test", "--access", "read"]);
            for name in names {
                command.env(name, "fixture-service-path");
            }
            command
        };
        for name in names {
            let output = run(command().args(["--net", "--env", name, "--output", "json"]));
            let failure = result(&output, 2, "failed");
            let reason = failure["error"]["message"].as_str().unwrap();
            assert!(
                reason.contains(name) && reason.contains("caller's") && reason.contains("--net")
            );
            assert!(!fixture.was_spawned());
        }
        let plain_plan = run(command().arg("--dry-run"));
        assert!(plain_plan.status.success());
        let text = String::from_utf8(plain_plan.stdout).unwrap();
        assert!(text.contains("access: read\n") && !text.contains("net:"));
        let output = run(command().args([
            "--env",
            "SSH_AUTH_SOCK",
            "--env",
            "TMUX",
            "--env",
            "TMUX_PANE",
            "--output",
            "json",
        ]));
        let offline = result(&output, 0, "succeeded");
        assert_eq!(offline["net"], false);
        assert!(offline.get("net_note").is_none());
        assert_eq!(offline["env"]["passed"], json!(names));
        assert_eq!(fixture.capture("service-markers"), b"xxx");
        let plan = result(
            &run(command().args(["--net", "--dry-run", "--output", "json"])),
            0,
            "planned",
        );
        let output = run(command().args(["--net", "--output", "json"]));
        let executed = result(&output, 0, "succeeded");
        for value in [plan, executed] {
            assert_eq!(value["env"]["removed"], json!(names));
            assert!(!value.to_string().contains("fixture-service-path"));
        }
        assert!(fixture.capture("service-markers").is_empty());
    }
}

#[test]
fn json_trace_preserves_missing_name_and_cloud_sign_in_warnings() {
    let fixture = Fixture::new("claude");
    let output = run(fixture
        .command("success")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .env("AWS_SECRET_ACCESS_KEY", "synthetic-cloud-secret")
        .args([
            "--provider",
            "claude",
            "-p",
            "test",
            "--access",
            "read",
            "--env",
            "MISSING",
            "--trace=json",
        ]));
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("synthetic-cloud-secret"));
    let warnings: Vec<Value> = stderr
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["event"] == "env_warning")
        .collect();
    assert_eq!(warnings.len(), 2);
    assert_eq!(
        warnings[0]["message"],
        "due: warning: requested environment variable \"MISSING\" was not set"
    );
    assert_eq!(
        warnings[1]["message"],
        "due: warning: CLAUDE_CODE_USE_BEDROCK is enabled. Pass the filtered credential variables with --env AWS_SECRET_ACCESS_KEY"
    );
}

#[test]
fn access_filters_secrets_from_the_child_without_reporting_values() {
    const NAMED: &str = "opaque-fixture-value-for-token";
    const SHAPED: &str = "fixture-prefix sk-abcdefghijklmnopqrstuvwxyz fixture-suffix";
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let command = || {
            let mut command = fixture.command("capture_environment");
            command
                .args(["--provider", provider, "-p", "test"])
                .env("CUSTOM_TOKEN", NAMED)
                .env("CUSTOM_SETTING", SHAPED)
                .env("KEYBOARD_LAYOUT", "dvorak");
            command
        };
        let read_names = || String::from_utf8(fixture.capture("variable-names")).unwrap();
        let assert_no_values = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes);
            for value in [NAMED, "sk-abcdefghijklmnopqrstuvwxyz"] {
                assert!(!text.contains(value), "a caller variable value leaked");
            }
        };

        let output = run(command().args([
            "--access",
            "read",
            "--output",
            "json",
            "--trace=json",
            "--trace-file",
            "trace.jsonl",
        ]));
        let executed = result(&output, 0, "succeeded");
        assert_eq!(
            executed["env"]["removed"],
            json!(["CUSTOM_SETTING", "CUSTOM_TOKEN"])
        );
        assert_no_values(&output.stdout);
        assert_no_values(&output.stderr);
        assert_no_values(&fs::read(fixture.root.path().join("trace.jsonl")).unwrap());
        let names = read_names();
        assert!(names.lines().any(|name| name == "KEYBOARD_LAYOUT"));
        for removed in ["CUSTOM_TOKEN", "CUSTOM_SETTING"] {
            assert!(!names.lines().any(|name| name == removed));
        }

        let output = run(command().args([
            "--access",
            "edit",
            "--output",
            "json",
            "--env",
            "CUSTOM_TOKEN",
            "--env",
            "MISSING",
        ]));
        let executed = result(&output, 0, "succeeded");
        assert_eq!(executed["env"]["removed"], json!(["CUSTOM_SETTING"]));
        assert_eq!(executed["env"]["passed"], json!(["CUSTOM_TOKEN"]));
        assert_eq!(executed["env"]["not_set"], json!(["MISSING"]));
        assert!(read_names().lines().any(|name| name == "CUSTOM_TOKEN"));
        assert_no_values(&output.stdout);
        assert_no_values(&output.stderr);

        let output = run(command().args(["--output", "json"]));
        assert_eq!(
            result(&output, 0, "succeeded")["env"],
            json!({"set":{"DUE_WORKER_DEPTH":"1"}, "removed":[]})
        );
        let names = read_names();
        for inherited in ["CUSTOM_TOKEN", "CUSTOM_SETTING", "KEYBOARD_LAYOUT"] {
            assert!(names.lines().any(|name| name == inherited));
        }

        let profile = fixture.request(&json!({
            "schema_version":1, "access":"read", "env":["CUSTOM_TOKEN", "MISSING"]
        }));
        let output = run(command().arg("--request").arg(&profile).args([
            "--dry-run",
            "--output",
            "json",
            "--trace=json",
            "--trace-file",
            "plan.jsonl",
        ]));
        let plan = result(&output, 0, "planned");
        let report = &plan["invocation"]["env"];
        assert_eq!(&plan["env"], report);
        assert_eq!(report["removed"], json!(["CUSTOM_SETTING"]));
        assert_eq!(report["passed"], json!(["CUSTOM_TOKEN"]));
        assert_eq!(report["not_set"], json!(["MISSING"]));
        assert_no_values(&output.stdout);
        assert_no_values(&output.stderr);
        assert_no_values(&fs::read(fixture.root.path().join("plan.jsonl")).unwrap());

        let output = run(command().arg("--request").arg(&profile).args([
            "--dry-run",
            "--output",
            "json",
            "--env",
            "CUSTOM_SETTING",
            "--env",
            "KEYBOARD_LAYOUT",
        ]));
        let plan = result(&output, 0, "planned");
        let report = &plan["invocation"]["env"];
        assert_eq!(report["removed"], json!(["CUSTOM_TOKEN"]));
        assert_eq!(
            report["passed"],
            json!(["CUSTOM_SETTING", "KEYBOARD_LAYOUT"])
        );
        assert!(report.get("not_set").is_none());
        assert_no_values(&output.stdout);

        let output = run(command().args(["--access", "read", "--dry-run"]));
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("2 removed"));
        assert!(!text.contains("CUSTOM_TOKEN") && !text.contains("CUSTOM_SETTING"));
    }
}

#[test]
fn text_execution_warns_about_missing_names_and_filtered_cloud_credentials() {
    let fixture = Fixture::new("claude");
    let command = || {
        let mut command = fixture.command("capture_environment");
        command
            .args([
                "--provider",
                "claude",
                "-p",
                "test",
                "--access",
                "read",
                "--env",
                "MISSING",
            ])
            .env("CLAUDE_CODE_USE_BEDROCK", "1")
            .env("AWS_BEARER_TOKEN_BEDROCK", "fixture-credential")
            .env("UNRELATED_TOKEN", "another-fixture-credential");
        command
    };
    let text = run(&mut command());
    assert!(text.status.success());
    let warnings = String::from_utf8(text.stderr).unwrap();
    assert_eq!(
        warnings.lines().collect::<Vec<_>>(),
        [
            "due: warning: requested environment variable \"MISSING\" was not set",
            "due: warning: CLAUDE_CODE_USE_BEDROCK is enabled. Pass the filtered credential variables with --env AWS_BEARER_TOKEN_BEDROCK",
        ]
    );
    let plan = run(command().arg("--dry-run"));
    assert!(plan.status.success());
    assert_eq!(
        String::from_utf8(plan.stderr).unwrap().trim(),
        warnings.lines().nth(1).unwrap()
    );
    let output = run(command().args(["--output", "json"]));
    let executed = result(&output, 0, "succeeded");
    assert_eq!(executed["env"]["not_set"], json!(["MISSING"]));
    assert_eq!(
        executed["env"]["cloud_auth"],
        json!([{"switch":"CLAUDE_CODE_USE_BEDROCK","pass":["AWS_BEARER_TOKEN_BEDROCK"]}])
    );
    assert!(output.stderr.is_empty());
    assert!(!executed.to_string().contains("fixture-credential"));

    let output = run(command().args(["--output", "json", "--env", "AWS_BEARER_TOKEN_BEDROCK"]));
    let executed = result(&output, 0, "succeeded");
    assert_eq!(
        executed["env"]["passed"],
        json!(["AWS_BEARER_TOKEN_BEDROCK"])
    );
    assert!(executed["env"].get("cloud_auth").is_none());
}

#[test]
fn invalid_environment_requests_stop_before_launch_or_tracing() {
    let fixture = Fixture::new("codex");
    for (args, expected) in [
        (&["--env", "BUILD_TOKEN"][..], "requires --access"),
        (
            &["--access", "edit", "--env", ""][..],
            "nonempty variable name",
        ),
        (
            &["--access", "read", "--env", "BUILD_TOKEN=private-input"][..],
            "nonempty variable name",
        ),
        (
            &["--access", "read", "--env", "CODEX_THREAD_ID"][..],
            "calling-session marker",
        ),
        (
            &[
                "--access",
                "read",
                "--env",
                "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            ][..],
            "managed by Due",
        ),
        (
            &["--access", "read", "--env", "CLAUDE_EFFORT"][..],
            "could override the selected Claude model or effort",
        ),
        (
            &["--access", "read", "--env", "ANTHROPIC_MODEL"][..],
            "model or effort",
        ),
    ] {
        let output = run(fixture
            .command("success")
            .args([
                "--provider",
                "codex",
                "-p",
                "test",
                "--output",
                "json",
                "--trace-file",
                "trace.jsonl",
            ])
            .args(args));
        let value = result(&output, 2, "failed");
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.starts_with("--env on the command line"));
        assert!(message.contains(expected));
        if expected == "requires --access" {
            assert!(message.contains("request's access field"));
        }
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-input"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-input"));
        assert!(!fixture.was_spawned());
        assert!(!fixture.root.path().join("trace.jsonl").exists());
    }
    for env in [json!("NAME=private-input"), json!(["NAME=private-input"])] {
        let profile = fixture.request(&json!({
            "schema_version":1, "provider":"codex", "prompt":"test", "access":"read", "env":env,
        }));
        let output = run(fixture
            .command("success")
            .arg("--request")
            .arg(profile)
            .args(["--output", "json", "--env", "OVERRIDE"]));
        let failed = result(&output, 2, "failed");
        let message = failed["error"]["message"].as_str().unwrap();
        assert!(message.contains("invalid --request JSON"));
        assert!(message.contains("env"));
        assert!(!message.contains("--env"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-input"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-input"));
        assert!(!fixture.was_spawned());
    }
    let profile = fixture.request(&json!({
        "schema_version":1, "provider":"codex", "prompt":"test", "env":["BUILD_TOKEN"],
    }));
    let output = run(fixture
        .command("success")
        .arg("--request")
        .arg(profile)
        .args(["--output", "json"]));
    let failed = result(&output, 2, "failed");
    let message = failed["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("request field env"));
    assert!(message.contains("--access") && message.contains("request's access field"));
    assert!(!fixture.was_spawned());
}

#[test]
fn claude_inherits_deny_rules_in_execution_and_reports_only_sources_in_plans() {
    let fixture = Fixture::new("claude");
    let home = fixture.root.path().canonicalize().unwrap().join("home");
    let project = fixture.root.path().canonicalize().unwrap().join("project");
    let config = home.join(".claude");
    fs::create_dir_all(&config).unwrap();
    let source = config.join("settings.json");
    let rule = r#"Bash(echo "private fixture":*)"#;
    fs::write(&source, json!({"permissions":{"deny":[rule]}}).to_string()).unwrap();
    let command = |preview: bool| {
        let mut cmd = fixture.command("success");
        cmd.env("HOME", &home)
            .args(["--provider", "claude", "--access", "read", "--cwd"])
            .arg(&project)
            .args(["--prompt", "fixture", "--output", "json"]);
        if preview {
            cmd.arg("--dry-run");
        }
        run(&mut cmd)
    };
    for preview in [true, false] {
        let output = command(preview);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private fixture"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private fixture"));
        let value = result(&output, 0, if preview { "planned" } else { "succeeded" });
        assert_eq!(
            value["deny_files"],
            json!([{"path":source, "count":1, "status":"applied"}])
        );
        assert_eq!(fixture.was_spawned(), !preview);
    }
    let text = run(fixture.command("success").env("HOME", &home).args([
        "--provider",
        "claude",
        "--access",
        "edit",
        "--prompt",
        "fixture",
        "--dry-run",
    ]));
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains(&format!("deny rules from {source:?}: 1")));
    assert!(!text.contains("private fixture"));
    let args = fixture.argv();
    let pair = args.windows(2).find(|a| a[0] == "--settings").unwrap();
    let settings: Value = serde_json::from_str(&pair[1]).unwrap();
    assert_eq!(settings["permissions"], json!({"deny":[rule]}));
    fs::remove_file(fixture.root.path().join("capture/argv")).unwrap();
    for invalid in [
        r#"{"permissions":{"deny":["private fixture"]"#.to_owned(),
        r#"{"permissions":{"deny":"private fixture"}}"#.to_owned(),
        json!({"permissions":{"deny":[{"private fixture":1}]}}).to_string(),
        // JSON escaping alone takes this otherwise small argument over the limit.
        json!({"permissions":{"deny":["private fixture".to_owned() + &"\\".repeat(66_000)]}})
            .to_string(),
    ] {
        fs::write(&source, invalid).unwrap();
        for preview in [true, false] {
            let output = command(preview);
            assert!(!output.status.success());
            let value: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(value["status"], "failed");
            assert!(!value.to_string().contains("private fixture"));
            assert!(!String::from_utf8_lossy(&output.stderr).contains("private fixture"));
            assert!(!fixture.was_spawned());
        }
    }
}

#[test]
fn real_text_runs_warn_once_for_each_skipped_settings_file() {
    let fixture = Fixture::new("claude");
    let root = fixture.root.path().canonicalize().unwrap();
    let managed = root.join("managed-settings.json");
    fs::write(&managed, "private invalid content").unwrap();
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o666)).unwrap();
    let project = root.join("project/.claude");
    fs::create_dir(&project).unwrap();
    let local = project.join("settings.local.json");
    std::os::unix::fs::symlink(&managed, &local).unwrap();
    let output = run(fixture
        .command("success")
        .env("DUE_TEST_MANAGED_SETTINGS", &managed)
        .args([
            "--provider",
            "claude",
            "--access",
            "read",
            "--cwd",
            "project",
            "--prompt",
            "fixture",
        ]));
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            format!("due: warning: skipped deny rules from {local:?}: symlink"),
            format!("due: warning: skipped deny rules from {managed:?}: group_or_world_writable")
        ]
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "FINAL ANSWER"
    );
}
