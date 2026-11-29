//! What a connected client can and cannot get out of due recall.

use std::process::Command;

use crate::common::*;
#[cfg(feature = "recall-mcp-tests")]
use due_recall::mcp::{ServeOpts, router_with};
use serde_json::Value;
#[cfg(feature = "recall-mcp-tests")]
use serde_json::json;
#[cfg(feature = "recall-mcp-tests")]
use tower_mcp::TestClient;

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", &format!("use this key: {KEY} for the deploy")),
            claude_assistant("noted, deploying"),
        ],
        10,
    );
    f
}

fn cli(f: &Fixture, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_due"))
        .arg("recall")
        .args(args)
        .env_clear()
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_ACTIVE_WINDOW_S", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[cfg(feature = "recall-mcp-tests")]
async fn client(f: &Fixture, opts: ServeOpts) -> TestClient {
    let mut c = TestClient::from_router(router_with(f.ctx(), opts));
    c.initialize().await;
    c
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn a_secret_in_a_transcript_is_redacted_the_same_way_through_both_doors() {
    let f = fixture();
    let from_cli = cli(&f, &["transcript", ID_A]);
    let text = from_cli["records"][0]["text"].as_str().unwrap();
    assert_eq!(text, "use this key: [redacted:anthropic] for the deploy");

    let mut c = client(&f, ServeOpts::default()).await;
    let from_mcp = c
        .call_tool_json(
            "sessions",
            json!({"action": "transcript", "session_id": ID_A}),
        )
        .await;
    assert_eq!(from_mcp, from_cli);

    let raw = cli(&f, &["--no-redact", "transcript", ID_A]);
    assert!(raw["records"][0]["text"].as_str().unwrap().contains(KEY));
}

#[tokio::test]
async fn search_finds_a_session_by_its_secret_but_returns_it_redacted() {
    let f = fixture();
    let from_cli = cli(&f, &["search", KEY]);
    assert_eq!(from_cli["sessions_matched"], 1);
    let excerpt = from_cli["hits"][0]["matches"][0]["excerpt"]
        .as_str()
        .unwrap();
    assert!(!excerpt.contains("sk-ant-api03"), "{excerpt}");
    assert!(excerpt.contains("[redacted:anthropic]"), "{excerpt}");
    // The query echoed back is redacted too.
    assert!(!from_cli.to_string().contains(KEY));
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn a_search_matching_inside_a_key_returns_it_redacted_through_both_doors() {
    // #22: the excerpt bracketed the match before redaction, which split the key.
    let f = fixture();
    let mut c = client(&f, ServeOpts::default()).await;
    for args in [vec!["search", "api03"], vec!["search", "abc", "--regex"]] {
        let from_cli = cli(&f, &args);
        assert_eq!(from_cli["sessions_matched"], 1, "{args:?}");
        let text = from_cli.to_string();
        assert!(!text.contains("abcdefghijklmnop"), "{args:?}: {text}");
        assert!(text.contains("[redacted:anthropic]"), "{args:?}");
        let mcp_args = if args.len() == 3 {
            json!({"query": args[1], "regex": true})
        } else {
            json!({"query": args[1]})
        };
        let from_mcp = c.call_tool_json("search", mcp_args).await;
        assert!(
            !from_mcp.to_string().contains("abcdefghijklmnop"),
            "{args:?}"
        );
    }
    let raw = cli(&f, &["--no-redact", "search", "api03"]);
    assert!(raw.to_string().contains("sk-ant-[api03]-abcdefghij"));
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn generic_secrets_in_json_tool_arguments_are_redacted() {
    // #23: quoted JSON names passed through the assignment rule.
    let f = Fixture::new();
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", "DB_PASSWORD=synthetic-passphrase"),
            claude_tool_use(
                "login",
                json!({"password": "synthetic-passphrase", "api_key": "synthetic-generic-key",
                       "token": "synthetic-access-token", "max_tokens": 4000}),
            ),
        ],
        10,
    );
    let t = cli(&f, &["transcript", ID_A]);
    let text = t.to_string();
    for secret in [
        "synthetic-passphrase",
        "synthetic-generic-key",
        "synthetic-access-token",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    assert!(text.contains("4000"), "a numeric limit is not a secret");
    // The search still finds it (the index is not redacted); its excerpts must not show it.
    let s = cli(&f, &["search", "synthetic-passphrase"]);
    assert_eq!(s["sessions_matched"], 1);
    assert!(
        !s["hits"][0]["matches"]
            .to_string()
            .contains("synthetic-passphrase"),
        "{s}"
    );
    let mut c = client(&f, ServeOpts::default()).await;
    let m = c
        .call_tool_json(
            "sessions",
            json!({"action": "transcript", "session_id": ID_A}),
        )
        .await;
    assert!(!m.to_string().contains("synthetic-access-token"));
}
