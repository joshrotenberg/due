//! Progress lines and diagnostics on stderr. stdout carries one JSON document whatever
//! either of them prints.
//!
//! The first search after an install ran for seconds with nothing on
//! stderr, and the library emitted almost no `tracing` events, so `TROVADOR_LOG=debug`
//! showed nothing either.

use std::process::Command;

use crate::common::*;
use serde_json::Value;

const NEEDLE: &str = "zqprogressneedle";

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.claude("-w", ID_A, &[claude_user("/w", NEEDLE)], 3_600);
    f.claude("-w", ID_B, &[claude_user("/w", "other")], 3_600);
    f
}

fn command(f: &Fixture, env: &[(&str, &str)], args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_due"));
    c.arg("recall")
        .args(args)
        .env_clear()
        .env("HOME", f.dir.path())
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .envs(env.iter().copied());
    c
}

/// Runs a command to completion: its stdout parsed as one JSON document, and its stderr.
fn run(f: &Fixture, env: &[(&str, &str)], args: &[&str]) -> (Value, String) {
    let out = command(f, env, args).output().expect("run due recall");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "due recall {args:?} failed: {stderr}");
    let stdout = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}); stderr: {stderr}"));
    (stdout, stderr)
}

const PROGRESS_NOW: &[(&str, &str)] = &[
    ("TROVADOR_PROGRESS", "1"),
    ("TROVADOR_PROGRESS_AFTER_MS", "0"),
];

#[test]
fn an_index_build_prints_its_plan_and_summary_on_stderr_and_stdout_stays_json() {
    let f = fixture();
    let (out, stderr) = run(&f, PROGRESS_NOW, &["index"]);
    assert_eq!(out["refresh"]["reindexed"], 2);
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(
        lines[0], "due recall: indexing 2 session files (2 new)",
        "{stderr}"
    );
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("due recall: indexed 2 session files in "),
        "{stderr}"
    );
}

#[test]
fn a_refresh_shorter_than_the_delay_prints_nothing() {
    // A search usually finds a few grown files; announcing them on every search at a
    // terminal would be noise.
    let f = fixture();
    let (_, stderr) = run(&f, &[("TROVADOR_PROGRESS", "1")], &["index"]);
    assert_eq!(stderr, "");
}

#[test]
fn a_refresh_with_nothing_to_do_prints_nothing() {
    let f = fixture();
    run(&f, &[], &["index"]);
    let (out, stderr) = run(&f, PROGRESS_NOW, &["search", NEEDLE]);
    assert_eq!(out["coverage"]["refresh"]["unchanged"], 2);
    assert_eq!(stderr, "");
}

#[test]
fn with_progress_off_and_the_default_filter_stderr_is_empty() {
    let f = fixture();
    let (_, stderr) = run(
        &f,
        &[
            ("TROVADOR_PROGRESS", "0"),
            ("TROVADOR_PROGRESS_AFTER_MS", "0"),
        ],
        &["search", NEEDLE],
    );
    assert_eq!(stderr, "");
}

#[test]
fn the_default_filter_reports_a_corrupt_compressed_archive_from_an_index_worker() {
    let f = Fixture::new();
    let path = f.codex_zstd(
        ID_A,
        &[codex_meta("/w", serde_json::json!("cli"))],
        100,
        false,
    );
    std::fs::write(&path, b"invalid zstd frame").unwrap();

    let (out, stderr) = run(&f, &[("TROVADOR_PROGRESS", "0")], &["index"]);
    assert_eq!(out["refresh"]["failed"], 1);
    assert!(stderr.contains("WARN"), "{stderr}");
    assert!(stderr.contains("trovador::archive"), "{stderr}");
    assert!(
        stderr.contains("could not read archive metadata"),
        "{stderr}"
    );
    assert!(stderr.contains(path.to_str().unwrap()), "{stderr}");
}

#[test]
fn a_search_that_discards_the_index_says_why_it_is_slow() {
    let f = fixture();
    run(&f, &[], &["index"]);
    let mut env = PROGRESS_NOW.to_vec();
    env.push(("TROVADOR_RECORD_CHARS", "1234"));
    let (out, stderr) = run(&f, &env, &["search", NEEDLE]);
    assert_eq!(out["sessions_matched"], 1);
    assert!(
        stderr.starts_with(
            "due recall: the index was built by another version or with other settings; building it again\n"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("due recall: indexing 2 session files (2 new); for up to "),
        "{stderr}"
    );
}

#[test]
fn info_logging_at_a_terminal_does_not_print_progress_twice() {
    let f = fixture();
    let mut env = PROGRESS_NOW.to_vec();
    env.push(("TROVADOR_LOG", "info"));
    let (_, stderr) = run(&f, &env, &["index"]);
    assert_eq!(
        stderr.matches("indexing 2 session files").count(),
        1,
        "{stderr}"
    );
}

#[test]
fn with_progress_off_info_logging_still_carries_the_progress_events() {
    let f = fixture();
    let (_, stderr) = run(
        &f,
        &[
            ("TROVADOR_PROGRESS", "0"),
            ("TROVADOR_PROGRESS_AFTER_MS", "0"),
            ("TROVADOR_LOG", "info"),
        ],
        &["index"],
    );
    assert!(stderr.contains("trovador::progress"), "{stderr}");
    assert!(stderr.contains("indexing 2 session files"), "{stderr}");
}

#[test]
fn debug_logging_names_each_phase_and_leaves_stdout_alone() {
    let f = fixture();
    let (out, stderr) = run(
        &f,
        &[("TROVADOR_LOG", "debug"), ("TROVADOR_PROGRESS", "0")],
        &["search", NEEDLE],
    );
    assert_eq!(out["sessions_matched"], 1);
    for phase in [
        "scanned archive root",
        "creating index",
        "refresh plan",
        "refresh done",
        "search",
    ] {
        assert!(stderr.contains(phase), "no {phase:?} in {stderr}");
    }
    assert!(
        !stderr.contains("\x1b["),
        "colour codes when stderr is not a terminal"
    );
    assert!(!stderr.contains("projected"), "per-file lines are trace");
}

#[test]
fn trace_logging_adds_one_line_per_file_indexed() {
    let f = fixture();
    let (_, stderr) = run(
        &f,
        &[
            ("TROVADOR_LOG", "trovador=trace"),
            ("TROVADOR_PROGRESS", "0"),
        ],
        &["index"],
    );
    assert_eq!(stderr.matches(" projected ").count(), 2, "{stderr}");
}

#[test]
fn recall_log_and_progress_settings_override_legacy_values() {
    let f = fixture();
    let (_, stderr) = run(
        &f,
        &[
            ("TROVADOR_LOG", "off"),
            ("DUE_RECALL_LOG", "trovador=trace"),
            ("TROVADOR_PROGRESS", "1"),
            ("DUE_RECALL_PROGRESS", "0"),
            ("TROVADOR_PROGRESS_AFTER_MS", "0"),
        ],
        &["index"],
    );
    assert_eq!(stderr.matches(" projected ").count(), 2, "{stderr}");
    assert!(
        !stderr.lines().any(|line| line.starts_with("due recall: ")),
        "{stderr}"
    );
}

#[test]
fn logged_queries_are_redacted() {
    let f = fixture();
    let key = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    let (_, stderr) = run(
        &f,
        &[("TROVADOR_LOG", "debug"), ("TROVADOR_PROGRESS", "0")],
        &["search", key],
    );
    assert!(stderr.contains("[redacted:anthropic]"), "{stderr}");
    assert!(!stderr.contains(key));
}
