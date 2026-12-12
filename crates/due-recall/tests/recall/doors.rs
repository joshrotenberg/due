//! The CLI and the MCP tool must return what the library returns. spike had four separate
//! bugs from its two doors computing the same answer differently.

use crate::common::*;
use due_recall::sessions;
#[cfg(feature = "mcp")]
use serde_json::Value;
use serde_json::json;
#[cfg(feature = "mcp")]
use tower_mcp::TestClient;

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", "claude question"),
            claude_tool_use("Read", json!({"file_path": "/w/a.rs"})),
            claude_assistant("claude answer"),
        ],
        20,
    );
    f.codex(
        ID_B,
        &[
            codex_meta("/w", json!("cli")),
            codex_user_item("codex question"),
            codex_agent_item("codex answer"),
        ],
        10,
    );
    f
}

#[test]
fn find_reads_older_codex_index_rows_without_a_saved_fork_boundary() {
    let f = Fixture::new();
    f.codex(
        ID_B,
        &[
            codex_meta("/w", json!("cli")),
            json!({"type": "event_msg", "timestamp": "2026-10-07T12:00:00Z",
                "payload": {"type": "task_started"}}),
            json!({"type": "response_item", "timestamp": "2026-10-07T12:00:01Z",
                "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "oldrowneedle"}]}}),
        ],
        10,
    );
    let ctx = f.ctx();
    sessions::reindex(&ctx, false).unwrap();
    rusqlite::Connection::open(due_recall::index::db_path(&f.paths))
        .unwrap()
        .execute("UPDATE sessions SET codex_inherited_end = NULL", [])
        .unwrap();

    let result = sessions::find(
        &ctx,
        &due_recall::index::SearchOpts {
            query: "oldrowneedle".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.hits[0].turns_total, Some(1));
    assert_eq!(result.hits[0].matches[0].turn, Some(1));
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn an_unknown_session_is_a_readable_tool_error_not_a_protocol_failure() {
    let f = fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let result = client
        .call_tool("sessions", json!({"action": "show", "session_id": "ffff"}))
        .await;
    assert!(result.is_error);
    assert!(
        result
            .all_text()
            .contains("no archived session matches \"ffff\"")
    );

    let missing = client
        .call_tool("sessions", json!({"action": "transcript"}))
        .await;
    assert!(missing.is_error);
    assert!(missing.all_text().contains("session_id is required"));
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn the_session_resource_matches_show() {
    let f = fixture();
    let show = serde_json::to_value(sessions::show(&f.ctx(), ID_B, None).unwrap()).unwrap();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let res = client
        .read_resource(&format!("session://codex/{ID_B}"))
        .await;
    let body: Value = serde_json::from_str(res.first_text().unwrap()).unwrap();
    assert_eq!(body, show);

    let t = client
        .read_resource(&format!("session://claude/{ID_A}/transcript"))
        .await;
    let body: Value = serde_json::from_str(t.first_text().unwrap()).unwrap();
    assert_eq!(body["records"][0]["text"], "claude question");
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn a_bad_query_is_a_readable_tool_error() {
    let f = fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let r = client
        .call_tool("search", json!({"query": "(", "regex": true}))
        .await;
    assert!(r.is_error);
    assert!(r.all_text().starts_with("invalid query"));
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn the_server_offers_only_tools_that_read() {
    let f = fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let mut names: Vec<String> = client
        .list_tools()
        .await
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["find", "index", "search", "sessions"]);
}

#[test]
fn unmatchable_queries_are_library_errors_even_when_punctuation_exists() {
    let f = fixture();
    f.claude(
        "-w",
        ID_A,
        &[claude_user("/w", "alpha deploy - charlie -> bravo ...")],
        20,
    );
    for (query, fts) in [
        ("->", false),
        ("-", false),
        ("...", false),
        ("\"\"", false),
        ("\u{0345}", false),
    ] {
        let error = sessions::search(
            &f.ctx(),
            &due_recall::index::SearchOpts {
                query: query.into(),
                fts,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(error, sessions::Error::Query(_)),
            "{query:?}: {error}"
        );
        assert!(
            error.to_string().contains("cannot match"),
            "{query:?}: {error}"
        );
        assert!(!due_recall::index::db_path(&f.paths).exists());
    }
    let result = sessions::search(
        &f.ctx(),
        &due_recall::index::SearchOpts {
            query: "->".into(),
            regex: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.sessions_matched, 1);
}

#[test]
fn tokenless_terms_fail_before_an_unopenable_index_is_touched() {
    let f = Fixture::new();
    std::fs::create_dir_all(&f.paths.home).unwrap();
    std::fs::write(due_recall::index::db_path(&f.paths), "not a database").unwrap();
    let error = sessions::search(
        &f.ctx(),
        &due_recall::index::SearchOpts {
            query: "->".into(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(error, sessions::Error::Query(_)), "{error}");
    assert!(error.to_string().contains("->"));
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn oversized_regex_is_an_invalid_query_before_index_refresh_through_mcp() {
    let f = fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let result = client
        .call_tool("search", json!({"query": r"\w{100}", "regex": true}))
        .await;
    assert!(result.is_error);
    let error = result.all_text();
    assert!(error.starts_with("invalid query"), "{error}");
    assert!(
        error.contains("Compiled regex exceeds size limit"),
        "{error}"
    );
    assert!(!f.paths.home.join(due_recall::index::file_name()).exists());
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn invalid_since_is_an_invalid_query_before_index_refresh_through_mcp() {
    let f = fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let result = client
        .call_tool("search", json!({"query": "question", "since": "garbage"}))
        .await;
    assert!(result.is_error);
    let error = result.all_text();
    assert!(error.starts_with("invalid query"), "{error}");
    assert!(!f.paths.home.join(due_recall::index::file_name()).exists());
}
