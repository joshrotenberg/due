#![cfg(unix)]

use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

fn fixture(directory: &std::path::Path) -> std::path::PathBuf {
    let binary = directory.join("provenance-provider");
    // An immutable executable avoids cross-thread fork/exec races with a fresh
    // copied file's writable descriptor, including ETXTBSY on Linux.
    symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/provenance-agent.py"),
        &binary,
    )
    .unwrap();
    binary
}

fn result(command: &mut Command, code: i32) -> Value {
    let output = command.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn provenance_run_merges_requests_and_preserves_reports_and_failures() {
    for provider in ["claude", "codex"] {
        let directory = tempfile::tempdir().unwrap();
        let binary = fixture(directory.path());
        let profile = directory.path().join("profile.json");
        fs::write(
            &profile,
            json!({"schema_version":1,"provider":provider,
            "model":"profile-alias","effort":"low"})
            .to_string(),
        )
        .unwrap();
        for traced in [false, true] {
            for prompt in ["reported", "unknown", "fail"] {
                let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
                command
                    .args(["run", "--request"])
                    .arg(&profile)
                    .args([
                        "--prompt",
                        prompt,
                        "--model",
                        "requested-alias",
                        "--effort",
                        "high",
                        "--output",
                        "json",
                        "--binary",
                    ])
                    .arg(&binary);
                if traced {
                    command.arg("--trace=json");
                }
                let value = result(&mut command, if prompt == "fail" { 1 } else { 0 });
                assert_eq!(
                    value["provenance"]["requested"],
                    json!({"model":"requested-alias","effort":"high"})
                );
                let expected = if provider == "claude" && prompt != "unknown" {
                    json!(["native-a", "native-b"])
                } else {
                    json!([])
                };
                assert_eq!(
                    value["provenance"]["reported"],
                    json!({"models":expected,"effort":null,"truncated":false})
                );
                assert_eq!(value["session_id"], "native-id");
                if prompt == "fail" {
                    assert_eq!(value["status"], "failed");
                    assert_eq!(value["error"]["provider_exit_code"], 9);
                    assert_eq!(value["text"], "partial");
                } else {
                    assert_eq!(value["status"], "succeeded");
                    assert_eq!(value["text"], "");
                }
            }
        }
    }
}

#[test]
fn provenance_planned_defaults_pre_spawn_failures_and_rejected_intake() {
    let directory = tempfile::tempdir().unwrap();
    for provider in ["claude", "codex"] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
        command
            .args([
                "run",
                "--provider",
                provider,
                "--prompt",
                "unknown",
                "--output",
                "json",
                "--binary",
            ])
            .arg(directory.path().join("absent-provider"));
        let value = result(&mut command, 127);
        assert_eq!(
            value["provenance"],
            json!({
                "requested":{"model":null,"effort":null},
                "reported":{"models":[],"effort":null,"truncated":false}
            })
        );
        command.args(["--model", "alias", "--effort", "medium", "--dry-run"]);
        let value = result(&mut command, 0);
        assert_eq!(value["status"], "planned");
        assert_eq!(
            value["provenance"]["requested"],
            json!({"model":"alias","effort":"medium"})
        );
        assert_eq!(value["provenance"]["reported"]["models"], json!([]));
        command
            .arg("--cwd")
            .arg(directory.path().join("missing-directory"));
        let value = result(&mut command, 2);
        assert_eq!(value["status"], "failed");
        assert_eq!(value["provenance"]["requested"]["model"], "alias");
    }
    let value = result(
        Command::new(env!("CARGO_BIN_EXE_due"))
            .args(["run", "--request"])
            .arg(directory.path().join("missing-request"))
            .args(["--model", "alias", "--effort", "high", "--output", "json"]),
        2,
    );
    assert!(value["provider"].is_null());
    assert!(value["provenance"]["requested"].is_null());
}
