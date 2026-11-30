//! A session's text is held to response_max_chars, and the rest is read by offset
//! (trovador#32).

use std::process::Command;

use crate::common::*;
use due_recall::sessions::{self, Ctx};
use serde_json::Value;
#[cfg(feature = "mcp-stdio")]
use serde_json::json;
#[cfg(feature = "mcp-stdio")]
use tower_mcp::TestClient;

const MAX: usize = 8;

fn small(f: &Fixture) -> Ctx {
    let mut limits = limits();
    limits.response_max_chars = MAX;
    f.ctx_with(limits)
}

fn cli(f: &Fixture, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_due"))
        .arg("recall")
        .args(args)
        .env_clear()
        .env("HOME", f.dir.path())
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_ACTIVE_WINDOW_S", "0")
        .env("TROVADOR_RESPONSE_MAX_CHARS", MAX.to_string())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[cfg(feature = "mcp-stdio")]
async fn mcp(f: &Fixture, args: Value) -> Value {
    let mut c = TestClient::from_router(due_recall::mcp::router(small(f)));
    c.initialize().await;
    c.call_tool_json("sessions", args).await
}

#[tokio::test]
async fn a_long_session_text_is_paged_identically_through_every_door() {
    let f = Fixture::new();
    let ctx = small(&f);
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", "first question"),
            claude_assistant("an answer that runs past the budget"),
        ],
        10,
    );
    let first = sessions::text(&ctx, ID_A, None, 0).unwrap();
    assert_eq!(first.text.chars().count(), MAX);
    let truncated = first.truncated.clone().unwrap();
    assert_eq!(truncated.next_offset, Some(MAX));
    assert_eq!(
        truncated.continue_with.unwrap(),
        format!(
            "due recall text {ID_A} --provider claude --offset {MAX} --expected-revision {}",
            first.revision
        )
    );

    let joined = whole(&ctx, ID_A);
    assert_eq!(
        joined,
        "USER: first question\nASSISTANT: an answer that runs past the budget\n"
    );
    assert_eq!(truncated.total_chars, joined.chars().count());

    let lib = serde_json::to_value(sessions::text(&ctx, ID_A, None, MAX).unwrap()).unwrap();
    assert_eq!(cli(&f, &["text", ID_A, "--offset", &MAX.to_string()]), lib);
    #[cfg(feature = "mcp-stdio")]
    {
        let mut expected = lib;
        let truncated = &mut expected["truncated"];
        let offset = truncated["next_offset"].as_u64().unwrap();
        let cli_hint = truncated["continue_with"].as_str().unwrap();
        truncated["continue_with"] = json!(format!(
            "sessions action=text session_id={ID_A} provider=claude offset={offset} expected_revision={}; CLI: {cli_hint}",
            first.revision
        ));
        let from_mcp = mcp(
            &f,
            json!({"action": "text", "session_id": ID_A, "offset": MAX}),
        )
        .await;
        assert_eq!(from_mcp, expected);
    }
}

/// Every part from offset 0, joined.
fn whole(ctx: &Ctx, id: &str) -> String {
    let mut text = String::new();
    let mut next = Some(0);
    while let Some(offset) = next {
        let part = sessions::text(ctx, id, None, offset).unwrap();
        assert!(part.text.chars().count() <= ctx.limits.response_max_chars.max(1));
        text.push_str(&part.text);
        next = part.truncated.and_then(|t| t.next_offset);
    }
    text
}
