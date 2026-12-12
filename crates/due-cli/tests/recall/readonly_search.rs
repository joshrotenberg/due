#![cfg(unix)]

use std::process::Command;

use crate::common::readonly_fixture::*;
use crate::common::*;
use due_recall::index::{Index, RefreshOpts, db_path};
use due_recall::sessions;
use serde_json::Value;
#[cfg(feature = "mcp-stdio")]
use serde_json::json;
use std::fs;
#[cfg(feature = "mcp-stdio")]
use tower_mcp::TestClient;

fn cli(f: &Fixture, query: &str) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_due"))
        .arg("recall")
        .args(["search", query])
        .env_clear()
        .env("HOME", f.dir.path())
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

#[cfg(feature = "mcp-stdio")]
#[tokio::test]
async fn readonly_search_json_agrees_between_library_cli_and_mcp() {
    let f = fixture();
    let _readonly = ReadOnly::new(&f.paths.home);
    for query in ["checkpointneedle", "absentneedle"] {
        let lib = serde_json::to_value(sessions::search(&f.ctx(), &opts(query)).unwrap()).unwrap();
        assert_eq!(cli(&f, query), lib);
        let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
        client.initialize().await;
        assert_eq!(
            client
                .call_tool_json("search", json!({"query": query}))
                .await,
            lib
        );
    }
}

#[test]
fn immutable_uri_preserves_reserved_characters_and_unicode_in_paths() {
    let mut f = fixture();
    let home = f.dir.path().join("state ?mode=rw&immutable=0#%é");
    fs::rename(&f.paths.home, &home).unwrap();
    f.paths.home = home;
    let _readonly = ReadOnly::new(&f.paths.home);
    let result = sessions::search(&f.ctx(), &opts("checkpointneedle")).unwrap();
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].row.session_id, ID_A);
    assert_stale(&f, &result);
    assert_eq!(
        cli(&f, "checkpointneedle"),
        serde_json::to_value(result).unwrap()
    );
    assert!(
        !f.paths
            .home
            .join(format!("{}-shm", due_recall::index::file_name()))
            .exists()
    );
}

#[test]
fn readonly_wal_search_includes_committed_rows_not_yet_checkpointed() {
    let f = fixture();
    let ctx = f.ctx();
    let path = db_path(&f.paths);
    let checkpoint = fs::read(&path).unwrap();
    let mut writer = Index::open(&ctx.paths, &ctx.limits).unwrap();
    f.claude("-w", ID_A, &[claude_user("/w", "walneedle")], 90);
    writer
        .refresh(&ctx.paths, &ctx.limits, &RefreshOpts::default())
        .unwrap();
    assert_eq!(fs::read(path).unwrap(), checkpoint);
    assert!(
        fs::metadata(
            f.paths
                .home
                .join(format!("{}-wal", due_recall::index::file_name()))
        )
        .unwrap()
        .len()
            > 0
    );
    let _readonly = ReadOnly::new(&f.paths.home);
    let result = sessions::search(&f.ctx(), &opts("walneedle")).unwrap();
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].row.session_id, ID_A);
    assert_stale(&f, &result);
    assert_eq!(cli(&f, "walneedle"), serde_json::to_value(result).unwrap());
    // Keep the writer connected until the guard restores its sidecar permissions.
    drop(_readonly);
    drop(writer);
}

fn assert_stale(f: &Fixture, result: &sessions::SearchResult) {
    assert!(!result.exhaustive);
    let note = result.note.as_deref().unwrap();
    assert!(note.contains("could not be updated"), "{note}");
    assert!(
        note.contains(&db_path(&f.paths).display().to_string()),
        "{note}"
    );
    assert!(note.contains("read-only"), "{note}");
}
