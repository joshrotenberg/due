#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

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
            for prompt in [
                "reported",
                "unknown",
                "no-version",
                "new-session-unversioned",
                "fail",
            ] {
                let mut command = support::due_command();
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
                // Claude's init names the configured model. Codex has no
                // rollout under the absent CODEX_HOME support::due_command sets.
                let configured = if provider == "claude" && prompt != "unknown" {
                    json!({"model":"configured","effort":null,"source":"claude_init"})
                } else {
                    json!({"model":null,"effort":null,"source":null})
                };
                assert_eq!(value["provenance"]["configured"], configured);
                let cli = match (provider, prompt) {
                    ("codex", _) => json!({"version":"0.172.0","source":"codex_version"}),
                    ("claude", "reported" | "fail") => {
                        json!({"version":"2.1.332","source":"claude_init"})
                    }
                    _ => json!({"version":null,"source":null}),
                };
                assert_eq!(value["provenance"]["cli"], cli);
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
        let mut command = support::due_command();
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
                "reported":{"models":[],"effort":null,"truncated":false},
                "configured":{"model":null,"effort":null,"source":null},
                "cli":{"version":null,"source":null}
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
        support::due_command()
            .args(["run", "--request"])
            .arg(directory.path().join("missing-request"))
            .args(["--model", "alias", "--effort", "high", "--output", "json"]),
        2,
    );
    assert!(value["provider"].is_null());
    assert!(value["provenance"]["requested"].is_null());
}

#[test]
fn provenance_codex_probes_once_before_exec_and_ignores_probe_failures() {
    let directory = tempfile::tempdir().unwrap();
    let binary = fixture(directory.path());
    let invocations = directory.path().join("version-invocations");
    for mode in ["dry", "good", "garbage", "fail", "hang", "short-hang"] {
        let mut command = support::due_command();
        command
            .env("FIXTURE_VERSION_MODE", mode)
            .args([
                "run",
                "--provider",
                "codex",
                "--prompt",
                "reported",
                "--output",
                "json",
            ])
            .args(["--access", "edit", "--env", "FIXTURE_VERSION_MODE", "--cwd"])
            .arg(directory.path())
            .arg("--binary")
            .arg(&binary);
        if mode == "dry" {
            command.arg("--dry-run");
        } else if mode == "short-hang" {
            command.args(["--timeout", "2s"]);
        }
        let started = Instant::now();
        let value = result(&mut command, 0);
        if mode == "dry" {
            assert_eq!(value["status"], "planned");
            assert!(!invocations.exists());
            assert!(
                !value["invocation"]["args"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("--version"))
            );
        } else {
            assert_eq!(value["status"], "succeeded", "{mode}");
            assert_eq!(fs::read_to_string(&invocations).unwrap(), "version\nturn\n");
            fs::remove_file(&invocations).unwrap();
        }
        let expected = if mode == "good" {
            json!({"version":"0.172.0","source":"codex_version"})
        } else {
            json!({"version":null,"source":null})
        };
        assert_eq!(value["provenance"]["cli"], expected, "{mode}");
        if matches!(mode, "hang" | "short-hang") {
            let elapsed = started.elapsed();
            let (limit, ceiling) = if mode == "hang" {
                (Duration::from_secs(5), Duration::from_secs(12))
            } else {
                (Duration::from_millis(500), Duration::from_secs(4))
            };
            assert!((limit..ceiling).contains(&elapsed), "{mode}: {elapsed:?}");
            assert!(u128::from(value["duration_ms"].as_u64().unwrap()) >= limit.as_millis());
            let pid = fs::read_to_string(directory.path().join("version-pid"))
                .unwrap()
                .parse::<i32>()
                .unwrap();
            assert!(pid > 0);
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "probe {pid} survived");
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }
    }
}

#[test]
fn provenance_codex_discards_a_successful_probe_when_the_turn_cannot_spawn() {
    for traced in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let binary = fixture(directory.path());
        let mut command = support::due_command();
        command
            .env("FIXTURE_VERSION_MODE", "unlink")
            .args([
                "run",
                "--provider",
                "codex",
                "--prompt",
                "reported",
                "--output",
                "json",
                "--cwd",
            ])
            .arg(directory.path())
            .arg("--binary")
            .arg(&binary);
        if traced {
            command.arg("--trace=json");
        }
        let value = result(&mut command, 127);
        assert_eq!(
            fs::read_to_string(directory.path().join("version-invocations")).unwrap(),
            "version\n"
        );
        assert!(!binary.exists());
        assert_eq!(
            value["provenance"]["cli"],
            json!({"version":null,"source":null})
        );
    }
}

#[test]
fn provenance_codex_run_reads_configuration_from_the_rollout_it_wrote() {
    let directory = tempfile::tempdir().unwrap();
    let binary = fixture(directory.path());
    let codex_home = directory.path().join("codex-home");
    let rollout =
        codex_home.join("sessions/2026/12/01/rollout-2026-12-01T00-00-00-native-id.jsonl");
    let none = json!({"model":null,"effort":null,"source":null});
    let run = |prompt: &str, extra: &[&str], traced: bool| {
        let mut command = support::due_command();
        command
            .env("CODEX_HOME", &codex_home)
            .env(
                "FIXTURE_CODEX_VERSION",
                if extra.contains(&"--resume") {
                    "0.173.0"
                } else {
                    "0.172.0"
                },
            )
            .args([
                "run",
                "--provider",
                "codex",
                "--prompt",
                prompt,
                "--output",
                "json",
                "--binary",
            ])
            .arg(&binary)
            .args(extra);
        if traced {
            command.arg("--trace=json");
        }
        result(&mut command, if prompt.contains("fail") { 1 } else { 0 })
    };
    for traced in [false, true] {
        let _ = fs::remove_dir_all(&codex_home);
        fs::create_dir(&codex_home).unwrap();
        // Ephemeral runs write no rollout and report no configuration.
        let value = run("reported", &["--ephemeral"], traced);
        assert_eq!(value["provenance"]["configured"], none);
        assert!(!rollout.exists());
        // A run that leaves no rollout behind reports none either.
        let value = run("norollout", &[], traced);
        assert_eq!(value["provenance"]["configured"], none);

        let value = run("reported", &[], traced);
        assert_eq!(
            value["provenance"]["cli"],
            json!({"version":"0.172.0","source":"codex_version"})
        );
        assert_eq!(
            value["provenance"]["configured"],
            json!({"model":"rollout-model","effort":"xhigh","source":"codex_turn_context"})
        );
        // Configuration stays apart from per-message evidence.
        assert_eq!(value["provenance"]["reported"]["models"], json!([]));

        let resume = ["--resume", "native-id", "--no-resume-check"];
        // The run's own record is the first after its mark; a later
        // client's record is never attributed to it.
        let value = run("several", &resume, traced);
        assert_eq!(
            value["provenance"]["cli"],
            json!({"version":"0.173.0","source":"codex_version"})
        );
        assert_eq!(
            value["provenance"]["configured"],
            json!({"model":"resumed-model-1","effort":"low","source":"codex_turn_context"})
        );
        // A resume that fails before its turn starts, as on the writer lock,
        // reports nothing, even though another client wrote a record.
        let before = fs::read_to_string(&rollout).unwrap();
        let value = run("lockfail", &resume, traced);
        assert_eq!(value["status"], "failed");
        assert_eq!(value["provenance"]["configured"], none);
        assert!(fs::read_to_string(&rollout).unwrap().len() > before.len());
        // Records from earlier runs are never attributed to a later one.
        let value = run("silent", &resume, traced);
        assert_eq!(value["provenance"]["configured"], none);
        let value = run("malformed", &resume, traced);
        assert_eq!(value["provenance"]["configured"], none);
        // A failed turn still reports the configuration it ran with.
        let value = run("fail", &resume, traced);
        assert_eq!(value["status"], "failed");
        assert_eq!(value["provenance"]["configured"]["model"], "rollout-model");
    }
}
