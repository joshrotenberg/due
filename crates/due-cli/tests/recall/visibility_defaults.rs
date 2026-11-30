//! Configured defaults for the three groups search and list hide (`TROVADOR_INCLUDE_*`),
//! and explicit choices on each call overriding them in both directions.
//!
//! Before, `include_active`, `include_automated` and `include_subagents` were plain
//! booleans: a default could not be changed, and a caller could not ask to hide a group,
//! since `false` and "not given" were the same value.

use std::process::Command;

use crate::common::*;
use due_recall::Limits;
use due_recall::index::SearchOpts;
use due_recall::sessions::{self, Ctx};
use serde_json::{Value, json};

const NEEDLE: &str = "zqvisibilityneedle";

/// One session in each group, all matching NEEDLE: A ordinary, B automated (`codex exec`),
/// C a subagent, D written moments ago.
fn fixture() -> Fixture {
    let f = Fixture::new();
    f.claude("-w", ID_A, &[claude_user("/w", NEEDLE)], 3_600);
    f.codex(
        ID_B,
        &[codex_meta("/w", json!("exec")), codex_user_item(NEEDLE)],
        3_600,
    );
    f.codex(
        ID_C,
        &[
            codex_meta(
                "/w",
                json!({"subagent": {"thread_spawn": {"agent_nickname": "Darwin"}}}),
            ),
            codex_user_item(NEEDLE),
        ],
        3_600,
    );
    f.claude("-w", ID_D, &[claude_user("/w", NEEDLE)], 0);
    f
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn ids(v: &[&str]) -> Vec<String> {
    sorted(v.iter().map(|s| s.to_string()).collect())
}

fn cli(f: &Fixture, env: &[(&str, &str)], args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_due"))
        .arg("recall")
        .args(args)
        .env_clear()
        .env("HOME", f.dir.path())
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_ACTIVE_WINDOW_S", "600")
        .envs(env.iter().copied())
        .output()
        .expect("run due recall");
    assert!(
        out.status.success(),
        "due recall {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is one JSON document")
}

fn hit_ids(v: &Value) -> Vec<String> {
    sorted(
        v["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["session_id"].as_str().unwrap().to_string())
            .collect(),
    )
}

fn session_ids(v: &Value) -> Vec<String> {
    sorted(
        v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["session_id"].as_str().unwrap().to_string())
            .collect(),
    )
}

const ALL_ON: &[(&str, &str)] = &[
    ("TROVADOR_INCLUDE_ACTIVE", "1"),
    ("TROVADOR_INCLUDE_AUTOMATED", "true"),
    ("TROVADOR_INCLUDE_SUBAGENTS", "yes"),
];

#[test]
fn the_cli_reads_the_defaults_from_the_environment_and_takes_both_flag_forms() {
    let f = fixture();
    assert_eq!(
        hit_ids(&cli(&f, &[], &["search", NEEDLE])),
        searched(&ctx(&f, false), SearchOpts::default())
    );
    assert_eq!(
        hit_ids(&cli(&f, ALL_ON, &["search", NEEDLE])),
        searched(&ctx(&f, true), SearchOpts::default())
    );
    assert_eq!(
        hit_ids(&cli(
            &f,
            ALL_ON,
            &["search", NEEDLE, "--include-subagents=false"]
        )),
        ids(&[ID_A, ID_B, ID_D])
    );
    assert_eq!(
        hit_ids(&cli(&f, &[], &["search", NEEDLE, "--include-automated"])),
        ids(&[ID_A, ID_B])
    );
    assert_eq!(
        session_ids(&cli(&f, ALL_ON, &["list", "--include-automated=false"])),
        ids(&[ID_A, ID_C, ID_D])
    );
}

fn ctx(f: &Fixture, all: bool) -> Ctx {
    f.ctx_with(Limits {
        active_window_s: 600,
        include_active: all,
        include_automated: all,
        include_subagents: all,
        ..limits()
    })
}

fn searched(ctx: &Ctx, opts: SearchOpts) -> Vec<String> {
    let r = sessions::search(
        ctx,
        &SearchOpts {
            query: NEEDLE.into(),
            ..opts
        },
    )
    .unwrap();
    sorted(r.hits.into_iter().map(|h| h.row.session_id).collect())
}

#[test]
fn doctor_reports_the_configured_defaults() {
    let f = fixture();
    let report = cli(&f, ALL_ON, &["doctor"]);
    for k in ["include_active", "include_automated", "include_subagents"] {
        assert_eq!(report["limits"][k], json!(true), "{k}");
    }
    let report = cli(&f, &[], &["doctor"]);
    assert_eq!(report["limits"]["include_subagents"], json!(false));
}
