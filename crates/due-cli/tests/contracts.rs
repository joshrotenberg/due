mod support;

use serde_json::{Value, json};
use std::process::{Command, Stdio};

fn exported(name: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_due"))
        .env_clear()
        .args(["schema", name])
        .env("PATH", "")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

// Check the exported schema's structural assertions against actual CLI output.
// This test helper is deliberately not an independent model-answer validator.
fn matches(schema: &Value, value: &Value, root: &Value) -> bool {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return matches(
            root.pointer(reference.strip_prefix('#').unwrap()).unwrap(),
            value,
            root,
        );
    }
    if let Some(constant) = schema.get("const")
        && constant != value
    {
        return false;
    }
    if let Some(choices) = schema.get("enum").and_then(Value::as_array)
        && !choices.contains(value)
    {
        return false;
    }
    let is_type = |name: &str| match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_u64() || value.is_i64(),
        "number" => value.is_number(),
        "null" => value.is_null(),
        _ => panic!("unknown schema type {name}"),
    };
    if let Some(kind) = schema.get("type") {
        let valid = kind.as_str().map(is_type).unwrap_or_else(|| {
            kind.as_array()
                .unwrap()
                .iter()
                .any(|k| is_type(k.as_str().unwrap()))
        });
        if !valid {
            return false;
        }
    }
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
        && value.as_f64().is_some_and(|n| n < minimum)
    {
        return false;
    }
    if let Some(text) = value.as_str() {
        if schema["pattern"] == "[=\\u0000]" && !text.contains(['=', '\0']) {
            return false;
        }
        if schema["pattern"] == r"[\u0000-\u001f\u007f-\u009f]"
            && !text.chars().any(char::is_control)
        {
            return false;
        }
        if schema["pattern"] == r"^[ -~]*[!-~][ -~]*(?![\s\S])"
            && (text.trim().is_empty() || !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)))
        {
            return false;
        }
        if schema
            .get("minLength")
            .and_then(Value::as_u64)
            .is_some_and(|n| text.chars().count() < n as usize)
        {
            return false;
        }
        if schema
            .get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|n| text.chars().count() > n as usize)
        {
            return false;
        }
    }
    if let Some(object) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array)
            && required
                .iter()
                .any(|k| !object.contains_key(k.as_str().unwrap()))
        {
            return false;
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        for (key, field) in object {
            if let Some(property) = properties.and_then(|p| p.get(key)) {
                if !matches(property, field, root) {
                    return false;
                }
            } else if let Some(additional) = schema.get("additionalProperties")
                && (additional == &Value::Bool(false)
                    || (additional.is_object() && !matches(additional, field, root)))
            {
                return false;
            }
            if let Some(names) = schema.get("propertyNames")
                && !matches(names, &Value::String(key.clone()), root)
            {
                return false;
            }
        }
    }
    if let (Some(items), Some(values)) = (schema.get("items"), value.as_array())
        && values.iter().any(|v| !matches(items, v, root))
    {
        return false;
    }
    for keyword in ["allOf", "anyOf", "oneOf"] {
        if let Some(branches) = schema.get(keyword).and_then(Value::as_array) {
            let count = branches.iter().filter(|s| matches(s, value, root)).count();
            if match keyword {
                "allOf" => count != branches.len(),
                "anyOf" => count == 0,
                _ => count != 1,
            } {
                return false;
            }
        }
    }
    if let Some(negated) = schema.get("not")
        && matches(negated, value, root)
    {
        return false;
    }
    if let Some(condition) = schema.get("if") {
        let branch = if matches(condition, value, root) {
            "then"
        } else {
            "else"
        };
        if let Some(selected) = schema.get(branch)
            && !matches(selected, value, root)
        {
            return false;
        }
    }
    true
}

#[test]
fn schema_exports_are_offline_embedded_documents() {
    for (name, bundled) in [
        (
            "request",
            include_str!("../schemas/run-request.schema.json"),
        ),
        ("result", include_str!("../schemas/run-result.schema.json")),
        ("trace", include_str!("../schemas/trace.schema.json")),
        (
            "trace-summary",
            include_str!("../schemas/trace-summary.schema.json"),
        ),
    ] {
        let schema = exported(name);
        assert_eq!(schema, serde_json::from_str::<Value>(bundled).unwrap());
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
    }
    let request = exported("request");
    assert!(
        matches(&request, &json!({"schema_version":1}), &request),
        "profiles may be partial"
    );
    assert!(!matches(
        &request,
        &json!({"schema_version":1,"provider":null}),
        &request
    ));
    assert!(matches(
        &request,
        &json!({"schema_version":1,"net":true}),
        &request
    ));
    for invalid in [json!("true"), json!(null)] {
        assert!(!matches(
            &request,
            &json!({"schema_version":1,"net":invalid}),
            &request
        ));
    }
    let invalid = Command::new(env!("CARGO_BIN_EXE_due"))
        .args(["schema", "missing"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
}

#[test]
fn result_schema_accepts_saved_v1_without_provenance() {
    let schema = exported("result");
    let mut saved: Value = serde_json::from_str(include_str!(
        "../../../examples/offline-validation/fixtures/approve.result.json"
    ))
    .unwrap();
    assert!(saved.get("provenance").is_none());
    assert!(matches(&schema, &saved, &schema));
    // Optional does not relax the shape when a record supplies provenance.
    saved["provenance"] = json!({"requested":null});
    assert!(!matches(&schema, &saved, &schema));
    // Provenance saved before configured existed stays valid.
    saved["provenance"] = json!({
        "requested":null,
        "reported":{"models":[],"effort":null,"truncated":false}
    });
    assert!(matches(&schema, &saved, &schema));
    for (configured, valid) in [
        (json!({"model":null,"effort":null,"source":null}), true),
        (
            json!({"model":"gpt-6.2-astra","effort":"xhigh","source":"codex_turn_context"}),
            true,
        ),
        (
            json!({"model":"configured","effort":null,"source":"claude_init"}),
            true,
        ),
        (
            json!({"model":null,"effort":"high","source":"codex_thread"}),
            true,
        ),
        (json!({"model":"m","effort":null}), false),
        (json!({"model":"m","effort":null,"source":"guess"}), false),
        (
            json!({"model":"","effort":null,"source":"claude_init"}),
            false,
        ),
        (
            json!({"model":"m","effort":null,"source":"claude_init","extra":1}),
            false,
        ),
    ] {
        saved["provenance"]["configured"] = configured.clone();
        assert_eq!(
            matches(&schema, &saved, &schema),
            valid,
            "configured={configured}"
        );
    }
    saved["provenance"]["configured"] = json!({"model":null,"effort":null,"source":null});
    assert!(matches(&schema, &saved, &schema));
    for (cli, valid) in [
        (json!({"version":null,"source":null}), true),
        (json!({"version":"2.1.332","source":"claude_init"}), true),
        (json!({"version":"0.172.0","source":"codex_version"}), true),
        (
            json!({"version":"0.149.0","source":"codex_user_agent"}),
            true,
        ),
        (json!({"version":null,"source":"claude_init"}), false),
        (json!({"version":"1.2.3","source":null}), false),
        (json!({"version":"1.2.3","source":"guess"}), false),
        (json!({"version":"1.2.3"}), false),
        (json!({"version":"é","source":"claude_init"}), false),
        (json!({"version":"1.2.3\n","source":"codex_version"}), false),
        (
            json!({"version":"x".repeat(65),"source":"claude_init"}),
            false,
        ),
    ] {
        saved["provenance"]["cli"] = cli.clone();
        assert_eq!(matches(&schema, &saved, &schema), valid, "cli={cli}");
    }
}

#[test]
fn result_schema_covers_plans_and_input_errors_and_rejects_broken_presence() {
    let schema = exported("result");
    for args in [
        vec![
            "run",
            "--provider",
            "codex",
            "--prompt",
            "hello",
            "--output",
            "json",
            "--dry-run",
        ],
        vec![
            "run",
            "--request",
            "/nonexistent-due-contract-request",
            "--output",
            "json",
        ],
        vec![
            "run",
            "--provider",
            "codex",
            "-p",
            "test",
            "--access",
            "read",
            "--net",
            "--output",
            "json",
            "--dry-run",
        ],
    ] {
        let output = support::due_command().args(args).output().unwrap();
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(result["provenance"].is_object());
        assert!(result.get("resume_check").is_none());
        assert!(matches(&schema, &result, &schema), "result={result}");
        let mut broken = result.clone();
        broken["structured_output_present"] = json!(false);
        broken["structured_output"] = json!({"unexpected":true});
        assert!(!matches(&schema, &broken, &schema));
        let mut broken = result.clone();
        broken
            .as_object_mut()
            .unwrap()
            .remove("answer_schema_validation");
        assert!(!matches(&schema, &broken, &schema));
        broken = result;
        broken["answer_schema_validation"] = json!("validated");
        assert!(!matches(&schema, &broken, &schema));
    }
}

#[cfg(unix)]
#[test]
fn actual_success_failure_and_trace_records_match_exported_contracts() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let result_schema = exported("result");
    let trace_schema = exported("trace");
    let summary_schema = exported("trace-summary");
    for provider in ["claude", "codex"] {
        for mode in ["success", "failure_null", "missing"] {
            let dir = tempfile::tempdir().unwrap();
            let binary = dir.path().join("schema-provider");
            fs::write(&binary, include_bytes!("fixtures/schema-agent.sh")).unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
            let answer_schema = dir.path().join("answer.json");
            fs::write(&answer_schema, "true").unwrap();
            fs::write(
                dir.path().join("schema-check.json"),
                json!({"schema_version": 1, "provider": provider, "instructions": "Review café"})
                    .to_string(),
            )
            .unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_due"))
                .env_clear()
                .env(
                    "DUE_TEST_MANAGED_SETTINGS",
                    dir.path().join("managed-settings.json"),
                )
                .current_dir(dir.path())
                .env("PATH", "/usr/bin:/bin")
                .env("TMPDIR", dir.path())
                .env("HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path())
                .env("DUE_PROFILES_DIR", dir.path())
                .env("FIXTURE_TOKEN", "synthetic")
                .args([
                    "run",
                    "--profile",
                    "schema-check",
                    "--prompt",
                    "hello",
                    "--output",
                    "json",
                    "--trace=json",
                    "--access",
                    "read",
                    "--net",
                    "--env",
                    "MISSING",
                    "--binary",
                ])
                .arg(&binary)
                .arg("--schema")
                .arg(&answer_schema)
                .args(["--correlation-id", "schema-check"])
                .env("DUE_SCHEMA_DIR", dir.path())
                .env("DUE_SCHEMA_PROVIDER", provider)
                .env("DUE_SCHEMA_MODE", mode)
                .env("DUE_SCHEMA_PAYLOAD", "null")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(
                matches(&result_schema, &result, &result_schema),
                "{provider}/{mode}: {result}"
            );
            assert_eq!(result["structured_output_present"], mode != "missing");
            assert_eq!(result["correlation_id"], "schema-check");
            assert_eq!(result["env"]["removed"], json!(["FIXTURE_TOKEN"]));
            assert_eq!(result["env"]["not_set"], json!(["MISSING"]));
            let trace_text = String::from_utf8(output.stderr).unwrap();
            for line in trace_text.lines() {
                let record: Value = serde_json::from_str(line).unwrap();
                assert!(matches(&trace_schema, &record, &trace_schema), "{record}");
                if record["event"] == "run_started" {
                    assert_eq!(record["correlation_id"], "schema-check");
                    assert_eq!(record["profile"], "schema-check");
                } else {
                    let mut misplaced = record.clone();
                    misplaced["correlation_id"] = json!("schema-check");
                    assert!(!matches(&trace_schema, &misplaced, &trace_schema));
                    let mut misplaced = record.clone();
                    misplaced["profile"] = json!("schema-check");
                    assert!(!matches(&trace_schema, &misplaced, &trace_schema));
                }
                if record["event"] == "prompt_ready" {
                    assert_eq!(record["instructions_bytes"], "Review café".len());
                    assert_eq!(record["prompt_bytes"], "Review café\n\nhello".len());
                } else {
                    let mut misplaced = record.clone();
                    misplaced["instructions_bytes"] = json!(1);
                    assert!(!matches(&trace_schema, &misplaced, &trace_schema));
                }
                let mut leaked = record;
                leaked["prompt"] = json!("content");
                assert!(!matches(&trace_schema, &leaked, &trace_schema));
            }
            let path = dir.path().join("trace.jsonl");
            fs::write(&path, trace_text).unwrap();
            let summarized = Command::new(env!("CARGO_BIN_EXE_due"))
                .env_clear()
                .args(["trace", "summarize"])
                .arg(path)
                .args(["--output", "json"])
                .output()
                .unwrap();
            assert!(summarized.status.success());
            let summary: Value = serde_json::from_slice(&summarized.stdout).unwrap();
            assert!(
                matches(&summary_schema, &summary, &summary_schema),
                "{summary}"
            );
            assert_eq!(summary["runs"][0]["status"], result["status"]);
        }
    }
}

#[test]
fn intake_errors_match_the_trace_contract_without_run_ids() {
    let schema = exported("trace");
    let directory = tempfile::tempdir().unwrap();
    let trace = directory.path().join("stderr.jsonl");
    let profile = directory.path().join("profile.json");
    std::fs::write(&profile, r#"{"schema_version":1,"provider":"codex"}"#).unwrap();
    for (provider, request, expected) in [
        (None, "missing.json", None),
        (Some("claude"), "missing.json", Some("claude")),
        (None, "profile.json", Some("codex")),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
        command
            .env_clear()
            .current_dir(directory.path())
            .env("PATH", "")
            .args(["run", "--request", request, "--trace=json"]);
        if let Some(provider) = provider {
            command.args(["--provider", provider]);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        let record: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert!(matches(&schema, &record, &schema), "{record}");
        assert_eq!(record["event"], "run_error");
        assert_eq!(record.get("provider").and_then(Value::as_str), expected);
        assert!(record.get("run_id").is_none() && record.get("seq").is_none());
        assert_eq!(record["error_kind"], "invalid_input");
        std::fs::write(&trace, output.stderr).unwrap();
        let summary = Command::new(env!("CARGO_BIN_EXE_due"))
            .env_clear()
            .args(["trace", "summarize"])
            .arg(&trace)
            .args(["--output", "json"])
            .output()
            .unwrap();
        assert!(summary.status.success());
        let summary: Value = serde_json::from_slice(&summary.stdout).unwrap();
        assert_eq!(summary["records"], 1);
        assert_eq!(summary["runs"], json!([]));
    }
}

#[test]
fn rejected_intake_preserves_known_schema_intent_without_guessing_from_broken_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let malformed = dir.path().join("broken.json");
    std::fs::write(
        &malformed,
        r#"{"schema_version":1,"schema":"answer.json",broken"#,
    )
    .unwrap();
    for path in [dir.path().join("missing.json"), malformed] {
        for explicit in [false, true] {
            let mut command = support::due_command();
            command
                .args(["run", "--request"])
                .arg(&path)
                .args(["--output", "json"]);
            if explicit {
                command.args(["--schema", "answer.json"]);
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(2));
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(result["provider"].is_null());
            assert_eq!(
                result["answer_schema_validation"],
                if explicit {
                    "not_performed"
                } else {
                    "not_resolved"
                }
            );
            assert_eq!(result["structured_output_present"], false);
        }
    }
}

#[test]
fn trace_summary_contract_covers_empty_trace_and_both_error_kinds() {
    let schema = exported("trace-summary");
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.jsonl");
    let malformed = dir.path().join("malformed.jsonl");
    std::fs::write(&empty, "").unwrap();
    std::fs::write(&malformed, "not JSON\n").unwrap();
    for (path, exit, kind) in [
        (empty, 0, None),
        (malformed, 2, Some("invalid_input")),
        (dir.path().join("missing.jsonl"), 1, Some("io")),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_due"))
            .args(["trace", "summarize"])
            .arg(path)
            .args(["--output", "json"])
            .env("PATH", "")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(exit));
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(matches(&schema, &value, &schema), "{value}");
        if let Some(kind) = kind {
            assert_eq!(value["error"]["kind"], kind);
        } else {
            assert_eq!(value["records"], 0);
            assert_eq!(value["runs"], json!([]));
        }
    }
}

#[test]
fn request_access_and_planned_environment_have_version_one_schemas() {
    let request = exported("request");
    let env_mode = &request["properties"]["env_mode"];
    assert!(env_mode.get("default").is_none());
    assert_eq!(env_mode["enum"], json!(["filter", "allowlist"]));
    for access in ["read", "edit", "", "write"] {
        assert_eq!(
            matches(
                &request,
                &json!({"schema_version":1, "access":access}),
                &request
            ),
            matches!(access, "read" | "edit")
        );
    }
    for (env, accepted) in [
        (json!(["BUILD_TOKEN", "custom.setting"]), true),
        (json!([]), true),
        (json!(["NAME=value"]), false),
        (json!(["NAME\0"]), false),
        (json!([""]), false),
        (json!("BUILD_TOKEN"), false),
    ] {
        let value = json!({"schema_version":1, "access":"read", "env":env});
        assert_eq!(matches(&request, &value, &request), accepted, "{value}");
    }
    let result = exported("result");
    let schema = &result["properties"]["invocation"];
    let mut invocation = json!({"args":[], "binary":"claude", "cwd":"/", "stdin_bytes":2});
    assert!(matches(schema, &invocation, &result));
    invocation["profile"] = json!("review_FAST-1");
    assert!(matches(schema, &invocation, &result));
    invocation["instructions_bytes"] = json!(1);
    assert!(matches(schema, &invocation, &result));
    invocation["instructions_bytes"] = json!(0);
    assert!(!matches(schema, &invocation, &result));
    invocation["instructions_bytes"] = json!(1);
    invocation["env"] =
        json!({"set":{"CLAUDE_CODE_DISABLE_AUTO_MEMORY":"1"}, "removed":["CLAUDECODE"]});
    assert!(matches(schema, &invocation, &result));
    invocation["env"]["passed"] = json!(["BUILD_TOKEN"]);
    invocation["env"]["not_set"] = json!(["OPTIONAL_TOKEN"]);
    invocation["env"]["cloud_auth"] = json!([{
        "switch": "CLAUDE_CODE_USE_BEDROCK",
        "pass": ["AWS_SESSION_TOKEN"]
    }]);
    assert!(matches(schema, &invocation, &result));
    let report = &result["properties"]["env"];
    assert!(matches(report, &invocation["env"], &result));
    for invalid in [
        json!({"set":{}}),
        json!({"removed":[]}),
        json!({"set":{"X":1},"removed":[]}),
        json!({"set":{},"removed":{"X":"value"}}),
        json!({"set":{},"removed":[],"passed":{"X":"value"}}),
        json!({"set":{},"removed":[],"not_set":[5]}),
        json!({"set":{},"removed":[],"cloud_auth":[{"switch":"unknown","pass":["AWS_SESSION_TOKEN"]}]}),
        json!({"set":{},"removed":[],"cloud_auth":[{"switch":"CLAUDE_CODE_USE_VERTEX","pass":["X"],"value":"private"}]}),
    ] {
        invocation["env"] = invalid;
        assert!(!matches(schema, &invocation, &result));
    }
}

#[test]
fn request_schema_accepts_optional_instruction_strings() {
    let schema = exported("request");
    assert!(matches(&schema, &json!({"schema_version": 1}), &schema));
    for (instructions, accepted) in [
        (json!("Review carefully.\nUse UTF-8."), true),
        (Value::Null, false),
        (json!(123), false),
        (json!(["Review carefully."]), false),
    ] {
        let request = json!({"schema_version": 1, "instructions": instructions});
        assert_eq!(matches(&schema, &request, &schema), accepted, "{request}");
    }
}

#[test]
fn resume_check_outcomes_have_version_one_schemas() {
    let request = exported("request");
    for (mode, accepted) in [
        (json!("enforce"), true),
        (json!("require"), true),
        (json!("skip"), true),
        (json!("unknown"), false),
        (json!(null), false),
        (json!(true), false),
    ] {
        let value = json!({"schema_version":1, "resume_check":mode});
        assert_eq!(matches(&request, &value, &request), accepted, "{value}");
    }
    let result = exported("result");
    let check = &result["properties"]["resume_check"];
    for value in [
        json!({"outcome":"clear"}),
        json!({"outcome":"refused","reason":"open-elsewhere","state":"idle","holder":"tui"}),
        json!({"outcome":"refused","reason":"turn-open","state":"working"}),
        json!({"outcome":"not_found"}),
        json!({"outcome":"unavailable","detail":"run ps: permission denied"}),
        json!({"outcome":"skipped"}),
    ] {
        assert!(matches(check, &value, &result), "{value}");
    }
    for invalid in [
        json!(null),
        json!({"outcome":"skipped","holder":"tui"}),
        json!({"outcome":"clear","reason":"turn-open"}),
        json!({"outcome":"refused","state":"working"}),
        json!({"outcome":"refused","reason":"turn-open"}),
        json!({"outcome":"refused","reason":"turn_open","state":"working"}),
        json!({"outcome":"unavailable"}),
        json!({"outcome":"unavailable","detail":"no ps","state":"idle"}),
    ] {
        assert!(!matches(check, &invalid, &result), "{invalid}");
    }
    let trace = exported("trace");
    for kind in ["session_busy", "resume_unverified"] {
        let error = json!({"kind":kind,"message":"cannot resume","provider_exit_code":null});
        assert!(matches(&result["$defs"]["error"], &error, &result));
        assert!(matches(
            &trace["properties"]["error_kind"],
            &error["kind"],
            &trace
        ));
    }
}
