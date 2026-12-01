//! Session commands against local Claude Code and Codex transcript fixtures.

mod support;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn help_lists_every_session_command() {
    let output = support::due_command()
        .args(["session", "--help"])
        .output()
        .expect("due runs");
    let help = stdout(&output);
    assert_eq!(output.status.code(), Some(0));
    for command in ["list", "show", "last", "follow", "wait"] {
        assert!(help.contains(command), "{help}");
    }
}

const CLAUDE_ID: &str = "f9a6880b-48aa-4aa3-a81b-f6e7f07c8fb1";
const CODEX_ID_1: &str = "01a22497-bb5c-75e3-848e-ac796bcf919b";
const CODEX_ID_2: &str = "01a22498-08ef-7fe2-90db-a865a9d19863";

/// A home directory with one Claude Code session whose turn is open, one
/// Codex session whose turn is closed, and one Codex session with no turn.
/// It is removed when the value is dropped.
struct Machine(TempDir);

impl Machine {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("a test home");
        let write = |path: &str, text: &str| {
            let path = home.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("parents");
            std::fs::write(path, text).expect("a session file");
        };
        write(
            &format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl"),
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Fix the test.\"}}\n",
        );
        write(
            &format!("codex/sessions/2026/11/28/rollout-2026-11-28T15-57-33-{CODEX_ID_1}.jsonl"),
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n\
             {\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
        );
        write(
            &format!("codex/sessions/2026/11/28/rollout-2026-11-28T15-57-53-{CODEX_ID_2}.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{}}\n",
        );
        Machine(home)
    }

    fn home(&self) -> &Path {
        self.0.path()
    }

    fn command(&self, subcommand: &str) -> Command {
        let mut command = self.due();
        command.args(["session", subcommand]);
        command
    }

    fn due(&self) -> Command {
        let mut command = support::due_command();
        command
            .env("CLAUDE_CONFIG_DIR", self.home().join("claude"))
            .env("CODEX_HOME", self.home().join("codex"))
            .env("PILOT_STATE_DIR", self.home().join("pilot"))
            .stdin(Stdio::null());
        command
    }

    fn run(&self, subcommand: &str, args: &[&str]) -> Output {
        self.command(subcommand)
            .args(args)
            .output()
            .expect("due runs")
    }
}

#[cfg(unix)]
mod resume {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{Duration, SystemTime},
    };

    use serde_json::{Value, json};

    use super::{CLAUDE_ID, CODEX_ID_1, Command, Machine, Output, stderr, stdout};

    fn executable(path: &std::path::Path, script: &[u8]) {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(machine: &Machine, provider: &str) -> Command {
        let home = machine.home();
        let binary = home.join("fake-provider");
        executable(&binary, include_bytes!("fixtures/fake-agent.sh"));
        let mut command = machine.due();
        command
            .args(["run", "--provider", provider, "-p", "Continue.", "--binary"])
            .arg(binary)
            .env("PATH", home)
            .env("DUE_TEST_DIR", home)
            .env("DUE_TEST_PROVIDER", provider)
            .env("DUE_TEST_MODE", "success");
        command
    }

    fn run(machine: &Machine, provider: &str, args: &[&str]) -> Output {
        command(machine, provider).args(args).output().unwrap()
    }

    fn result(output: &Output, exit: i32) -> Value {
        assert_eq!(output.status.code(), Some(exit), "{}", stderr(output));
        super::json(output)
    }

    fn started(machine: &Machine) -> bool {
        machine.home().join("argv").exists()
    }

    fn write_holder(machine: &Machine) {
        let sessions = machine.home().join("claude/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let record = json!({
            "sessionId": CLAUDE_ID,
            "pid": 42,
            "procStart": "Sat Nov 28 15:57:33 2026",
            "entrypoint": "cli",
            "status": "idle"
        });
        fs::write(sessions.join("42.json"), record.to_string()).unwrap();
    }

    fn show_claude_holder(machine: &Machine) {
        write_holder(machine);
        executable(
            &machine.home().join("ps"),
            b"#!/bin/sh\nprintf '%s\\n' 'Sat Nov 28 15:57:33 2026'\n",
        );
    }

    fn mark_claude_turn_recent(machine: &Machine) {
        let path = machine
            .home()
            .join(format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl"));
        fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
    }

    #[test]
    fn clear_session_starts_the_provider() {
        let machine = Machine::new();
        let output = run(
            &machine,
            "codex",
            &["--resume", CODEX_ID_1, "--output", "json"],
        );
        let value = result(&output, 0);
        assert_eq!(value["status"], "succeeded");
        assert_eq!(value["resume_check"], json!({"outcome":"clear"}));
        assert!(started(&machine));
    }

    #[test]
    fn require_only_allows_clear_sessions_for_runs_and_plans() {
        for dry_run in [false, true] {
            for (provider, id, outcome, error) in [
                ("codex", CODEX_ID_1, "clear", None),
                ("claude", CLAUDE_ID, "refused", Some("session_busy")),
                ("claude", "unknown", "not_found", Some("resume_unverified")),
                (
                    "claude",
                    CLAUDE_ID,
                    "unavailable",
                    Some("resume_unverified"),
                ),
            ] {
                let machine = Machine::new();
                if outcome == "refused" {
                    show_claude_holder(&machine);
                } else if outcome == "unavailable" {
                    write_holder(&machine);
                }
                let mut command = command(&machine, provider);
                command.args([
                    "--resume",
                    id,
                    "--resume-check",
                    "require",
                    "--output",
                    "json",
                ]);
                if dry_run {
                    command.arg("--dry-run");
                }
                let output = command.output().unwrap();
                let value = result(&output, if error.is_some() { 3 } else { 0 });
                assert_eq!(value["resume_check"]["outcome"], outcome);
                if let Some(kind) = error {
                    assert_eq!(value["status"], "failed");
                    assert_eq!(value["error"]["kind"], kind);
                    assert!(value["error"]["provider_exit_code"].is_null());
                    assert!(value.get("invocation").is_none());
                } else {
                    assert_eq!(
                        value["status"],
                        if dry_run { "planned" } else { "succeeded" }
                    );
                    assert_eq!(value["invocation"].is_object(), dry_run, "{value}");
                }
                if outcome == "refused" {
                    assert_eq!(value["resume_check"]["reason"], "open-elsewhere");
                    assert_eq!(value["resume_check"]["holder"], "tui");
                } else if outcome == "unavailable" {
                    let detail = value["resume_check"]["detail"].as_str().unwrap();
                    assert!(detail.starts_with("run ps: "));
                    assert!(stderr(&output).contains(detail));
                }
                assert_eq!(started(&machine), error.is_none() && !dry_run);
            }
        }
    }

    #[test]
    fn open_turn_does_not_start_the_provider() {
        let machine = Machine::new();
        let mut command = command(&machine, "claude");
        command.args(["--resume", CLAUDE_ID, "--output", "json"]);
        mark_claude_turn_recent(&machine);
        let output = command.output().unwrap();
        let value = result(&output, 3);
        assert_eq!(value["status"], "failed");
        assert_eq!(value["error"]["kind"], "session_busy");
        assert_eq!(
            value["resume_check"],
            json!({"outcome":"refused","reason":"turn-open","state":"working"})
        );
        assert!(stderr(&output).contains("--resume-check skip"));
        assert!(!started(&machine));
    }

    #[test]
    fn held_session_reports_the_holder_kind() {
        let machine = Machine::new();
        show_claude_holder(&machine);
        let output = run(
            &machine,
            "claude",
            &["--resume", CLAUDE_ID, "--output", "json"],
        );
        let value = result(&output, 3);
        assert_eq!(value["error"]["kind"], "session_busy");
        assert_eq!(
            value["resume_check"],
            json!({"outcome":"refused","reason":"open-elsewhere","state":"idle","holder":"tui"})
        );
        assert!(stderr(&output).contains("open-elsewhere, holder tui"));
        assert!(!started(&machine));
    }

    #[test]
    fn held_codex_lock_refuses_before_launch() {
        let machine = Machine::new();
        let locks = machine.home().join("codex/thread-writer-locks");
        fs::create_dir_all(&locks).unwrap();
        fs::write(locks.join(format!("{CODEX_ID_1}.lock")), "").unwrap();
        executable(
            &machine.home().join("lsof"),
            b"#!/bin/sh\n[ \"$1\" != -v ] || exit 0\n[ \"$#\" -eq 4 ] && [ \"$3\" = -- ] || exit 1\nprintf 'p99\\nn%s\\n' \"$4\"\n",
        );
        executable(
            &machine.home().join("ps"),
            b"#!/bin/sh\n[ \"$*\" = '-o command= -p 99' ] || exit 1\nprintf 'codex\\n'\n",
        );
        let output = run(
            &machine,
            "codex",
            &["--resume", CODEX_ID_1, "--output", "json"],
        );
        let value = result(&output, 3);
        assert_eq!(value["error"]["kind"], "session_busy");
        assert_eq!(
            value["resume_check"],
            json!({"outcome":"refused","reason":"open-elsewhere","state":"idle","holder":"tui"})
        );
        assert!(!started(&machine));
    }

    #[test]
    fn invalid_cwd_precedes_a_resume_refusal() {
        let machine = Machine::new();
        show_claude_holder(&machine);
        let output = command(&machine, "claude")
            .args(["--resume", CLAUDE_ID, "--output", "json", "--cwd"])
            .arg(machine.home().join("nonexistent"))
            .output()
            .unwrap();
        let value = result(&output, 2);
        assert_eq!(value["error"]["kind"], "invalid_input");
        assert!(stderr(&output).contains("invalid working directory"));
        assert!(value.get("resume_check").is_none());
    }

    #[test]
    fn missing_executable_precedes_a_resume_refusal() {
        let machine = Machine::new();
        show_claude_holder(&machine);
        let output = machine
            .due()
            .env("PATH", machine.home())
            .args([
                "run",
                "--provider",
                "claude",
                "-p",
                "Continue.",
                "--resume",
                CLAUDE_ID,
            ])
            .args(["--output", "json", "--binary"])
            .arg(machine.home().join("nonexistent"))
            .output()
            .unwrap();
        let value = result(&output, 127);
        assert_eq!(value["error"]["kind"], "not_found");
        assert!(value.get("resume_check").is_none());
    }

    #[test]
    fn invalid_schema_precedes_a_resume_refusal() {
        let machine = Machine::new();
        show_claude_holder(&machine);
        let schema = machine.home().join("invalid.json");
        fs::write(&schema, "[").unwrap();
        let output = command(&machine, "claude")
            .args(["--resume", CLAUDE_ID, "--output", "json", "--schema"])
            .arg(schema)
            .output()
            .unwrap();
        let value = result(&output, 2);
        assert_eq!(value["error"]["kind"], "invalid_input");
        assert!(value.get("resume_check").is_none());
    }

    #[test]
    fn override_accepts_a_resume_id_from_the_profile() {
        let machine = Machine::new();
        let profile = machine.home().join("request.json");
        fs::write(
            &profile,
            json!({"schema_version":1,"resume":CLAUDE_ID}).to_string(),
        )
        .unwrap();
        let output = command(&machine, "claude")
            .arg("--request")
            .arg(profile)
            .args(["--no-resume-check", "--output", "json"])
            .output()
            .unwrap();
        let value = result(&output, 0);
        assert_eq!(value["resume_check"], json!({"outcome":"skipped"}));
        assert!(started(&machine));
    }

    #[test]
    fn override_requires_a_resume_id() {
        let machine = Machine::new();
        let output = run(
            &machine,
            "claude",
            &["--no-resume-check", "--output", "json"],
        );
        let value = result(&output, 2);
        assert_eq!(value["error"]["kind"], "invalid_input");
        assert!(stderr(&output).contains("--no-resume-check requires a resume ID"));
        assert!(!started(&machine));
    }

    #[test]
    fn explicit_policy_requires_a_resume_id_in_every_mode() {
        let machine = Machine::new();
        for mode in ["enforce", "require", "skip"] {
            let output = run(
                &machine,
                "codex",
                &["--resume-check", mode, "--output", "json"],
            );
            let value = result(&output, 2);
            assert_eq!(value["error"]["kind"], "invalid_input");
            assert!(stderr(&output).contains("--resume-check requires a resume ID"));
            assert!(!started(&machine));
        }
    }

    #[test]
    fn resume_check_flags_conflict_even_when_both_skip() {
        let machine = Machine::new();
        let output = run(
            &machine,
            "codex",
            &[
                "--resume",
                CODEX_ID_1,
                "--no-resume-check",
                "--resume-check",
                "skip",
            ],
        );
        assert_eq!(output.status.code(), Some(2));
        let message = stderr(&output);
        assert!(message.contains("cannot be used with"));
        assert!(message.contains("--no-resume-check") && message.contains("--resume-check"));
        assert!(!started(&machine));
    }

    #[test]
    fn unknown_id_is_left_to_the_provider() {
        let machine = Machine::new();
        let output = run(
            &machine,
            "claude",
            &["--resume", "unknown", "--output", "json"],
        );
        let value = result(&output, 0);
        assert_eq!(value["resume_check"], json!({"outcome":"not_found"}));
        assert!(started(&machine));
    }

    #[test]
    fn holder_probe_failure_is_left_to_the_provider() {
        let machine = Machine::new();
        write_holder(&machine);
        let output = run(
            &machine,
            "claude",
            &["--resume", CLAUDE_ID, "--output", "json"],
        );
        let value = result(&output, 0);
        assert_eq!(value["resume_check"]["outcome"], "unavailable");
        assert!(
            value["resume_check"]["detail"]
                .as_str()
                .unwrap()
                .starts_with("run ps: ")
        );
        assert!(started(&machine));
    }

    #[test]
    fn wrong_provider_is_invalid_input() {
        let machine = Machine::new();
        let output = run(
            &machine,
            "claude",
            &["--resume", CODEX_ID_1, "--output", "json"],
        );
        let value = result(&output, 2);
        assert_eq!(value["error"]["kind"], "invalid_input");
        assert!(value.get("resume_check").is_none());
        assert!(stderr(&output).contains("belongs to codex"));
        assert!(!started(&machine));
    }

    #[test]
    fn dry_run_refuses_a_busy_session_in_text_mode() {
        let machine = Machine::new();
        show_claude_holder(&machine);
        let output = run(&machine, "claude", &["--resume", CLAUDE_ID, "--dry-run"]);
        assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
        assert!(stdout(&output).is_empty());
        assert!(stderr(&output).contains("open-elsewhere"));
        assert!(stderr(&output).contains("--resume-check skip"));
    }

    #[test]
    fn dry_run_reports_a_clear_session_in_its_plan() {
        let machine = Machine::new();
        let output = run(
            &machine,
            "codex",
            &["--resume", CODEX_ID_1, "--dry-run", "--output", "json"],
        );
        let value = result(&output, 0);
        assert_eq!(value["status"], "planned");
        assert_eq!(value["resume_check"], json!({"outcome":"clear"}));
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

impl Machine {
    /// The turn, provider and id of each session listed, from the JSON.
    fn turns(&self, subcommand: &str, args: &[&str]) -> Vec<(String, String, String)> {
        let mut all = args.to_vec();
        all.extend(["--output", "json"]);
        let output = self.run(subcommand, &all);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let object: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("JSON");
        assert_eq!(object["outcome"], "ok");
        let text = |value: &serde_json::Value| value.as_str().unwrap_or("-").to_owned();
        object["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|s| {
                (
                    text(&s["turn"]),
                    text(&s["provider"]),
                    text(&s["session_id"]),
                )
            })
            .collect()
    }
}

fn row(turn: &str, provider: &str, id: &str) -> (String, String, String) {
    (turn.to_owned(), provider.to_owned(), id.to_owned())
}

#[test]
fn list_all_lists_every_file_with_its_turn() {
    let machine = Machine::new();
    let mut rows = machine.turns("list", &["--all"]);
    rows.sort();
    assert_eq!(
        rows,
        [
            row("-", "codex", CODEX_ID_2),
            row("closed", "codex", CODEX_ID_1),
            row("open", "claude", CLAUDE_ID),
        ]
    );
}

#[test]
fn list_with_no_arguments_lists_what_was_written_lately_and_has_something_in_it() {
    let machine = Machine::new();
    let mut rows = machine.turns("list", &[]);
    rows.sort();
    // The Codex file with no turn and no prompt has nothing in it yet.
    assert_eq!(
        rows,
        [
            row("closed", "codex", CODEX_ID_1),
            row("open", "claude", CLAUDE_ID),
        ]
    );
    assert_eq!(machine.turns("list", &["-n", "1"]).len(), 1);
    assert_eq!(machine.turns("list", &["--hours", "0"]).len(), 0);
}

#[test]
fn list_prompt_length_applies_after_redaction_in_text_and_json() {
    let machine = Machine::new();
    let prefix = "Summarize the following changes to the command line options and replace ";
    let secret = "sk-ant-fake-abcdefghijklmnopqrstuvwxyz";
    let line = format!("{prefix}{secret} before submitting the patch.");
    let clean = line.replace(secret, "[redacted:anthropic]");
    let prompt =
        serde_json::json!({"type":"user","message":{"content":format!("\n{line}\nSecond line.")}});
    std::fs::write(
        machine
            .home()
            .join(format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl")),
        prompt.to_string(),
    )
    .unwrap();
    for output in ["text", "json"] {
        for (chars, preview) in [(None, clean.as_str()), (Some("9"), "Summarize...")] {
            let mut args = vec!["--output", output];
            if let Some(chars) = chars {
                args.extend(["--prompt-chars", chars]);
            }
            let result = machine.run("list", &args);
            assert!(result.status.success(), "{}", stderr(&result));
            let text = stdout(&result);
            assert!(text.contains(preview), "{text}");
            assert!(!text.contains(secret) && !text.contains("Second line"));
            if output == "json" {
                let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert!(
                    doc["sessions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|row| row.get("file").is_none())
                );
            }
        }
    }
    for bad in [["--prompt-chars", "0"], ["--prompt-chars", "256"]] {
        assert_eq!(machine.run("list", &bad).status.code(), Some(2));
    }
}

#[test]
fn unknown_list_state_reports_the_supported_values() {
    let result = Machine::new().run("list", &["--state", "busy"]);
    assert_eq!(result.status.code(), Some(2));
    let message = stderr(&result);
    assert!(message.contains("busy"), "{message}");
    for state in due_session::State::ALL {
        assert!(message.contains(state.name()), "{message}");
    }
}

#[test]
fn list_here_matches_the_current_directory() {
    let machine = Machine::new();
    let cwd = machine
        .home()
        .canonicalize()
        .expect("test working directory");
    let file = machine
        .home()
        .join(format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl"));
    let prompt = serde_json::json!({
        "type": "user",
        "cwd": cwd,
        "message": {"role": "user", "content": "Fix the test."}
    });
    std::fs::write(file, format!("{prompt}\n")).expect("session file");

    let output = machine
        .command("list")
        .current_dir(&cwd)
        .args(["--here", "--all", "--output", "json"])
        .output()
        .expect("due runs");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let object = json(&output);
    let sessions = object["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["session_id"], CLAUDE_ID);
}

#[test]
fn show_prints_a_table_with_the_state_and_the_answer() {
    let machine = Machine::new();
    // A closed turn that nobody has: its state does not depend on the time.
    let output = machine.run("show", &["01a22497"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let table = stdout(&output);
    let mut lines = table.lines();
    assert_eq!(
        lines.next(),
        Some("STATE    WHERE  CLI    ID        OPEN IN  ASK       FROM   AGE  LAST PROMPT")
    );
    let row = lines.next().expect("a row");
    assert!(
        row.starts_with("at rest  ?      codex  01a22497  -        headless  yours  "),
        "{row}"
    );
    assert_eq!(lines.next(), None);
}

#[test]
fn show_takes_an_id_a_start_of_one_or_a_file() {
    let machine = Machine::new();
    let file = machine
        .home()
        .join(format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl"));
    for name in [CLAUDE_ID, "f9a6", file.to_str().expect("a path")] {
        assert_eq!(
            machine.turns("show", &[name]),
            [row("open", "claude", CLAUDE_ID)],
            "{name}"
        );
    }
}

#[test]
fn show_json_is_one_object_under_the_shared_names() {
    let machine = Machine::new();
    let output = machine.run("show", &["01a22497", "--output", "json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let object: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("JSON");
    assert_eq!(object["outcome"], "ok");
    let session = &object["sessions"][0];
    assert_eq!(session["session_id"], CODEX_ID_1);
    assert_eq!(session["provider"], "codex");
    assert_eq!(session["turn"], "closed");
    assert_eq!(session["state"], "at-rest");
    assert_eq!(session["origin"], "yours");
    assert_eq!(session["holder"], serde_json::Value::Null);
    assert_eq!(session["accepts"], "headless");
    assert_eq!(session["refusal"], serde_json::Value::Null);
    assert!(
        session["written_at"]
            .as_str()
            .is_some_and(|at| at.len() == 24 && at.ends_with('Z')),
        "{session}"
    );
    assert_eq!(session["compressed"], false);
    assert_eq!(session["archived"], false);
    assert!(session["age_s"].is_u64(), "{session}");
    assert!(
        session["file"]
            .as_str()
            .is_some_and(|file| file.ends_with(&format!("{CODEX_ID_1}.jsonl"))),
        "{session}"
    );
}

#[test]
fn show_refuses_an_id_no_single_session_has_and_exits_3() {
    let machine = Machine::new();

    let output = machine.run("show", &["ffff"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output),
        "due session show: refused (no-session): No session starts with ffff.\n"
    );

    // Two Codex sessions of one minute share the start of their ids.
    let output = machine.run("show", &["01a2249", "--output", "json"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(stderr(&output), "");
    let object: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("JSON");
    assert_eq!(object["outcome"], "refused");
    assert_eq!(object["reason"], "no-session");
    assert_eq!(object["message"], "2 sessions start with 01a2249.");
    assert_eq!(object["matches"]["count"], 2);
    assert_eq!(
        object["matches"]["session_ids"],
        serde_json::json!([CODEX_ID_1, CODEX_ID_2])
    );
}

#[test]
fn show_fails_on_a_file_that_is_not_there_and_exits_1() {
    let machine = Machine::new();
    let missing = machine.home().join("claude/projects/-work-app/gone.jsonl");
    let missing = missing.to_str().expect("a path");
    let output = machine.run("show", &[missing]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output),
        format!("due session show: no such file: {missing}\n")
    );
    let output = machine.run("show", &[missing, "--output", "json"]);
    assert_eq!(output.status.code(), Some(1));
    let object: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("JSON");
    assert_eq!(object["outcome"], "failed");
}

#[cfg(unix)]
#[test]
fn list_fails_when_a_listed_file_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;

    let machine = Machine::new();
    let file = machine
        .home()
        .join(format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl"));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("permissions");
    // Root reads any file, and then there is nothing to test.
    if std::fs::File::open(&file).is_ok() {
        return;
    }
    let output = machine.run("list", &["--all", "--output", "json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    let object: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("JSON");
    assert_eq!(object["outcome"], "failed");
    assert_eq!(object["session_id"], CLAUDE_ID);
}

#[test]
fn list_usage_errors_exit_2() {
    let machine = Machine::new();
    for args in [
        &["--all", "-n", "3"][..],
        &["--all", "--hours", "2"],
        &["--all", "f9a6"],
        &["--here", "f9a6"],
        &["--hours", "soon"],
        &["--hours", "-1"],
        &["-n", "many"],
        &["--nope"],
    ] {
        let output = machine.run("list", args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

// --- follow -----------------------------------------------------------------

#[test]
fn follow_replay_prints_one_summary_line_for_each_file() {
    let machine = Machine::new();
    let output = machine.run("follow", &["--replay", "01a22497", "f9a6"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "rollout-2026-11-28T15-57-33-{CODEX_ID_1}.jsonl\tcodex\tturns=1 ended=1 interrupted=0 open=0 stray=0 steers=0 pending=0\n\
             {CLAUDE_ID}.jsonl\tclaude\tturns=0 ended=0 interrupted=0 open=0 stray=0 steers=0 pending=1\n"
        )
    );
    assert_eq!(stderr(&output), "");
}

#[test]
fn follow_replay_with_v_prints_the_events_and_json_gives_one_object() {
    let machine = Machine::new();
    let output = machine.run("follow", &["--replay", "-v", "01a22497"]);
    let events = stderr(&output);
    assert!(events.contains(" turn 1 started]"), "{events}");
    assert!(events.contains(" turn 1 ended: task_complete"), "{events}");

    let output = machine.run(
        "follow",
        &["--replay", "-v", "--output", "json", "01a22497"],
    );
    let object: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("JSON");
    assert_eq!(object["outcome"], "ok");
    assert_eq!(object["session_id"], CODEX_ID_1);
    assert_eq!(object["turns"], 1);
    assert_eq!(object["events"][0]["event"], "started");
    assert_eq!(object["events"][1]["event"], "ended");
}

#[test]
fn follow_once_from_a_position_passes_over_a_turn_that_was_open_there() {
    let machine = Machine::new();
    let started = "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n";
    let ended = |answer: &str| {
        format!(
            "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"last_agent_message\":\"{answer}\"}}}}\n"
        )
    };
    let path = machine.home().join("rollout-2026-11-28T00-00-03-two.jsonl");
    std::fs::write(
        &path,
        format!("{started}{}{started}{}", ended("First."), ended("Second.")),
    )
    .expect("a session file");
    // The position is inside the first turn: its end is not the answer.
    let from = started.len().to_string();
    let output = machine.run(
        "follow",
        &["--once", "--from", &from, path.to_str().expect("a path")],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Second.\n");
    let events = stderr(&output);
    assert!(events.starts_with("[following rollout-"), "{events}");
    assert!(
        events.contains(", codex, 1 turns so far, one open]"),
        "{events}"
    );
}

#[test]
fn follow_once_exits_1_when_the_turn_was_interrupted_and_prints_the_answer_when_it_ended() {
    let machine = Machine::new();
    let write = |name: &str, text: &str| {
        let path = machine.home().join(name);
        std::fs::write(&path, text).expect("a session file");
        path.to_str().expect("a path").to_owned()
    };
    let aborted = write(
        "rollout-2026-11-28T00-00-01-aborted.jsonl",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n\
         {\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\",\"reason\":\"interrupted\"}}\n",
    );
    let output = machine.run("follow", &["--once", "--from", "0", &aborted]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "");

    let ended = write(
        "rollout-2026-11-28T00-00-02-ended.jsonl",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n\
         {\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"last_agent_message\":\"No findings.\"}}\n",
    );
    let output = machine.run("follow", &["--once", "--from", "0", &ended]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "No findings.\n");

    let output = machine.run(
        "follow",
        &["--once", "--from", "0", "--output", "json", &ended],
    );
    let lines: Vec<serde_json::Value> = stdout(&output)
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    assert_eq!(lines[0]["event"], "started");
    assert_eq!(lines[1]["event"], "ended");
    assert_eq!(lines[1]["text"], "No findings.");
}

#[test]
fn follow_waits_for_a_session_id_until_its_file_appears() {
    let machine = Machine::new();
    let pending = machine.home().join("pending.jsonl");
    std::fs::write(
        &pending,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n\
         {\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"last_agent_message\":\"Ready.\"}}\n",
    )
    .expect("pending session file");
    let log = machine.home().join("follow.stderr");
    let mut child = machine
        .command("follow")
        .args(["--once", "--from", "0", "ffff"])
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&log).expect("stderr log"))
        .spawn()
        .expect("due starts");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut published = false;
    while child.try_wait().expect("follow status").is_none() && Instant::now() < deadline {
        if !published
            && std::fs::read_to_string(&log)
                .expect("stderr log")
                .starts_with("[waiting for ffff]\n")
        {
            let path = machine
                .home()
                .join("codex/sessions/2026/11/28/rollout-2026-11-28T15-58-00-ffff.jsonl");
            std::fs::rename(&pending, path).expect("publish the session file");
            published = true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if child.try_wait().expect("follow status").is_none() {
        let _ = child.kill();
    }
    let output = child.wait_with_output().expect("due ends");
    let notes = std::fs::read_to_string(log).expect("stderr log");
    assert!(published, "follow did not report waiting: {notes}");
    assert_eq!(output.status.code(), Some(0), "{notes}");
    assert_eq!(stdout(&output), "Ready.\n");
}

#[test]
fn follow_refuses_an_id_several_sessions_have_and_fails_on_a_missing_file() {
    let machine = Machine::new();
    let output = machine.run("follow", &["01a2249"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(
        stderr(&output),
        "due session follow: refused (no-session): 2 sessions start with 01a2249.\n"
    );
    let output = machine.run("follow", &["--replay", "ffff"]);
    assert_eq!(output.status.code(), Some(3));
    let missing = machine.home().join("gone.jsonl");
    let output = machine.run("follow", &["--replay", missing.to_str().expect("a path")]);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn follow_usage_errors_exit_2() {
    let machine = Machine::new();
    for args in [
        &[][..],
        &["--once", "--replay", "f9a6"],
        &["-v", "f9a6"],
        &["--from", "soon", "f9a6"],
        &["--quiet-after", "0", "f9a6"],
        &["f9a6", "01a22497"],
        &["latest"],
    ] {
        let output = machine.run("follow", args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

// --- last -------------------------------------------------------------------

/// A Claude Code session with two turns: a person's, with a note, a tool
/// call and a prompt holding a key, then one the harness started.
fn conversation(machine: &Machine) -> String {
    let key = format!("sk-ant-api03-{}", "a1B2".repeat(24));
    let lines = [
        format!(r#"{{"type":"user","timestamp":"2026-11-28T10:00:00.000Z","entrypoint":"cli","message":{{"content":"Use the key {key} and fix the test."}}}}"#),
        r#"{"type":"assistant","timestamp":"2026-11-28T10:00:02.000Z","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"text","text":"Looking."},{"type":"tool_use","name":"Bash","input":{"command":"ls","timeout":5}}]}}"#.to_owned(),
        r#"{"type":"user","timestamp":"2026-11-28T10:00:03.000Z","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#.to_owned(),
        r#"{"type":"assistant","timestamp":"2026-11-28T10:00:05.000Z","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Fixed."}]}}"#.to_owned(),
        r#"{"type":"user","timestamp":"2026-11-28T10:01:00.000Z","message":{"content":"<task-notification><summary>Build done</summary></task-notification>"}}"#.to_owned(),
        r#"{"type":"assistant","timestamp":"2026-11-28T10:01:04.000Z","message":{"id":"m3","stop_reason":"end_turn","content":[{"type":"text","text":"Noted."}]}}"#.to_owned(),
    ];
    let path = machine
        .home()
        .join("claude/projects/-work-app/aaaa1111-48aa-4aa3-a81b-f6e7f07c8fb1.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").expect("a session file");
    path.to_str().expect("a path").to_owned()
}

fn json(output: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("{error}: {}", stdout(output)))
}

#[test]
fn last_gives_the_last_turn_and_more_with_n() {
    let machine = Machine::new();
    let file = conversation(&machine);
    let output = machine.run("last", &[&file, "--output", "json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let object = json(&output);
    assert_eq!(object["outcome"], "ok");
    assert_eq!(object["provider"], "claude");
    assert_eq!(object["turns_total"], 2);
    let turns = object["turns"].as_array().expect("turns");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["n"], 2);
    assert_eq!(turns[0]["from"], "harness");
    assert_eq!(turns[0]["event"], "task-notification");
    assert_eq!(turns[0]["prompt"], "Build done");
    assert_eq!(turns[0]["answer"], "Noted.");
    assert_eq!(turns[0]["end"], "ended");
    assert_eq!(turns[0]["took_s"], 4);
    assert_eq!(turns[0]["started_at"], "2026-11-28T10:01:00.000Z");

    let object = json(&machine.run("last", &[&file, "-n", "5", "--steps", "--output", "json"]));
    let turns = object["turns"].as_array().expect("turns");
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["from"], "person");
    assert_eq!(turns[0]["tools"], 1);
    assert_eq!(turns[0]["notes"], 1);
    assert_eq!(turns[0]["tool_names"], serde_json::json!(["Bash"]));
}

#[test]
fn last_takes_secrets_out_unless_told_not_to() {
    let machine = Machine::new();
    let file = conversation(&machine);
    let key = format!("sk-ant-api03-{}", "a1B2".repeat(24));
    let prompt = |args: &[&str]| {
        let object = json(&machine.run("last", args));
        object["turns"][0]["prompt"]
            .as_str()
            .expect("a prompt")
            .to_owned()
    };
    let shown = prompt(&[&file, "--turn", "1", "--output", "json"]);
    assert!(!shown.contains(&key), "{shown}");
    assert!(shown.contains("[redacted:"), "{shown}");
    let raw = prompt(&[&file, "--turn", "1", "--output", "json", "--no-redact"]);
    assert_eq!(raw, format!("Use the key {key} and fix the test."));
}

const TOOL_NAME_KEY: &str = "sk-ant-fake-abcdefghijklmnopqrstuvwxyz";
const TOOL_INPUT_TOKEN: &str = "synthetic-tool-input-token";

fn conversation_with_tool_secrets(machine: &Machine) -> String {
    let lines = [
        r#"{"type":"user","message":{"content":"Write a note."}}"#.to_owned(),
        serde_json::json!({
            "type": "assistant",
            "message": {"id": "m1", "stop_reason": "tool_use", "content": [{
                "type": "tool_use",
                "name": format!("Write {TOOL_NAME_KEY}"),
                "input": {"file_path": "note.txt", "content": {"api_key": TOOL_INPUT_TOKEN}}
            }]}
        })
        .to_string(),
        r#"{"type":"assistant","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Written."}]}}"#.to_owned(),
    ];
    let path = machine.home().join("tool.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").expect("a session file");
    path.to_str().expect("a path").to_owned()
}

#[test]
fn last_steps_redacts_tool_names_in_text_and_json() {
    let machine = Machine::new();
    let file = conversation_with_tool_secrets(&machine);
    for (option, key) in [
        (None, "[redacted:anthropic]"),
        (Some("--no-redact"), TOOL_NAME_KEY),
    ] {
        let mut args = vec![file.as_str(), "--steps"];
        args.extend(option);
        let name = format!("Write {key}");

        let output = machine.run("last", &args);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let text = stdout(&output);
        assert!(text.contains(&format!("   {name}\n")), "{text}");
        assert_eq!(text.contains(TOOL_NAME_KEY), option.is_some(), "{text}");

        args.extend(["--output", "json"]);
        let output = machine.run("last", &args);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(
            json(&output)["turns"][0]["tool_names"],
            serde_json::json!([name])
        );
    }
}

#[test]
fn last_tool_messages_redact_names_and_inputs_in_text_and_json() {
    let machine = Machine::new();
    let file = conversation_with_tool_secrets(&machine);
    for (option, key, token) in [
        (None, "[redacted:anthropic]", "[redacted:assignment]"),
        (Some("--no-redact"), TOOL_NAME_KEY, TOOL_INPUT_TOKEN),
    ] {
        let mut args = vec![file.as_str(), "--types", "tool"];
        args.extend(option);
        let name = format!("Write {key}");
        let input = format!(r#"{{"file_path":"note.txt","content":{{"api_key":"{token}"}}}}"#);

        let output = machine.run("last", &args);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let text = stdout(&output);
        assert!(
            text.contains(&format!("  tool {name}\n{input}\n")),
            "{text}"
        );
        assert_eq!(text.contains(TOOL_INPUT_TOKEN), option.is_some(), "{text}");
        assert_eq!(text.contains(TOOL_NAME_KEY), option.is_some(), "{text}");

        args.extend(["--output", "json"]);
        let output = machine.run("last", &args);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let object = json(&output);
        assert_eq!(object["messages"][0]["name"], name);
        assert_eq!(object["messages"][0]["text"], input);

        args.extend(["--chars", "23"]);
        let output = machine.run("last", &args);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let object = json(&output);
        assert!(
            object["messages"][0]["text"]
                .as_str()
                .expect("tool input")
                .starts_with("{\"file_path\":\"note.txt\"\n[cut:")
        );
    }
}

#[test]
fn last_cuts_filters_and_counts_back_from_a_turn() {
    let machine = Machine::new();
    let file = conversation(&machine);
    let object = json(&machine.run(
        "last",
        &[
            &file,
            "--turn",
            "1",
            "--chars",
            "7",
            "--no-redact",
            "--output",
            "json",
        ],
    ));
    assert_eq!(object["turns"][0]["n"], 1);
    assert_eq!(
        object["turns"][0]["prompt"],
        "Use the\n[cut: 132 more characters]"
    );
    assert_eq!(object["turns"][0]["prompt_chars"], 139);

    let object = json(&machine.run("last", &[&file, "--no-harness", "--output", "json"]));
    assert_eq!(object["turns"][0]["n"], 1);
}

#[test]
fn last_with_types_gives_messages_and_a_tools_input_as_it_was_written() {
    let machine = Machine::new();
    let file = conversation(&machine);
    let object = json(&machine.run(
        "last",
        &[&file, "--types", "note,tool,answer", "--output", "json"],
    ));
    assert_eq!(
        object["types"],
        serde_json::json!(["answer", "note", "tool"])
    );
    assert_eq!(object["messages_total"], 4);
    let seen: Vec<(u64, &str, &str)> = object["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| {
            (
                m["turn"].as_u64().unwrap_or(0),
                m["type"].as_str().unwrap_or(""),
                m["text"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (1, "note", "Looking."),
            (1, "tool", r#"{"command":"ls","timeout":5}"#),
            (1, "answer", "Fixed."),
            (2, "answer", "Noted."),
        ]
    );
    let object = json(&machine.run(
        "last",
        &[&file, "--types", "prompt", "-n", "1", "--output", "json"],
    ));
    assert_eq!(object["messages"][0]["from"], "harness");
}

#[test]
fn last_prints_text_for_a_person() {
    let machine = Machine::new();
    let file = conversation(&machine);
    let output = machine.run("last", &[&file]);
    let text = stdout(&output);
    assert!(
        text.starts_with(
            "claude aaaa1111-48aa-4aa3-a81b-f6e7f07c8fb1  1 of 2 turns\n\n== turn 2  "
        ),
        "{text}"
    );
    assert!(
        text.contains("  ended after 4 s  0 tools, 0 notes\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "-- prompt, from harness (task-notification):\nBuild done\n-- answer:\nNoted.\n"
        ),
        "{text}"
    );
}

#[test]
fn last_refuses_fails_and_rejects_as_the_other_commands_do() {
    let machine = Machine::new();
    assert_eq!(machine.run("last", &["ffff"]).status.code(), Some(3));
    let output = machine.run("last", &["01a2249", "--output", "json"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(json(&output)["reason"], "no-session");
    assert_eq!(json(&output)["matches"]["count"], 2);
    let missing = machine.home().join("gone.jsonl");
    assert_eq!(
        machine
            .run("last", &[missing.to_str().expect("a path")])
            .status
            .code(),
        Some(1)
    );
    for args in [
        &[][..],
        &["f9a6", "--types", "thinking"],
        &["f9a6", "-n", "many"],
        &["f9a6", "01a22497"],
    ] {
        assert_eq!(machine.run("last", args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn wait_gives_the_last_turn_at_once_when_none_is_open() {
    let machine = Machine::new();
    let file = conversation(&machine);
    let output = machine.run("wait", &[&file]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Noted.\n");
    let notes = stderr(&output);
    assert!(
        notes.starts_with("[session aaaa1111-48aa-4aa3-a81b-f6e7f07c8fb1]\n[end ended]\n[waited "),
        "{notes}"
    );

    let object = json(&machine.run("wait", &[&file, "--output", "json"]));
    assert_eq!(object["outcome"], "ok");
    assert_eq!(object["provider"], "claude");
    assert_eq!(object["end"], "ended");
    assert_eq!(object["text"], "Noted.");
    assert_eq!(object["from"], "harness");
    assert_eq!(object["took_s"], 4);
    assert_eq!(object["waited"], false);
    assert!(object["waited_s"].is_number());
    assert!(object.get("usage").is_none());
}

#[test]
fn wait_gives_up_at_its_timeout_and_exits_124() {
    let machine = Machine::new();
    let output = machine.run("wait", &["f9a6", "--timeout", "300ms", "--output", "json"]);
    assert_eq!(output.status.code(), Some(124), "{}", stderr(&output));
    let object = json(&output);
    assert_eq!(object["outcome"], "ok");
    assert_eq!(object["session_id"], CLAUDE_ID);
    assert_eq!(object["end"], "open");
    assert_eq!(object["text"], serde_json::Value::Null);
    assert_eq!(object["waited"], true);
}

#[test]
fn wait_with_zero_timeout_checks_once() {
    let machine = Machine::new();
    let began = Instant::now();
    let output = machine.run("wait", &["f9a6", "--timeout", "0s"]);
    assert_eq!(output.status.code(), Some(124), "{}", stderr(&output));
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).contains("[end open]"));

    let file = conversation(&machine);
    let output = machine.run("wait", &[&file, "--timeout", "0s"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Noted.\n");
    assert!(stderr(&output).contains("[end ended]"));
}

#[test]
fn wait_returns_when_the_turn_ends() {
    let machine = Machine::new();
    let path = machine
        .home()
        .join(format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl"));
    let child = machine
        .command("wait")
        .args([CLAUDE_ID, "--timeout", "20s"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("due starts");
    std::thread::sleep(std::time::Duration::from_millis(500));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("the file opens")
        .write_all(
            b"{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"Fixed.\"}]}}\n",
        )
        .expect("written");
    let output = child.wait_with_output().expect("due ends");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Fixed.\n");
    assert!(stderr(&output).contains("[end ended]"));
}

#[test]
fn wait_calls_an_open_turn_that_nothing_holds_lost() {
    let machine = Machine::new();
    let path = machine
        .home()
        .join(format!("claude/projects/-work-app/{CLAUDE_ID}.jsonl"));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("the file opens")
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))
        .expect("the time is set");
    let output = machine.run("wait", &["f9a6", "--timeout", "20s", "--output", "json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let object = json(&output);
    assert_eq!(object["end"], "lost");
    assert_eq!(object["text"], serde_json::Value::Null);
}

#[test]
fn wait_exits_1_for_an_interrupted_turn() {
    let machine = Machine::new();
    let path = machine
        .home()
        .join("rollout-2026-11-28T00-00-01-aborted.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n\
         {\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\",\"reason\":\"interrupted\"}}\n",
    )
    .expect("session file");
    let output = machine.run("wait", &[path.to_str().expect("a path")]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).contains("[end interrupted]"));
}

#[test]
fn wait_refuses_fails_and_rejects_as_the_other_commands_do() {
    let machine = Machine::new();
    let output = machine.run("wait", &["01a2249", "--output", "json"]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(json(&output)["reason"], "no-session");
    let missing = machine.home().join("gone.jsonl");
    assert_eq!(
        machine
            .run("wait", &[missing.to_str().expect("a path")])
            .status
            .code(),
        Some(1)
    );
    for args in [
        &[][..],
        &["f9a6", "--timeout", "-1"],
        &["f9a6", "--timeout", "soon"],
        &["f9a6", "--timeout", "30"],
        &["f9a6", "--timeout", "18446744073709551615s"],
        &["f9a6", "01a22497"],
    ] {
        assert_eq!(machine.run("wait", args).status.code(), Some(2), "{args:?}");
    }
}
