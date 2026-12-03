#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

const TMUX: &str = r#"#!/bin/sh
case "$1" in
    -V) echo "tmux 3.8"; exit 0 ;;
    -L) ;;
    *) exit 1 ;;
esac
case "$3" in
    has-session|list-sessions)
        if [ -f "$PILOT_STATE_DIR/started" ]; then exit 0; fi
        echo "no server running" >&2
        exit 1 ;;
    -f)
        if [ "${PILOT_CAPTURE_ENVIRONMENT:-}" = 1 ]; then
            /bin/bash -c 'compgen -e' > "$PILOT_STATE_DIR/variable-names"
        fi
        for token do :; done; printf '%s' "$token" > "$PILOT_STATE_DIR/started"; printf '%%0\n' ;;
    show-options) /bin/cat "$PILOT_STATE_DIR/started" ;;
    display-message)
        case "$7" in
            '#{pane_dead}') printf '%s\n' "$FAKE_DEAD" ;;
            '#{pane_width}') echo 132 ;;
            '#{bracket_paste_flag}') echo 1 ;;
            '#{pane_in_mode}') echo 0 ;;
        esac ;;
    load-buffer) : ;;
    paste-buffer) : > "$PILOT_STATE_DIR/pasted" ;;
    send-keys) /bin/cat "$FAKE_RECORDS" >> "$FAKE_LOG" ;;
    capture-pane) if [ -f "$PILOT_STATE_DIR/pasted" ]; then echo '› hello'; exit 0; fi; printf '%s\n' "$FAKE_SCREEN" ;;
    list-clients) printf '%s' "$FAKE_CLIENTS" ;;
    *) exit 1 ;;
esac
"#;

struct Cli {
    temp: TempDir,
}

impl Cli {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("bin")).unwrap();
        Self { temp }
    }

    fn executable(&self, name: &str, script: &str) {
        let path = self.temp.path().join("bin").join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let root = self.temp.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_due"));
        cmd.arg("pilot")
            .args(args)
            .current_dir(root)
            .env_clear()
            .env(
                "DUE_TEST_MANAGED_SETTINGS",
                root.join("managed-settings.json"),
            )
            .env("PATH", root.join("bin"))
            .env("PILOT_STATE_DIR", root.join("pilots"))
            .env("TMUX_TMPDIR", root)
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("CODEX_HOME", root.join("codex"))
            .env("FAKE_SCREEN", "› ")
            .env("FAKE_DEAD", "0")
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn start(&self) -> PathBuf {
        self.executable("tmux", TMUX);
        self.executable("claude", "#!/bin/sh\nexit 99\n");
        let value = document(
            self.run(&[
                "start", "claude", "--edit", "--net", "--manual", "-m", "model", "-e", "high",
                "--output", "json",
            ]),
            0,
        );
        assert_eq!(value["outcome"], "ok");
        assert_eq!(value["provider"], "claude");
        assert_eq!(value["owner"], "due");
        fs::read_dir(self.temp.path().join("pilots"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_dir())
            .unwrap()
    }
}

fn status(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn document(output: Output, expected: i32) -> Value {
    status(&output, expected);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn refusal(output: Output, reason: &str) {
    let result = document(output, 3);
    assert_eq!(result["outcome"], "refused");
    assert_eq!(result["reason"], reason);
}

#[test]
fn argument_surface_is_available_without_tmux() {
    let cli = Cli::new();
    let output = cli.run(&["--help"]);
    status(&output, 0);
    let help = String::from_utf8(output.stdout).unwrap();
    for verb in [
        "start", "say", "wait", "screen", "key", "watch", "take", "stop", "list",
    ] {
        assert!(help.contains(verb), "{verb}");
        status(&cli.run(&[verb, "--help"]), 0);
    }
    let help = String::from_utf8(cli.run(&["start", "--help"]).stdout).unwrap();
    for flag in ["-r", "--edit", "--net", "--manual", "-m", "-e", "--env"] {
        assert!(help.contains(flag), "{flag}");
    }
}

#[test]
fn start_passes_requested_environment_names_to_the_tmux_server() {
    let cli = Cli::new();
    cli.executable("tmux", TMUX);
    cli.executable("claude", "#!/bin/sh\nexit 99\n");
    let output = cli
        .command(&[
            "start",
            "claude",
            "--env",
            "BUILD_TOKEN",
            "--env",
            "MISSING",
            "--output",
            "json",
        ])
        .env("TMPDIR", cli.temp.path())
        .env("PILOT_CAPTURE_ENVIRONMENT", "1")
        .env("BUILD_TOKEN", "opaque-fixture-token")
        .env("TOOL_SETTING", "sk-abcdefghijklmnopqrstuvwxyz")
        .output()
        .unwrap();
    let result = document(output, 0);
    assert_eq!(result["env"]["passed"], serde_json::json!(["BUILD_TOKEN"]));
    assert_eq!(result["env"]["not_set"], serde_json::json!(["MISSING"]));
    assert_eq!(
        result["env"]["removed"],
        serde_json::json!(["TOOL_SETTING"])
    );
    for value in ["opaque-fixture-token", "sk-abcdefghijklmnopqrstuvwxyz"] {
        assert!(!result.to_string().contains(value));
    }
    let names = fs::read_to_string(cli.temp.path().join("pilots/variable-names")).unwrap();
    assert!(names.lines().any(|name| name == "BUILD_TOKEN"));
    assert!(!names.lines().any(|name| name == "TOOL_SETTING"));
}

#[test]
fn start_rejects_tmux_passthrough_before_launch() {
    let cli = Cli::new();
    for name in ["TMUX", "TMUX_PANE"] {
        let result = document(
            cli.run(&["start", "claude", "--env", name, "--output", "json"]),
            2,
        );
        let message = result["message"].as_str().unwrap();
        assert!(message.contains(name) && message.contains("tmux session"));
    }
}

#[test]
fn invalid_arguments_exit_two() {
    let cli = Cli::new();
    cli.executable("tmux", TMUX);
    for args in [
        &["start"][..],
        &["start", "other"],
        &["start", "claude", "-r"],
        &["start", "claude", "-e", "HIGH"],
        &["start", "codex", "--manual"],
        &["key"],
        &["wait", "--timeout", "bogus"],
        &["say", " \t"],
    ] {
        status(&cli.run(args), 2);
    }
}

#[test]
fn missing_tmux_exits_127_for_all_verbs() {
    let cli = Cli::new();
    for args in [
        &["start", "claude"][..],
        &["say", "hello"],
        &["wait"],
        &["screen"],
        &["key", "Enter"],
        &["watch"],
        &["take"],
        &["stop"],
        &["list"],
    ] {
        let output = cli.run(args);
        status(&output, 127);
        assert!(String::from_utf8_lossy(&output.stderr).contains("tmux is required"));
    }
    let result = document(cli.run(&["list", "--output", "json"]), 127);
    assert_eq!(result["outcome"], "failed");
}

#[test]
fn missing_provider_exits_127_and_missing_resume_is_a_refusal() {
    let cli = Cli::new();
    cli.executable("tmux", TMUX);
    let result = document(cli.run(&["start", "codex", "--output", "json"]), 127);
    assert!(result["message"].as_str().unwrap().contains("codex"));
    refusal(
        cli.run(&["start", "codex", "-r", "missing", "--output", "json"]),
        "no-session",
    );
}

#[test]
fn refusals_are_actionable_and_do_not_send_input() {
    let cli = Cli::new();
    let state = cli.start();
    refusal(
        cli.command(&["say", "hello", "--output", "json"])
            .env("FAKE_SCREEN", "› 1. Update\nEnter to select")
            .output()
            .unwrap(),
        "not-at-prompt",
    );
    let result = document(
        cli.command(&["say", "hello", "--output", "json"])
            .env(
                "FAKE_SCREEN",
                "Trust this folder?\n› 1. Trust and continue\n  2. Back\nenter continue",
            )
            .output()
            .unwrap(),
        3,
    );
    assert_eq!(result["dialog"]["kind"], "trust");
    assert_eq!(result["dialog"]["options"][1], "Back");
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .starts_with("The TUI shows a trust dialog.")
    );
    refusal(
        cli.command(&["--output", "json", "say", "hello"])
            .env("FAKE_CLIENTS", "0 0 tty")
            .output()
            .unwrap(),
        "taken",
    );
    refusal(
        cli.command(&["--output", "json", "say", "hello"])
            .env("FAKE_DEAD", "1")
            .output()
            .unwrap(),
        "exited",
    );

    fs::remove_file(state.join("owner")).unwrap();
    refusal(cli.run(&["stop", "--output", "json"]), "open-elsewhere");
    for args in [&["key", "Enter"][..], &["take"]] {
        let output = cli.run(args);
        status(&output, 3);
        assert!(String::from_utf8_lossy(&output.stderr).contains("owner marker"));
    }
    assert!(state.exists());
    assert!(!state.join("from").exists());
}

#[test]
fn say_accepts_stdin_and_wait_can_timeout() {
    let cli = Cli::new();
    let state = cli.start();
    let mut child = cli
        .command(&["say", "--output", "json"])
        .env("FAKE_SCREEN", "› 1. Update")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"prompt from stdin\n")
        .unwrap();
    refusal(child.wait_with_output().unwrap(), "not-at-prompt");

    fs::write(state.join("from"), "0\n").unwrap();
    let result = document(
        cli.run(&["wait", "--timeout", "0s", "--output", "json"]),
        124,
    );
    assert_eq!(result["outcome"], "ok");
    assert_eq!(result["end"], "open");
}

#[test]
fn say_reports_live_progress_and_quiet_then_wait_collects_the_answer() {
    let cli = Cli::new();
    let state = cli.start();
    let id = fs::read_to_string(state.join("session-id")).unwrap();
    let project = cli.temp.path().join("claude/projects/test");
    fs::create_dir_all(&project).unwrap();
    let log = project.join(format!("{}.jsonl", id.trim()));
    let records = cli.temp.path().join("records");
    fs::write(
        &records,
        "{\"type\":\"user\",\"message\":{\"content\":\"hello\"}}\n",
    )
    .unwrap();
    let output = cli
        .command(&["say", "--timeout", "11s", "hello"])
        .env("FAKE_RECORDS", records)
        .env("FAKE_LOG", &log)
        .output()
        .unwrap();
    status(&output, 124);
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(err.contains("prompt] hello"), "{err}");
    assert!(
        err.contains("quiet") && err.contains("due pilot screen"),
        "{err}"
    );
    assert!(output.stdout.is_empty());
    writeln!(fs::OpenOptions::new().append(true).open(log).unwrap(),
        r#"{{"type":"assistant","message":{{"id":"answer","stop_reason":"end_turn","content":[{{"type":"text","text":"done"}}]}}}}"#).unwrap();
    let answer = document(cli.run(&["wait", "--timeout", "3s", "--output", "json"]), 0);
    assert_eq!(answer["text"], "done");
}

#[test]
fn codex_start_warns_and_terminal_commands_reject_json() {
    let cli = Cli::new();
    cli.executable("tmux", TMUX);
    cli.executable("codex", "#!/bin/sh\n[ \"$1\" = --help ] || exit 99\n");
    let result = document(cli.run(&["start", "codex", "--output", "json"]), 0);
    assert!(
        result["warning"]
            .as_str()
            .unwrap()
            .contains("~/.codex/config.toml")
    );
    for args in [&["screen"][..], &["key", "Enter"], &["take"], &["watch"]] {
        let mut args = args.to_vec();
        args.extend(["--output", "json"]);
        status(&cli.run(&args), 2);
    }
}

#[test]
fn a_hung_tmux_client_times_out() {
    let cli = Cli::new();
    cli.executable("tmux", "#!/bin/sh\nexec /bin/sleep 60\n");
    let output = cli.run(&["list"]);
    status(&output, 1);
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("tmux timed out")
    );
}

#[test]
fn claude_pilot_carries_user_and_managed_rules_and_reports_files_before_launch() {
    let cli = Cli::new();
    cli.executable("tmux", TMUX);
    cli.executable("claude", "#!/bin/sh\nexit 99\n");
    let root = cli.temp.path().canonicalize().unwrap();
    let managed = root.join("managed-settings.json");
    fs::write(
        &managed,
        r#"{"permissions":{"deny":["Bash(private-fixture)"]}}"#,
    )
    .unwrap();
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o644)).unwrap();
    let config = root.join("claude");
    fs::create_dir(&config).unwrap();
    let user = config.join("settings.json");
    fs::write(
        &user,
        r#"{"permissions":{"deny":["Read(/private-fixture)"]}}"#,
    )
    .unwrap();
    let project = root.join(".claude");
    fs::create_dir(&project).unwrap();
    let local = project.join("settings.local.json");
    std::os::unix::fs::symlink(&managed, &local).unwrap();
    let output = cli
        .command(&["start", "claude", "--edit", "--output", "json"])
        .env("DUE_TEST_MANAGED_SETTINGS", &managed)
        .env("CLAUDE_CONFIG_DIR", &config)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert_eq!(
        stderr.lines().collect::<Vec<_>>(),
        [
            format!("due: deny rules from {user:?}: 1"),
            format!("due: warning: skipped deny rules from {local:?}: symlink"),
            format!("due: deny rules from {managed:?}: 1")
        ]
    );
    let result = document(output, 0);
    assert!(!result.to_string().contains("private-fixture"));
    let state = fs::read_dir(root.join("pilots"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    let script = fs::read_to_string(state.join("launch.sh")).unwrap();
    let args = shlex::split(&script).unwrap();
    let settings = args.windows(2).find(|p| p[0] == "--settings").unwrap();
    let settings: Value = serde_json::from_str(&settings[1]).unwrap();
    assert_eq!(
        settings["permissions"]["deny"],
        serde_json::json!([
            format!("Read(/{}/private-fixture)", config.display()),
            "Bash(private-fixture)"
        ])
    );
}
