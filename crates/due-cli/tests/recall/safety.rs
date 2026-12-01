//! What a connected client can and cannot get out of due recall.

use std::process::Command;

use crate::common::*;
#[cfg(feature = "mcp-stdio")]
use due_recall::mcp::{ServeOpts, router_with};
use serde_json::Value;
#[cfg(feature = "mcp-stdio")]
use serde_json::json;
#[cfg(feature = "mcp-stdio")]
use tower_mcp::TestClient;

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
const REDACTED: &str = "[redacted:anthropic]";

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

fn due(f: &Fixture) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
    command
        .env_clear()
        .env("HOME", f.dir.path())
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_ACTIVE_WINDOW_S", "0");
    command
}

fn cli(f: &Fixture, args: &[&str]) -> Value {
    let out = due(f).arg("recall").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn failed_search_logs_redact_the_query_and_any_quoted_expression() {
    let f = fixture();
    let regex = format!("{KEY}(");
    let fts = format!(r#""{KEY}":deploy"#);
    for (args, cause, repeats_query) in [
        (&["search", "--regex", &regex][..], "unclosed group", true),
        (&["search", "--fts", &fts], "no such column", true),
        (&["search", KEY, "--offset", "11"], "invalid offset", false),
    ] {
        for (prefix, shown, hidden) in [
            (&["recall"][..], REDACTED, KEY),
            (&["recall", "--no-redact"], KEY, REDACTED),
        ] {
            let out = due(&f)
                .args(prefix)
                .args(args)
                .env("DUE_RECALL_LOG", "debug")
                .env("DUE_RECALL_OFFSET_MAX", "10")
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert!(out.stdout.is_empty(), "{out:?}");
            let stderr = String::from_utf8(out.stderr).unwrap();
            let (log, error) = stderr.split_once("\ndue recall: ").unwrap();
            assert!(log.contains("search failed"), "{stderr}");
            assert!(log.contains(cause) && error.contains(cause), "{stderr}");
            assert!(!stderr.contains(hidden), "{stderr}");
            assert!(
                log.matches(shown).count() > usize::from(repeats_query),
                "{stderr}"
            );
            assert_eq!(error.contains(shown), repeats_query, "{stderr}");
        }
    }
}

#[test]
fn list_failure_logs_redact_the_timestamp_input() {
    let f = Fixture::new();
    for (args, shown, hidden) in [
        (&["recall", "list", "--since", KEY][..], REDACTED, KEY),
        (
            &["recall", "list", "--no-redact", "--since", KEY],
            KEY,
            REDACTED,
        ),
    ] {
        let out = due(&f)
            .args(args)
            .env("DUE_RECALL_LOG", "debug")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("list failed"), "{stderr}");
        assert_eq!(stderr.matches(shown).count(), 2, "{stderr}");
        assert!(!stderr.contains(hidden), "{stderr}");
    }
}

fn usage_error(f: &Fixture, args: &[&str]) -> String {
    let out = due(f).args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn recall_usage_errors_redact_values_and_keep_clap_wording() {
    let f = Fixture::new();
    let unknown = format!("--{KEY}");
    for args in [
        &["show", ID_A, "--provider", KEY][..],
        &["list", "--limit", KEY],
        &["list", &unknown],
    ] {
        let raw = usage_error(&f, &[&["recall", "--no-redact"], args].concat());
        assert!(raw.contains(KEY), "{raw}");
        let redacted = usage_error(&f, &[&["recall"][..], args].concat());
        assert_eq!(redacted, raw.replace(KEY, REDACTED));
        let late = usage_error(&f, &[&["recall"][..], args, &["--no-redact"]].concat());
        assert_eq!(late, redacted);
    }
    let before_id = usage_error(
        &f,
        &["recall", "show", "--no-redact", ID_A, "--provider", KEY],
    );
    assert!(before_id.contains(KEY), "{before_id}");
    let after_separator = usage_error(&f, &["recall", "show", "--", "--no-redact", KEY]);
    assert!(after_separator.contains(REDACTED), "{after_separator}");
    assert!(!after_separator.contains(KEY), "{after_separator}");
    assert!(!f.paths.home.exists());
}

#[test]
fn recall_help_usage_errors_redact_unrecognized_subcommands() {
    let f = Fixture::new();
    for args in [
        &["help", "recall", KEY][..],
        &["help", "recall", "search", KEY],
    ] {
        let stderr = usage_error(&f, args);
        assert!(
            stderr.contains(&format!("unrecognized subcommand '{REDACTED}'")),
            "{stderr}"
        );
        assert!(!stderr.contains(KEY), "{stderr}");
    }
}

#[test]
fn run_usage_error_preserves_claps_original_bytes() {
    let f = Fixture::new();
    assert_eq!(
        usage_error(&f, &["run", "--provider", KEY]),
        format!(
            "error: invalid value '{KEY}' for '--provider <PROVIDER>'\n  [possible values: claude, codex]\n\nFor more information, try '--help'.\n"
        )
    );
}

#[cfg(feature = "mcp-stdio")]
async fn client(f: &Fixture, opts: ServeOpts) -> TestClient {
    let mut c = TestClient::from_router(router_with(f.ctx(), opts));
    c.initialize().await;
    c
}

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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
    let m = &raw["hits"][0]["matches"][0];
    assert!(
        m["excerpt"]
            .as_str()
            .unwrap()
            .contains("sk-ant-api03-abcdefghij")
    );
    assert_eq!(m["match_offsets"].as_array().unwrap().len(), 1);
}

#[cfg(feature = "mcp-stdio")]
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
