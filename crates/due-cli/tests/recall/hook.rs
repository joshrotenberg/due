use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

fn hook(input: &[u8], provider: Option<&str>, depth: Option<&str>) -> Output {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join("legacy");
    let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
    command
        .args(["recall", "hook", "session-start"])
        .env_clear()
        .env("HOME", root.path())
        .env("DUE_RECALL_HOME", &legacy)
        .env("TROVADOR_HOME", &legacy)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(depth) = depth {
        command.env("DUE_WORKER_DEPTH", depth);
    }
    if let Some(provider) = provider {
        command.args(["--provider", provider]);
    }
    let mut child = command.spawn().unwrap();
    if let Err(error) = child.stdin.take().unwrap().write_all(input) {
        // The reader can exit after reaching its input cap.
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
        assert!(depth.is_some() || input.len() > 1024 * 1024);
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(!legacy.exists());
    output
}

#[test]
fn session_start_prints_context_for_both_hosts() {
    for (provider, id, extra, explicit) in [
        (
            "claude",
            "27d1f434-b559-4583-8026-7c2ba30ac060",
            serde_json::json!({"transcript_path":"/fixture/.claude/projects/-w/s.jsonl", "cwd":"/w", "source":"startup"}),
            None,
        ),
        (
            "codex",
            "01a007a0-134e-70e2-84e5-a19ae6996317",
            serde_json::json!({"transcript_path":"/fixture/.codex/sessions/rollout.jsonl","cwd":"/w","source":"resume"}),
            None,
        ),
        (
            "codex",
            "01a007a0-134e-70e2-84e5-a19ae6996317",
            serde_json::json!({"transcript_path":"/custom/rollout.jsonl","cwd":"/w"}),
            Some("codex"),
        ),
    ] {
        let mut payload = extra;
        payload["hook_event_name"] = "SessionStart".into();
        payload["session_id"] = id.into();
        let result = hook(payload.to_string().as_bytes(), explicit, None);
        let json: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let output = &json["hookSpecificOutput"];
        assert_eq!(output["hookEventName"], "SessionStart");
        let context = output["additionalContext"].as_str().unwrap();
        assert!(context.contains(&format!("{provider} session {id}")));
        assert!(context.contains(&format!("--exclude-session {id} --include-active")));
        assert!(context.contains("due recall search"));
        assert!(context.contains(&format!("exclude_session=\"{id}\" and include_active=true")));
        assert!(context.contains("recall_search"));
    }
}

#[test]
fn session_start_is_silent_inside_a_worker() {
    let input = br#"{"session_id":"hook-fixture","hook_event_name":"SessionStart"}"#;
    assert!(hook(input, None, Some("1")).stdout.is_empty());
    for depth in ["0", "invalid"] {
        assert!(!hook(input, None, Some(depth)).stdout.is_empty());
    }
}

#[test]
fn invalid_session_start_payloads_exit_successfully_without_output() {
    for input in [
        &b""[..],
        b"{bad",
        b"{}",
        br#"{"session_id":" "}"#,
        br#"{"session_id":"valid-id","hook_event_name":"Stop"}"#,
        b"\xff",
    ] {
        assert!(hook(input, None, None).stdout.is_empty());
    }
}

#[test]
fn oversized_valid_session_start_payload_is_ignored() {
    let payload = serde_json::json!({
        "session_id": "27d1f434-b559-4583-8026-7c2ba30ac060",
        "hook_event_name": "SessionStart",
        "padding": "x".repeat(1024 * 1024)
    });
    assert!(
        hook(payload.to_string().as_bytes(), None, None)
            .stdout
            .is_empty()
    );
}
