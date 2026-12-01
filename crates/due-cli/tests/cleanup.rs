#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Child, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

const PROVIDERS: [&str; 2] = ["claude", "codex"];
const POLL: Duration = Duration::from_millis(20);
const PID_FILES: [&str; 3] = ["tool.pid", "intermediate.pid", "provider.pid"];

struct Run {
    child: Option<Child>,
    root: tempfile::TempDir,
}

impl Run {
    fn start(provider: &str, detach: bool, wait: bool, extra: &[&str], unavailable: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("fake-provider");
        fs::write(&executable, include_str!("fixtures/cleanup-agent.py")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut command = support::due_command();
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("FIXTURE_PROVIDER", provider)
            .env("FIXTURE_DETACH", detach.to_string())
            .env("FIXTURE_WAIT", wait.to_string())
            .env("DUE_TEST_STOP_GRACE_MS", "250")
            .current_dir(root.path())
            .args(["run", "--provider", provider, "--prompt", "test"])
            .args(["--output", "json", "--binary"])
            .arg(executable)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if unavailable {
            command.env("DUE_TEST_PROCESS_LIST_UNAVAILABLE", "1");
        }
        Self {
            child: Some(command.spawn().unwrap()),
            root,
        }
    }

    fn cancel(&mut self) {
        let child = self.child.as_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !self.root.path().join("ready").exists() {
            assert!(child.try_wait().unwrap().is_none(), "Due exited early");
            assert!(Instant::now() < deadline, "fixture did not become ready");
            thread::sleep(POLL);
        }
        let pid = i32::try_from(child.id()).unwrap();
        // SAFETY: The Child handle identifies the live Due test process.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    }

    fn output(&mut self) -> Output {
        let child = self.child.as_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "Due did not settle");
            thread::sleep(POLL);
        }
        self.child.take().unwrap().wait_with_output().unwrap()
    }

    fn tool_pid(&self) -> i32 {
        fs::read_to_string(self.root.path().join("tool.pid"))
            .unwrap()
            .parse()
            .unwrap()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        for file in PID_FILES {
            let path = self.root.path().join(file);
            if fs::File::create_new(&path).is_err()
                && let Ok(contents) = fs::read_to_string(&path)
                && let Ok(pid) = contents.parse::<i32>()
                && pid > 0
            {
                // SAFETY: Only this fixture can publish a positive PID here.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

fn result(output: &Output, exit_code: i32, status: &str) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["status"], status, "{result}");
    result
}

fn assert_trace(output: &Output, result: &Value) {
    let records: Vec<Value> = std::str::from_utf8(&output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let spawned = records
        .iter()
        .find(|line| line["event"] == "process_started")
        .unwrap();
    let cleanup: Vec<_> = records
        .iter()
        .filter(|line| line["event"] == "cleanup")
        .collect();
    assert_eq!(cleanup.len(), 1);
    let finished = records.last().unwrap();
    assert_eq!(finished["event"], "run_finished");
    assert!(spawned["seq"].as_u64() < cleanup[0]["seq"].as_u64());
    assert!(cleanup[0]["seq"].as_u64() < finished["seq"].as_u64());
    for (field, value) in result["cleanup"].as_object().unwrap() {
        assert_eq!(&cleanup[0][field], value, "{field}");
    }
}

fn assert_leftover(run: &Run, result: &Value) {
    let pid = run.tool_pid();
    assert!(pid > 0);
    // SAFETY: Signal zero checks existence without changing the process.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    let cleanup = &result["cleanup"];
    assert_eq!(cleanup["state"], "leftovers", "{result}");
    assert_eq!(cleanup["tracking_truncated"], false);
    assert_eq!(cleanup["leftovers_truncated"], false);
    let leftovers = cleanup["leftovers"].as_array().unwrap();
    let process = leftovers.iter().find(|item| item["pid"] == pid).unwrap();
    assert_ne!(process["pgid"], pid);
    assert!(process["pgid"].as_i64().unwrap() > 0);
    assert!(
        process["name"].as_str().unwrap().starts_with("Python")
            || process["name"].as_str().unwrap().starts_with("python")
    );
}

#[test]
fn normal_exit_reports_an_escaped_process_in_result_and_trace() {
    for provider in PROVIDERS {
        let mut run = Run::start(provider, true, false, &["--trace=json"], false);
        let output = run.output();
        let result = result(&output, 0, "succeeded");
        assert_leftover(&run, &result);
        assert_trace(&output, &result);
    }
}

#[test]
fn cancellation_reports_an_escaped_process_without_changing_status() {
    for provider in PROVIDERS {
        let mut run = Run::start(provider, true, true, &[], false);
        run.cancel();
        let output = run.output();
        assert_leftover(&run, &result(&output, 130, "cancelled"));
    }
}

#[test]
fn normal_exit_and_cancellation_report_clean_when_children_exit() {
    for provider in PROVIDERS {
        for (cancel, code, status) in [(false, 0, "succeeded"), (true, 130, "cancelled")] {
            let mut run = Run::start(provider, false, cancel, &["--trace=json"], false);
            if cancel {
                run.cancel();
            }
            let output = run.output();
            let result = result(&output, code, status);
            assert_eq!(result["cleanup"]["state"], "clean", "{result}");
            assert_eq!(result["cleanup"]["leftovers"], serde_json::json!([]));
            if !cancel {
                assert!(result["cleanup"]["tracked"].as_u64().unwrap() >= 2);
            }
            assert_trace(&output, &result);
        }
    }
}

#[test]
fn deadline_reports_cleanup_and_preserves_timeout_status() {
    let mut run = Run::start("codex", false, true, &["--timeout=1s"], false);
    let output = run.output();
    let result = result(&output, 124, "timed_out");
    assert_eq!(result["error"]["kind"], "timeout");
    assert_eq!(result["cleanup"]["state"], "clean", "{result}");
}

#[test]
fn process_listing_failure_reports_unavailable() {
    let mut run = Run::start("claude", false, false, &["--trace=json"], true);
    let output = run.output();
    let result = result(&output, 0, "succeeded");
    assert_eq!(result["cleanup"]["state"], "unavailable", "{result}");
    assert_eq!(result["cleanup"]["leftovers"], serde_json::json!([]));
    assert_trace(&output, &result);
}
