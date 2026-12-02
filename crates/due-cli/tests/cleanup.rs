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
    child_start: Option<(u64, u64)>,
    root: tempfile::TempDir,
}

impl Run {
    fn start(provider: &str, mode: &str, extra: &[&str]) -> Self {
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
            .env("FIXTURE_MODE", mode)
            .env(
                "DUE_TEST_STOP_GRACE_MS",
                if mode == "stop" { "3000" } else { "250" },
            )
            .current_dir(root.path())
            .args(["run", "--provider", provider, "--prompt", "test"])
            .args(["--output", "json", "--binary"])
            .arg(executable)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match mode {
            "unavailable" => {
                command.env("DUE_TEST_PROCESS_LIST_UNAVAILABLE", "1");
            }
            "escape" | "clean" => {
                command.env("DUE_TEST_CLEANUP_SYNC", "sample");
            }
            "late" | "stop" | "stall" => {
                command.env("DUE_TEST_CLEANUP_SYNC", mode);
            }
            _ => {}
        }
        let child = command.spawn().unwrap();
        let child_start = start_time(child.id() as i32);
        Self {
            child: Some(child),
            child_start,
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

    fn pid(&self, file: &str) -> i32 {
        recorded_process(&fs::read_to_string(self.root.path().join(file)).unwrap())
            .unwrap()
            .0
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        for file in PID_FILES {
            // Seal every path so a fork still in flight cannot publish later.
            let _ = fs::File::create_new(self.root.path().join(file));
        }
        if let Some(child) = &mut self.child {
            // An unreaped owned Child also reserves its PID if inspection was denied.
            if child.try_wait().is_ok_and(|status| status.is_none())
                && self
                    .child_start
                    .is_none_or(|start| start_time(child.id() as i32) == Some(start))
            {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        for file in PID_FILES {
            if let Ok(contents) = fs::read_to_string(self.root.path().join(file))
                && let Some((pid, start)) = recorded_process(&contents)
                && start_time(pid) == Some(start)
            {
                // SAFETY: The positive PID still has the fixture's recorded start time.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

fn recorded_process(contents: &str) -> Option<(i32, (u64, u64))> {
    let mut fields = contents.split_ascii_whitespace();
    let pid = fields.next()?.parse().ok()?;
    let start = (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
    (pid > 0).then_some((pid, start))
}

#[cfg(target_os = "linux")]
fn start_time(pid: i32) -> Option<(u64, u64)> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let end_of_name = stat.iter().rposition(|&byte| byte == b')')?;
    let start = std::str::from_utf8(&stat[end_of_name + 1..])
        .ok()?
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    Some((start, 0))
}

#[cfg(target_os = "macos")]
fn start_time(pid: i32) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: A full write to a buffer of the advertised size initializes it.
    unsafe {
        (libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) == size)
            .then(|| {
                let info = info.assume_init();
                (info.pbi_start_tvsec, info.pbi_start_tvusec)
            })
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

fn assert_leftover(run: &Run, result: &Value) -> Value {
    let pid = run.pid("tool.pid");
    assert!(pid > 0);
    // SAFETY: Signal zero checks existence without changing the process.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    let cleanup = &result["cleanup"];
    assert_eq!(cleanup["state"], "leftovers", "{result}");
    assert_eq!(cleanup["tracking_truncated"], false);
    assert_eq!(cleanup["leftovers_truncated"], false);
    let leftovers = cleanup["leftovers"].as_array().unwrap();
    let process = leftovers.iter().find(|item| item["pid"] == pid).unwrap();
    assert_eq!(process["verified"], true);
    assert_ne!(process["pgid"], pid);
    assert!(process["pgid"].as_i64().unwrap() > 0);
    assert!(
        process["name"].as_str().unwrap().starts_with("Python")
            || process["name"].as_str().unwrap().starts_with("python")
    );
    assert!(
        leftovers
            .iter()
            .all(|item| item["pid"] != run.pid("provider.pid"))
    );
    process.clone()
}

#[test]
fn normal_exit_reports_an_escaped_process_in_result_and_trace() {
    for provider in PROVIDERS {
        let mut run = Run::start(provider, "escape", &["--trace=json"]);
        let output = run.output();
        let result = result(&output, 0, "succeeded");
        assert_leftover(&run, &result);
        assert_trace(&output, &result);
    }
}

#[test]
fn cancellation_reports_an_escaped_process_without_changing_status() {
    for provider in PROVIDERS {
        let mut run = Run::start(provider, "stop", &[]);
        run.cancel();
        let output = run.output();
        assert!(
            run.root.path().join("tool-sampled").exists(),
            "the stop scan must observe the tool before its parent exits"
        );
        assert_leftover(&run, &result(&output, 130, "cancelled"));
    }
}

#[test]
fn normal_exit_and_cancellation_report_clean_when_children_exit() {
    for provider in PROVIDERS {
        for (cancel, code, status) in [(false, 0, "succeeded"), (true, 130, "cancelled")] {
            let mut run = Run::start(
                provider,
                if cancel { "wait" } else { "clean" },
                &["--trace=json"],
            );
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
    let mut run = Run::start("codex", "wait", &["--timeout=1s"]);
    let output = run.output();
    let result = result(&output, 124, "timed_out");
    assert_eq!(result["error"]["kind"], "timeout");
    assert_eq!(result["cleanup"]["state"], "clean", "{result}");
    assert!(result["cleanup"]["tracked"].as_u64().unwrap() >= 1);
}

#[test]
fn process_listing_failure_reports_unavailable() {
    let mut run = Run::start("claude", "unavailable", &["--trace=json"]);
    let output = run.output();
    let result = result(&output, 0, "succeeded");
    assert_eq!(result["cleanup"]["state"], "unavailable", "{result}");
    assert_eq!(result["cleanup"]["leftovers"], serde_json::json!([]));
    assert_trace(&output, &result);
}

#[test]
fn final_listing_discovers_a_same_group_helper_forked_after_the_exit_scan() {
    let mut run = Run::start("codex", "late", &["--trace=json"]);
    let output = run.output();
    let result = result(&output, 0, "succeeded");
    let leftover = assert_leftover(&run, &result);
    assert_eq!(leftover["pgid"], run.pid("provider.pid"));
    assert_trace(&output, &result);
}

#[test]
fn stalled_final_listing_is_bounded_and_cleanup_does_not_reset_trace_idle_time() {
    let mut run = Run::start("claude", "stall", &["--trace=json"]);
    let output = run.output();
    let result = result(&output, 0, "succeeded");
    assert!(run.root.path().join("final-started").exists());
    assert_eq!(result["cleanup"]["state"], "unavailable", "{result}");
    assert!(result["cleanup"]["tracked"].as_u64().unwrap() >= 1);
    assert_trace(&output, &result);
    let records: Vec<Value> = std::str::from_utf8(&output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let cleanup = records
        .iter()
        .find(|line| line["event"] == "cleanup")
        .unwrap();
    let idle = cleanup["idle_ms"].as_u64().unwrap();
    assert!(idle >= 1_000, "{cleanup}");
    assert!(records.last().unwrap()["idle_ms"].as_u64().unwrap() >= idle);
}
