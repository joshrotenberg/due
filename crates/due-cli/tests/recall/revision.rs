//! A transcript or text page reports the revision of the session it was read from, and a
//! continuation that names an earlier revision is refused instead of read (trovador#83).

use std::fs;
use std::io::Write;
use std::process::Command;

use crate::common::*;
use due_recall::sessions;
use serde_json::{Value, json};
use tower_mcp::TestClient;

fn claude_fixture() -> (Fixture, std::path::PathBuf) {
    let f = Fixture::new();
    let path = f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", "first question"),
            claude_assistant("first answer"),
            claude_user("/w", "second question"),
            claude_assistant("second answer"),
        ],
        60,
    );
    (f, path)
}

fn append(path: &std::path::Path, record: &Value) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(file, "{record}").unwrap();
}

/// Rewrites `path` with `records` and puts the old mtime back, as a restore or `cp -p` would.
fn rewrite_keeping_mtime(path: &std::path::Path, records: &[Value]) {
    let mtime = fs::metadata(path).unwrap().modified().unwrap();
    let body: String = records.iter().map(|r| format!("{r}\n")).collect();
    fs::write(path, body).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

/// The fixture's records with one letter of the last answer changed: the same size.
fn same_size_rewrite() -> Vec<Value> {
    vec![
        claude_user("/w", "first question"),
        claude_assistant("first answer"),
        claude_user("/w", "second question"),
        claude_assistant("secOnd answer"),
    ]
}

fn cli_output(f: &Fixture, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_due"))
        .arg("recall")
        .args(args)
        .env_clear()
        .env("HOME", f.dir.path())
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_ACTIVE_WINDOW_S", "0")
        .output()
        .expect("run due recall")
}

fn cli(f: &Fixture, args: &[&str]) -> Value {
    let out = cli_output(f, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Whether the call was an error, and its text.
async fn mcp_sessions(f: &Fixture, args: Value) -> (bool, String) {
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let r = client.call_tool("sessions", args).await;
    (r.is_error, r.all_text())
}

#[tokio::test]
async fn both_doors_return_the_library_page_for_a_matching_expected_revision() {
    let (f, _) = claude_fixture();
    let ctx = f.ctx();
    let t = sessions::transcript(&ctx, ID_A, None, 1, Some(2)).unwrap();
    let lib_t = serde_json::to_value(&t).unwrap();
    let x = sessions::text(&ctx, ID_A, None, 0).unwrap();
    let lib_x = serde_json::to_value(&x).unwrap();
    assert_eq!(lib_t["revision"], t.revision);

    let r = t.revision.as_str();
    assert_eq!(
        cli(
            &f,
            &[
                "transcript",
                ID_A,
                "--offset",
                "1",
                "--limit",
                "2",
                "--expected-revision",
                r
            ]
        ),
        lib_t
    );
    let (err, text) = mcp_sessions(
        &f,
        json!({"action": "transcript", "session_id": ID_A, "offset": 1, "limit": 2, "expected_revision": r}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), lib_t);

    assert_eq!(
        cli(&f, &["text", ID_A, "--expected-revision", &x.revision]),
        lib_x
    );
    let (err, text) = mcp_sessions(
        &f,
        json!({"action": "text", "session_id": ID_A, "expected_revision": x.revision}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), lib_x);
}

#[tokio::test]
async fn both_doors_refuse_a_stale_continuation_with_the_same_message_naming_both_revisions() {
    let (f, path) = claude_fixture();
    let ctx = f.ctx();
    let old = sessions::transcript(&ctx, ID_A, None, 0, Some(2))
        .unwrap()
        .revision;
    rewrite_keeping_mtime(&path, &same_size_rewrite());
    let now = sessions::transcript(&ctx, ID_A, None, 0, Some(2))
        .unwrap()
        .revision;

    for action in ["transcript", "text"] {
        let lib = if action == "transcript" {
            sessions::transcript_at(&ctx, ID_A, None, 2, Some(2), Some(&old)).map(|_| ())
        } else {
            sessions::text_at(&ctx, ID_A, None, 2, Some(&old)).map(|_| ())
        }
        .unwrap_err()
        .to_string();
        assert!(lib.contains(&old) && lib.contains(&now), "{lib}");

        let out = cli_output(
            &f,
            &[action, ID_A, "--offset", "2", "--expected-revision", &old],
        );
        assert!(!out.status.success(), "{action}: the CLI returned a page");
        assert!(
            out.stdout.is_empty(),
            "{action}: the CLI printed a page on stdout"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).trim(),
            format!("due recall: {lib}")
        );

        let (err, text) = mcp_sessions(
            &f,
            json!({"action": action, "session_id": ID_A, "offset": 2, "expected_revision": old}),
        )
        .await;
        assert!(err, "{action}: the MCP tool returned a page");
        assert_eq!(text, lib, "{action}: the doors worded it differently");
    }
}

#[tokio::test]
async fn both_doors_return_the_same_grown_page_for_an_appended_session() {
    let (f, path) = claude_fixture();
    let ctx = f.ctx();
    let t = sessions::transcript(&ctx, ID_A, None, 0, Some(2)).unwrap();
    let x = sessions::text(&ctx, ID_A, None, 0).unwrap();
    append(&path, &claude_assistant("written later"));
    let lib_t = serde_json::to_value(
        sessions::transcript_at(&ctx, ID_A, None, 2, Some(2), Some(&t.revision)).unwrap(),
    )
    .unwrap();
    let lib_x =
        serde_json::to_value(sessions::text_at(&ctx, ID_A, None, 0, Some(&x.revision)).unwrap())
            .unwrap();
    assert!(lib_t["grown"]["current_revision"].is_string());
    assert!(lib_x["grown"]["bytes_added"].as_u64().unwrap() > 0);
    assert_eq!(lib_t["revision"], t.revision);

    assert_eq!(
        cli(
            &f,
            &[
                "transcript",
                ID_A,
                "--offset",
                "2",
                "--limit",
                "2",
                "--expected-revision",
                &t.revision
            ]
        ),
        lib_t
    );
    let (err, text) = mcp_sessions(
        &f,
        json!({"action": "transcript", "session_id": ID_A, "offset": 2, "limit": 2, "expected_revision": t.revision}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), lib_t);

    assert_eq!(
        cli(&f, &["text", ID_A, "--expected-revision", &x.revision]),
        lib_x
    );
    let (err, text) = mcp_sessions(
        &f,
        json!({"action": "text", "session_id": ID_A, "expected_revision": x.revision}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), lib_x);
}

#[tokio::test]
async fn both_doors_refuse_a_malformed_revision_with_the_same_message() {
    let (f, _) = claude_fixture();
    let lib = sessions::transcript_at(&f.ctx(), ID_A, None, 0, None, Some("not-a-token"))
        .unwrap_err()
        .to_string();
    let out = cli_output(
        &f,
        &["transcript", ID_A, "--expected-revision", "not-a-token"],
    );
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        format!("due recall: {lib}")
    );
    let (err, text) = mcp_sessions(
        &f,
        json!({"action": "transcript", "session_id": ID_A, "expected_revision": "not-a-token"}),
    )
    .await;
    assert!(err);
    assert_eq!(text, lib);
}
