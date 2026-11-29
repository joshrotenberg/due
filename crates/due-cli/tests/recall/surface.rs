use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

use crate::common::{
    Fixture, ID_A, ID_B, claude_assistant, claude_user, codex_meta, codex_user_item,
};

fn command(f: &Fixture) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
    command
        .arg("recall")
        .env_clear()
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("TROVADOR_ACTIVE_WINDOW_S", "0")
        .env("TROVADOR_PROGRESS", "0");
    command
}

fn recall(f: &Fixture, args: &[&str]) -> Output {
    command(f).args(args).output().unwrap()
}

fn success(f: &Fixture, args: &[&str]) -> Value {
    successful_json(recall(f, args))
}

fn successful_json(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).expect("one JSON document")
}

#[test]
fn recall_tunables_take_precedence_over_legacy_values() {
    let f = Fixture::new();
    f.claude("-w", ID_A, &[claude_user("/w", "hello")], 100);
    let report = successful_json(
        command(&f)
            .arg("doctor")
            .env("TROVADOR_RECORD_CHARS", "900")
            .env("DUE_RECALL_RECORD_CHARS", "600")
            .env("TROVADOR_INCLUDE_AUTOMATED", "true")
            .env("DUE_RECALL_INCLUDE_AUTOMATED", "false")
            .output()
            .unwrap(),
    );
    assert_eq!(report["limits"]["record_chars"], 600);
    assert_eq!(report["limits"]["include_automated"], false);
}

#[test]
fn recall_builds_its_index_only_in_the_resolved_cache_directory() {
    let f = Fixture::new();
    f.claude("-w", ID_A, &[claude_user("/w", "index this")], 100);
    let home = f.dir.path();
    let legacy_override = home.join("legacy-state");
    let legacy_indexes = [
        legacy_override.join("index.db"),
        home.join(".trovador/index.db"),
    ];
    for index in &legacy_indexes {
        fs::create_dir_all(index.parent().unwrap()).unwrap();
        fs::write(index, b"legacy index placeholder").unwrap();
    }
    let xdg_cache = home.join("xdg-cache");
    let home_cache = home.join(".cache/due/recall");
    for (xdg, expected) in [
        (Some(xdg_cache.as_path()), xdg_cache.join("due/recall")),
        (None, home_cache.clone()),
        (Some(Path::new("")), home_cache.clone()),
        (Some(Path::new("relative-cache")), home_cache),
    ] {
        assert!(!expected.exists());
        let run = |args: &[&str]| {
            let mut due = command(&f);
            due.current_dir(home)
                .env_remove("DUE_RECALL_HOME")
                .env("HOME", home)
                .env("TROVADOR_HOME", &legacy_override);
            if let Some(path) = xdg {
                due.env("XDG_CACHE_HOME", path);
            }
            successful_json(due.args(args).output().unwrap())
        };

        let hits = run(&["search", "index"]);
        assert_eq!(hits["sessions_matched"], 1);
        let index = expected.join("index.db");
        assert!(index.is_file(), "{}", index.display());

        let report = run(&["doctor"]);
        assert_eq!(report["home"], expected.to_str().unwrap());
        assert_eq!(report["index"]["path"], index.to_str().unwrap());

        // Start the next search with an empty cache and the same provider files.
        fs::remove_dir_all(expected).unwrap();
    }
    assert!(!home.join("relative-cache").exists());
    for legacy_index in legacy_indexes {
        assert_eq!(
            fs::read(&legacy_index).unwrap(),
            b"legacy index placeholder"
        );
        let entries: Vec<_> = fs::read_dir(legacy_index.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries, [legacy_index]);
    }
}

#[test]
fn all_seven_commands_read_fixture_history_as_json() {
    let f = Fixture::new();
    f.claude(
        "-payments",
        ID_A,
        &[
            claude_user("/payments", "connection reset"),
            claude_assistant("retrying"),
        ],
        120,
    );
    f.codex(
        ID_B,
        &[
            codex_meta("/reports", json!("cli")),
            codex_user_item("connection only"),
        ],
        90,
    );

    let indexed = success(&f, &["index", "--rebuild"]);
    assert_eq!(indexed["refresh"]["reindexed"], 2);
    assert!(f.paths.home.join("index.db").is_file());

    let report = success(&f, &["doctor"]);
    assert_eq!(report["ok"], true);
    assert_eq!(report["home"], f.paths.home.to_str().unwrap());
    assert_eq!(report["archives"][0]["sessions"], 1);

    let hits = success(&f, &["search", "connection reset", "--per-session", "1"]);
    assert_eq!(hits["query"], "connection reset");
    assert_eq!(hits["sessions_matched"], 1);
    assert_eq!(hits["hits"][0]["session_id"], ID_A);

    let list = success(&f, &["list", "--provider", "codex", "--project", "REPORT"]);
    assert_eq!(list["returned"], 1);
    assert_eq!(list["sessions"][0]["session_id"], ID_B);

    let detail = success(&f, &["show", "aaaa", "--provider", "claude"]);
    assert_eq!(detail["session_id"], ID_A);
    assert!(
        detail["open_with"]
            .as_str()
            .unwrap()
            .contains("claude --resume")
    );

    let page = success(&f, &["transcript", ID_A, "--offset", "1", "--limit", "1"]);
    assert_eq!(page["records"][0]["text"], "retrying");

    let text = success(&f, &["text", ID_A]);
    assert_eq!(text["session_id"], ID_A);
    let contents = text["text"].as_str().unwrap();
    assert!(contents.contains("connection reset") && contents.contains("retrying"));
}

#[test]
fn group_redaction_can_be_disabled_before_or_after_the_subcommand() {
    let f = Fixture::new();
    let key = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    f.claude("-w", ID_A, &[claude_user("/w", key)], 100);
    let result = success(&f, &["transcript", ID_A]);
    assert_eq!(result["records"][0]["text"], "[redacted:anthropic]");
    for args in [
        ["--no-redact", "transcript", ID_A],
        ["transcript", ID_A, "--no-redact"],
    ] {
        let result = success(&f, &args);
        assert_eq!(result["records"][0]["text"], key);
    }
}

#[test]
fn missing_search_words_are_a_usage_error() {
    let f = Fixture::new();
    let out = recall(&f, &["search"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8(out.stderr).unwrap().contains("<QUERY>"));
    assert!(!f.paths.home.exists());
}

#[test]
fn recall_commands_reject_stray_arguments() {
    let f = Fixture::new();
    for args in [
        &["search", "needle", "stray"][..],
        &["list", "stray"],
        &["show", ID_A, "stray"],
        &["transcript", ID_A, "stray"],
        &["text", ID_A, "stray"],
        &["index", "stray"],
        &["doctor", "stray"],
    ] {
        assert_unexpected_argument(&f, args, "stray");
    }
    assert!(!f.paths.home.exists());
}

#[test]
fn optional_visibility_values_require_an_equals_sign() {
    let f = Fixture::new();
    for flag in [
        "--include-active",
        "--include-automated",
        "--include-subagents",
    ] {
        assert_unexpected_argument(&f, &["search", "needle", flag, "false"], "false");
    }
    for flag in ["--include-automated", "--include-subagents"] {
        assert_unexpected_argument(&f, &["list", flag, "false"], "false");
    }
    assert!(!f.paths.home.exists());
}

fn assert_unexpected_argument(f: &Fixture, args: &[&str], stray: &str) {
    let out = recall(f, args);
    assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains(&format!("unexpected argument '{stray}'")),
        "{args:?}: {stderr}"
    );
}

#[test]
fn doctor_prints_a_json_report_on_failure() {
    let f = Fixture::new();
    let out = recall(&f, &["doctor"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["problems"][0]["severity"], "error");
}
