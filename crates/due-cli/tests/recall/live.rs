//! CLI and MCP parity on the real archives. This test is ignored by default.

use std::time::SystemTime;

use due_recall::index::SearchOpts;
use due_recall::sessions::{self, Ctx, ListOpts};
use serde_json::{Value, json};

use crate::common::live_fixture::*;

fn cli(ctx: &Ctx, args: &[&str]) -> Value {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_due"))
        .arg("recall")
        .args(args)
        .env("TROVADOR_CLAUDE_ARCHIVE", &ctx.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &ctx.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &ctx.paths.codex_archived)
        .env("DUE_RECALL_HOME", &ctx.paths.home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// What the doors serve: the library's answer through the same redaction.
fn served(v: impl serde::Serialize) -> Value {
    let mut v = serde_json::to_value(v).unwrap();
    due_recall::redact::redact_value(&mut v);
    v
}

/// Drops what legitimately varies between two calls a moment apart: rows for sessions
/// being written, and refresh timings.
fn stable(mut v: Value, since: SystemTime) -> Value {
    let cutoff = humantime::format_rfc3339_millis(since).to_string();
    for key in ["sessions", "hits"] {
        if let Some(rows) = v.get_mut(key).and_then(Value::as_array_mut) {
            rows.retain(|r| r["modified"].as_str().is_some_and(|m| m < cutoff.as_str()));
        }
    }
    if let Some(obj) = v.as_object_mut() {
        // Counts of what the defaults hid move as sessions cross the active window
        // between two calls a moment apart, and the note quotes those counts.
        for k in [
            "coverage",
            "total_sessions",
            "examined",
            "returned",
            "offset",
            "next_offset",
            "truncated",
            "sessions_matched",
            "hidden",
            "hidden_automated",
            "note",
            "absence_is_proof",
        ] {
            obj.remove(k);
        }
    }
    v
}

#[tokio::test]
#[ignore = "reads this machine's real archives"]
async fn the_cli_and_mcp_return_the_library_answer_on_real_data() {
    let l = live();
    let ctx = l.ctx.clone();
    let mut client = tower_mcp::TestClient::from_router(due_recall::mcp::router(ctx.clone()));
    client.initialize().await;

    let lib = served(
        sessions::list(
            &ctx,
            &ListOpts {
                limit: Some(50),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let since = l.started;
    assert_eq!(
        stable(cli(&ctx, &["list", "--limit", "50"]), since),
        stable(lib.clone(), since)
    );
    assert_eq!(
        stable(
            client
                .call_tool_json("sessions", json!({"action": "list", "limit": 50}))
                .await,
            since
        ),
        stable(lib, since)
    );

    for e in l
        .sample
        .iter()
        .filter(|e| !written_during_run(e, since))
        .take(5)
    {
        let lib = served(sessions::show(&ctx, &e.session_id, Some(e.provider)).unwrap());
        let args = ["show", &e.session_id, "--provider", e.provider.as_str()];
        assert_eq!(cli(&ctx, &args), lib, "{}", who(e));
        assert_eq!(
            client
                .call_tool_json(
                    "sessions",
                    json!({"action": "show", "session_id": e.session_id, "provider": e.provider})
                )
                .await,
            lib,
            "{}",
            who(e)
        );
    }

    let q = SearchOpts {
        query: "the".into(),
        limit: Some(10),
        ..Default::default()
    };
    let lib = stable(served(sessions::search(&ctx, &q).unwrap()), since);
    assert_eq!(
        stable(cli(&ctx, &["search", "the", "--limit", "10"]), since),
        lib
    );
    assert_eq!(
        stable(
            client
                .call_tool_json("search", json!({"query": "the", "limit": 10}))
                .await,
            since
        ),
        lib
    );
}
