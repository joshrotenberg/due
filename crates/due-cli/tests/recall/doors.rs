//! The CLI and the MCP tool must return what the library returns. spike had four separate
//! bugs from its two doors computing the same answer differently.

use std::process::{Command, Output};

use crate::common::*;
#[cfg(feature = "recall-mcp-tests")]
use due_recall::sessions::{self, ListOpts};
#[cfg(feature = "recall-mcp-tests")]
use serde_json::Value;
use serde_json::json;
#[cfg(feature = "recall-mcp-tests")]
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

fn cli_output(f: &Fixture, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_due"))
        .arg("recall")
        .args(args)
        .env_clear()
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_ACTIVE_WINDOW_S", "0")
        .output()
        .expect("run due recall")
}

#[cfg(feature = "recall-mcp-tests")]
fn cli(f: &Fixture, args: &[&str]) -> Value {
    let out = cli_output(f, args);
    assert!(
        out.status.success(),
        "due recall {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is one JSON document")
}

#[cfg(feature = "recall-mcp-tests")]
async fn mcp_tool(f: &Fixture, tool: &str, args: Value) -> Value {
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    client.call_tool_json(tool, args).await
}

#[cfg(feature = "recall-mcp-tests")]
async fn mcp(f: &Fixture, args: Value) -> Value {
    mcp_tool(f, "sessions", args).await
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn list_is_identical_from_the_library_the_cli_and_the_mcp_tool() {
    let f = fixture();
    let lib =
        serde_json::to_value(sessions::list(&f.ctx(), &ListOpts::default()).unwrap()).unwrap();
    assert_eq!(lib["returned"], 2);
    assert_eq!(cli(&f, &["list"]), lib);
    assert_eq!(mcp(&f, json!({"action": "list"})).await, lib);
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn show_and_transcript_are_identical_through_both_doors() {
    let f = fixture();
    let ctx = f.ctx();
    let show = serde_json::to_value(sessions::show(&ctx, "bbbb", None).unwrap()).unwrap();
    assert_eq!(cli(&f, &["show", "bbbb"]), show);
    assert_eq!(
        mcp(&f, json!({"action": "show", "session_id": "bbbb"})).await,
        show
    );

    let page =
        serde_json::to_value(sessions::transcript(&ctx, ID_A, None, 1, Some(1)).unwrap()).unwrap();
    assert_eq!(page["records"][0]["type"], "tool_call");
    assert_eq!(
        cli(&f, &["transcript", ID_A, "--offset", "1", "--limit", "1"]),
        page
    );
    assert_eq!(
        mcp(
            &f,
            json!({"action": "transcript", "session_id": ID_A, "offset": 1, "limit": 1})
        )
        .await,
        page
    );
}

#[cfg(feature = "recall-mcp-tests")]
fn without_timing(mut v: Value) -> Value {
    if let Some(r) = v.pointer_mut("/coverage/refresh") {
        r.as_object_mut().unwrap().remove("ms");
    }
    v
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn project_filter_is_ascii_case_insensitive_in_list_and_search_through_both_doors() {
    let f = Fixture::new();
    f.claude(
        "-w-MyProj",
        ID_A,
        &[claude_user("/w/MyProj/É", "alpha")],
        20,
    );
    // Issue #31: listing before searching must not hide a project that search finds.
    let cold = cli(&f, &["list", "--project", "myproj"]);
    assert_eq!(cold["returned"], 1);
    assert_eq!(
        mcp(&f, json!({"action": "list", "project": "myproj"})).await,
        cold
    );
    sessions::reindex(&f.ctx(), false).unwrap();
    for (project, expected) in [
        ("myproj", 1),
        ("MYPROJ", 1),
        ("MyProj/É", 1),
        ("myproj/é", 0),
        ("missing", 0),
    ] {
        let listed = cli(&f, &["list", "--project", project]);
        assert_eq!(listed["returned"], expected, "{project}");
        assert_eq!(
            mcp(&f, json!({"action": "list", "project": project})).await,
            listed
        );
        let searched = without_timing(cli(&f, &["search", "alpha", "--project", project]));
        assert_eq!(searched["sessions_matched"], expected, "{project}");
        assert_eq!(
            without_timing(
                mcp_tool(&f, "search", json!({"query": "alpha", "project": project})).await
            ),
            searched
        );
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn search_is_identical_from_the_library_the_cli_and_the_mcp_tool() {
    let f = fixture();
    // Index once so every door sees the same unchanged archive.
    sessions::reindex(&f.ctx(), false).unwrap();
    let opts = due_recall::index::SearchOpts {
        query: "question".into(),
        ..Default::default()
    };
    let lib =
        without_timing(serde_json::to_value(sessions::search(&f.ctx(), &opts).unwrap()).unwrap());
    assert_eq!(lib["sessions_matched"], 2);
    assert_eq!(lib["coverage"]["refresh"]["unchanged"], 2);
    assert_eq!(without_timing(cli(&f, &["search", "question"])), lib);
    assert_eq!(
        without_timing(mcp_tool(&f, "search", json!({"query": "question"})).await),
        lib
    );
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn the_provider_filter_is_identical_through_both_doors() {
    let f = fixture();
    sessions::reindex(&f.ctx(), false).unwrap();
    let opts = due_recall::index::SearchOpts {
        query: "question".into(),
        provider: Some(due_recall::Provider::Codex),
        ..Default::default()
    };
    let lib =
        without_timing(serde_json::to_value(sessions::search(&f.ctx(), &opts).unwrap()).unwrap());
    assert_eq!(lib["sessions_matched"], 1);
    assert_eq!(lib["hits"][0]["provider"], "codex");
    assert_eq!(
        without_timing(cli(&f, &["search", "question", "--provider", "codex"])),
        lib
    );
    assert_eq!(
        without_timing(
            mcp_tool(
                &f,
                "search",
                json!({"query": "question", "provider": "codex"})
            )
            .await
        ),
        lib
    );
    let list = cli(&f, &["list", "--provider", "claude"]);
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(list["sessions"][0]["provider"], "claude");
    assert_eq!(
        mcp(&f, json!({"action": "list", "provider": "claude"})).await,
        list
    );
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn session_text_is_identical_through_both_doors() {
    let f = fixture();
    let lib = serde_json::to_value(sessions::text(&f.ctx(), ID_A, None, 0).unwrap()).unwrap();
    assert!(lib["text"].as_str().unwrap().starts_with("USER: "));
    assert_eq!(cli(&f, &["text", ID_A]), lib);
    assert_eq!(
        mcp(&f, json!({"action": "text", "session_id": ID_A})).await,
        lib
    );
}

#[cfg(feature = "recall-mcp-tests")]
async fn assert_unmatchable_query_is_rejected_through_both_doors(query: &str, fts: bool) {
    let f = fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let response = client
        .call_tool("search", json!({"query": query, "fts": fts}))
        .await;
    assert!(response.is_error, "{query:?}: {}", response.all_text());
    assert!(
        response.all_text().contains("cannot match"),
        "{}",
        response.all_text()
    );
    assert!(!response.all_text().contains("\"absence_is_proof\":true"));

    assert!(!due_recall::index::db_path(&f.paths).exists());
    let args = if fts {
        vec!["search", "--fts", "--", query]
    } else {
        vec!["search", "--", query]
    };
    let output = cli_output(&f, &args);
    assert!(
        !output.status.success(),
        "{query:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot match"));
    assert!(output.stdout.is_empty());
    assert!(!due_recall::index::db_path(&f.paths).exists());
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn tokenless_terms_cannot_claim_absence_through_cli_or_mcp() {
    for query in ["->", "-", "...", "\"\"", "question ->", "\u{0345}"] {
        assert_unmatchable_query_is_rejected_through_both_doors(query, false).await;
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn ambiguous_empty_fts_results_have_a_note_and_never_claim_absence_through_both_doors() {
    let f = fixture();
    sessions::reindex(&f.ctx(), false).unwrap();
    for (query, reason) in [
        ("kind:user", "unindexed"),
        ("name:Bash", "unindexed"),
        ("\"name\":Bash", "unindexed"),
        ("\"->\"", "no tokens"),
        ("\"\"", "no tokens"),
        ("\"\u{0345}\"", "no tokens"),
    ] {
        let result = cli(&f, &["search", "--fts", "--", query]);
        assert_eq!(result["sessions_matched"], 0, "{query}");
        assert_eq!(result["absence_is_proof"], false, "{query}");
        assert!(
            result["note"].as_str().unwrap().contains(reason),
            "{result}"
        );
        assert_eq!(
            without_timing(result),
            without_timing(mcp_tool(&f, "search", json!({"query": query, "fts": true})).await)
        );
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn searchable_fts_filters_and_quoted_column_like_text_still_work_through_both_doors() {
    let f = fixture();
    sessions::reindex(&f.ctx(), false).unwrap();
    for query in [
        "text:question",
        "{text}:question",
        "\"kind:user\"",
        "text:question OR text:answer",
    ] {
        let cli_result = cli(&f, &["search", "--fts", "--", query]);
        let mcp_result = mcp_tool(&f, "search", json!({"query": query, "fts": true})).await;
        assert_eq!(
            without_timing(cli_result.clone()),
            without_timing(mcp_result)
        );
        if query != "\"kind:user\"" {
            assert_eq!(cli_result["sessions_matched"], 2, "{query}");
        }
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn pua_tokens_and_ignored_empty_quotes_remain_searchable_through_both_doors() {
    let f = Fixture::new();
    f.claude(
        "-w",
        ID_A,
        &[claude_user("/w", "error: deploy user \u{e0b0}")],
        20,
    );
    sessions::reindex(&f.ctx(), false).unwrap();
    for query in ["\u{e0b0}", "error: \"", "error: \"\""] {
        let result = cli(&f, &["search", "--", query]);
        assert_eq!(result["sessions_matched"], 1, "{query}");
        assert_eq!(
            without_timing(result),
            without_timing(mcp_tool(&f, "search", json!({"query": query})).await)
        );
    }
    for query in [
        "-kind:user",
        "-{kind name}:deploy",
        "deploy OR kind:user",
        "{text kind}:user",
    ] {
        let result = cli(&f, &["search", "--fts", "--", query]);
        assert_eq!(result["sessions_matched"], 1, "{query}");
        assert_eq!(
            without_timing(result),
            without_timing(mcp_tool(&f, "search", json!({"query": query, "fts": true})).await)
        );
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn fts_syntax_errors_preserve_sqlites_message_without_a_column_hint() {
    use due_recall::index::{Index, IndexError, SearchOpts, Visibility};

    let f = fixture();
    let ctx = f.ctx();
    sessions::reindex(&ctx, false).unwrap();
    let index = Index::open(&ctx.paths, &ctx.limits).unwrap();
    for query in ["(", "text:", "deploy OR"] {
        let opts = SearchOpts {
            query: query.into(),
            fts: true,
            ..Default::default()
        };
        let Err(IndexError::Sql(sql_error)) =
            index.search(&opts, &Visibility::default(), 20, 3, true)
        else {
            panic!("expected a raw SQLite error for {query:?}");
        };
        let expected = sql_error.to_string();
        let error = sessions::search(&ctx, &opts).unwrap_err();
        assert!(matches!(error, sessions::Error::Query(_)));
        assert_eq!(error.to_string(), format!("invalid query: {expected}"));
        let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
        client.initialize().await;
        let result = client
            .call_tool("search", json!({"query": query, "fts": true}))
            .await;
        assert!(result.is_error);
        assert_eq!(result.all_text(), format!("invalid query: {expected}"));
        let output = cli_output(&f, &["search", "--fts", "--", query]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("invalid query: {expected}")),
            "{stderr}"
        );
        assert!(!stderr.contains("column filters"), "{stderr}");
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn unquoted_tokenless_fts_words_cannot_prove_absence_through_cli_or_mcp() {
    let f = fixture();
    sessions::reindex(&f.ctx(), false).unwrap();
    for query in [
        "question AND →",
        "question AND \u{0345}",
        "question AND ☺",
        "question AND →*",
        "deploy →",
        "deploy \u{0345}",
    ] {
        let result = cli(&f, &["search", "--fts", "--", query]);
        assert_eq!(result["sessions_matched"], 0, "{query}");
        assert_eq!(result["absence_is_proof"], false, "{query}");
        assert!(
            result["note"].as_str().unwrap().contains("no tokens"),
            "{result}"
        );
        assert_eq!(
            without_timing(result),
            without_timing(mcp_tool(&f, "search", json!({"query": query, "fts": true})).await)
        );
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn ordinary_unquoted_fts_words_operators_and_prefixes_do_not_add_a_query_note() {
    let f = fixture();
    sessions::reindex(&f.ctx(), false).unwrap();
    for query in [
        "question AND neverseen",
        "question NOT question",
        "neverseen OR nonexistent",
        "NEAR(question neverseen)",
        "text : neverseen*",
    ] {
        let result = cli(&f, &["search", "--fts", "--", query]);
        assert_eq!(result["sessions_matched"], 0, "{query}");
        assert_eq!(result["absence_is_proof"], true, "{query}");
        assert!(result.get("note").is_none(), "{result}");
        assert_eq!(
            without_timing(result),
            without_timing(mcp_tool(&f, "search", json!({"query": query, "fts": true})).await)
        );
    }
}

#[test]
fn oversized_regex_is_an_invalid_query_before_index_refresh_through_cli() {
    let f = fixture();
    let out = cli_output(&f, &["search", "--regex", r"\w{100}"]);
    assert_eq!(out.status.code(), Some(1));
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.starts_with("due recall: invalid query"), "{error}");
    assert!(
        error.contains("Compiled regex exceeds size limit"),
        "{error}"
    );
    assert!(!f.paths.home.join("index.db").exists());
}

#[test]
fn invalid_since_is_an_invalid_query_before_index_refresh_through_cli() {
    let f = fixture();
    let out = cli_output(&f, &["search", "question", "--since", "garbage"]);
    assert_eq!(out.status.code(), Some(1));
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.starts_with("due recall: invalid query"), "{error}");
    assert!(!f.paths.home.join("index.db").exists());
}

#[cfg(feature = "recall-mcp-tests")]
fn paging_fixture() -> Fixture {
    let f = Fixture::new();
    for n in 1..=4u32 {
        f.claude(
            "-w",
            &format!("{n:08x}-0000-4000-8000-000000000000"),
            &[claude_user("/w", "pager needle")],
            u64::from(n) * 10,
        );
    }
    f.codex_archived(
        ID_C,
        &[
            codex_meta("/w", json!("cli")),
            codex_user_item("pager needle"),
        ],
        5,
    );
    f
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn a_later_list_page_is_identical_from_the_library_the_cli_and_the_mcp_tool() {
    let f = paging_fixture();
    let lib = serde_json::to_value(
        sessions::list(
            &f.ctx(),
            &ListOpts {
                limit: Some(2),
                offset: 2,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(lib["offset"], 2);
    assert_eq!(lib["next_offset"], 4);
    assert_eq!(cli(&f, &["list", "--limit", "2", "--offset", "2"]), lib);
    assert_eq!(
        mcp(&f, json!({"action": "list", "limit": 2, "offset": 2})).await,
        lib
    );
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn a_later_search_page_is_identical_from_the_library_the_cli_and_the_mcp_tool() {
    let f = paging_fixture();
    sessions::reindex(&f.ctx(), false).unwrap();
    let opts = due_recall::index::SearchOpts {
        query: "pager".into(),
        limit: Some(2),
        offset: 2,
        ..Default::default()
    };
    let lib =
        without_timing(serde_json::to_value(sessions::search(&f.ctx(), &opts).unwrap()).unwrap());
    assert_eq!(lib["offset"], 2);
    assert_eq!(lib["next_offset"], 4);
    assert_eq!(lib["returned"], 2);
    assert_eq!(
        without_timing(cli(
            &f,
            &["search", "pager", "--limit", "2", "--offset", "2"]
        )),
        lib
    );
    assert_eq!(
        without_timing(
            mcp_tool(
                &f,
                "search",
                json!({"query": "pager", "limit": 2, "offset": 2})
            )
            .await
        ),
        lib
    );
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn the_archived_filter_is_identical_through_both_doors_for_list_and_search() {
    let f = paging_fixture();
    sessions::reindex(&f.ctx(), false).unwrap();
    for (flag, value) in [("true", true), ("false", false)] {
        let list = serde_json::to_value(
            sessions::list(
                &f.ctx(),
                &ListOpts {
                    archived: Some(value),
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(list["returned"], if value { 1 } else { 4 });
        assert_eq!(cli(&f, &["list", "--archived", flag]), list, "{flag}");
        assert_eq!(
            mcp(&f, json!({"action": "list", "archived": value})).await,
            list,
            "{flag}"
        );

        let search = without_timing(
            serde_json::to_value(
                sessions::search(
                    &f.ctx(),
                    &due_recall::index::SearchOpts {
                        query: "pager".into(),
                        archived: Some(value),
                        ..Default::default()
                    },
                )
                .unwrap(),
            )
            .unwrap(),
        );
        assert_eq!(search["sessions_matched"], if value { 1 } else { 4 });
        assert_eq!(
            without_timing(cli(&f, &["search", "pager", "--archived", flag])),
            search,
            "{flag}"
        );
        assert_eq!(
            without_timing(
                mcp_tool(&f, "search", json!({"query": "pager", "archived": value})).await
            ),
            search,
            "{flag}"
        );
    }
}

#[cfg(feature = "recall-mcp-tests")]
#[tokio::test]
async fn an_invalid_offset_is_refused_by_both_doors_with_a_readable_error() {
    let f = paging_fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;

    // Above the ceiling: a library error, shown the same way by both doors.
    let too_big = (due_recall::Limits::default().offset_max + 1).to_string();
    let out = cli_output(&f, &["list", "--offset", &too_big]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("invalid offset"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r = client
        .call_tool(
            "sessions",
            json!({"action": "list", "offset": too_big.parse::<u64>().unwrap()}),
        )
        .await;
    assert!(r.is_error);
    assert!(
        r.all_text().starts_with("invalid offset"),
        "{}",
        r.all_text()
    );
    let out = cli_output(&f, &["search", "pager", "--offset", &too_big]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("invalid offset"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r = client
        .call_tool(
            "search",
            json!({"query": "pager", "offset": too_big.parse::<u64>().unwrap()}),
        )
        .await;
    assert!(r.is_error);
    assert!(
        r.all_text().starts_with("invalid offset"),
        "{}",
        r.all_text()
    );

    // Negative or not a number: refused when the input is parsed.
    for bad in ["-1", "two"] {
        let out = cli_output(&f, &["search", "pager", "--offset", bad]);
        assert!(!out.status.success(), "{bad}");
    }
    for bad in [json!(-1), json!("two")] {
        let r = client
            .call_tool("search", json!({"query": "pager", "offset": bad}))
            .await;
        assert!(r.is_error, "{bad}");
    }
}
