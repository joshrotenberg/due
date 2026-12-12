//! The CLI and the MCP tool must return what the library returns. spike had four separate
//! bugs from its two doors computing the same answer differently.

use std::process::{Command, Output};

use crate::common::*;
#[cfg(feature = "mcp-stdio")]
use due_recall::sessions::{self, ListOpts};
#[cfg(feature = "mcp-stdio")]
use serde_json::Value;
use serde_json::json;
#[cfg(feature = "mcp-stdio")]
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
        .env("HOME", f.dir.path())
        .env("TROVADOR_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("TROVADOR_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("TROVADOR_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("TROVADOR_ACTIVE_WINDOW_S", "0")
        .output()
        .expect("run due recall")
}

#[cfg(feature = "mcp-stdio")]
fn cli(f: &Fixture, args: &[&str]) -> Value {
    let out = cli_output(f, args);
    assert!(
        out.status.success(),
        "due recall {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is one JSON document")
}

#[cfg(feature = "mcp-stdio")]
async fn mcp_tool(f: &Fixture, tool: &str, args: Value) -> Value {
    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    client.call_tool_json(tool, args).await
}

#[cfg(feature = "mcp-stdio")]
async fn mcp(f: &Fixture, args: Value) -> Value {
    mcp_tool(f, "sessions", args).await
}

#[cfg(feature = "mcp-stdio")]
#[tokio::test]
async fn list_is_identical_from_the_library_the_cli_and_the_mcp_tool() {
    let f = fixture();
    let lib =
        serde_json::to_value(sessions::list(&f.ctx(), &ListOpts::default()).unwrap()).unwrap();
    assert_eq!(lib["returned"], 2);
    assert_eq!(cli(&f, &["list"]), lib);
    assert_eq!(mcp(&f, json!({"action": "list"})).await, lib);
}

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
fn without_timing(mut v: Value) -> Value {
    if let Some(r) = v.pointer_mut("/coverage/refresh") {
        r.as_object_mut().unwrap().remove("ms");
    }
    v
}

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
#[tokio::test]
async fn tokenless_terms_cannot_claim_absence_through_cli_or_mcp() {
    for query in ["->", "-", "...", "\"\"", "question ->", "\u{0345}"] {
        assert_unmatchable_query_is_rejected_through_both_doors(query, false).await;
    }
}

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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
    assert!(!f.paths.home.join(due_recall::index::file_name()).exists());
}

#[test]
fn invalid_since_is_an_invalid_query_before_index_refresh_through_cli() {
    let f = fixture();
    let out = cli_output(&f, &["search", "question", "--since", "garbage"]);
    assert_eq!(out.status.code(), Some(1));
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.starts_with("due recall: invalid query"), "{error}");
    assert!(!f.paths.home.join(due_recall::index::file_name()).exists());
}

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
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

#[cfg(feature = "mcp-stdio")]
#[tokio::test]
async fn transcript_pages_count_skipped_records_and_keep_their_indexes() {
    let f = Fixture::new();
    let attachment = json!({"type":"attachment","attachment":{"type":"total_tokens_reminder"}});
    f.claude("-w", ID_A, &[
        attachment.clone(),
        attachment.clone(),
        claude_user("/w", "start"),
        json!({"type":"attachment","attachment":{"type":"output_style","style":"default"}}),
        json!({"type":"data-flow-record","data":"bookkeeping"}),
        json!({"type":"attachment","attachment":{"type":"file","filename":"data-flow-record","content":{"file":{"content":"keep me"}}}}),
        attachment,
    ], 10);
    for (offset, all_records, skipped, indexes, next) in [
        (None, false, 3, vec![1], Some(4)),
        (Some(0), false, 0, vec![0], Some(1)),
        (Some(4), false, 1, vec![4], None),
        (Some(5), false, 0, vec![5], None),
        (Some(6), false, 0, vec![], None),
        (None, true, 0, vec![0, 1, 2, 3, 4, 5], None),
    ] {
        let limit = if all_records { "10" } else { "1" };
        let mut args = vec!["transcript", ID_A, "--limit", limit];
        let mut input = json!({"action":"transcript","session_id":ID_A,"limit":limit.parse::<usize>().unwrap()});
        let offset_arg;
        if let Some(offset) = offset {
            offset_arg = offset.to_string();
            args.extend(["--offset", &offset_arg]);
            input["offset"] = json!(offset);
        }
        if all_records {
            args.push("--all-records");
            input["include_noise"] = json!(true);
        }
        let page = cli(&f, &args);
        assert_eq!(mcp(&f, input).await, page);
        assert_eq!(page["skipped_noise"], skipped);
        assert_eq!(page["next_offset"], json!(next));
        assert_eq!(page["has_more"], next.is_some());
        assert_eq!(
            page["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["index"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            indexes
        );
        for record in page["records"].as_array().unwrap() {
            let is_noise = matches!(record["index"].as_i64().unwrap(), 0 | 2 | 3 | 5);
            assert_eq!(
                record.get("noise").and_then(Value::as_bool),
                is_noise.then_some(true)
            );
        }
        if next.is_none() {
            assert_eq!(page["total"], 6);
        }
        if all_records {
            assert_eq!(page["records"][0]["count"], 2);
        }
    }

    let mut client = TestClient::from_router(due_recall::mcp::router(f.ctx()));
    client.initialize().await;
    let resource = client
        .read_resource(&format!("session://claude/{ID_A}/transcript"))
        .await;
    let page: Value = serde_json::from_str(resource.first_text().unwrap()).unwrap();
    assert_eq!(page, cli(&f, &["transcript", ID_A]));

    for command in ["search", "find"] {
        let result = mcp_tool(&f, command, json!({"query":"default"})).await;
        let index = result["hits"][0]["matches"][0]["index"].as_u64().unwrap();
        assert_eq!(index, 2);
        let page = cli(&f, &["transcript", ID_A, "--offset", &index.to_string()]);
        assert_eq!(
            page,
            mcp(
                &f,
                json!({"action":"transcript","session_id":ID_A,"offset":index})
            )
            .await
        );
        assert_eq!(page["records"][0]["index"], index);
        assert_eq!(page["records"][0]["noise"], true);
        assert_eq!(page["records"][0]["name"], "attachment:output_style");
        assert_eq!(page["records"][1]["index"], 4);
        assert_eq!(page["skipped_noise"], 2);
    }
}

#[cfg(feature = "mcp-stdio")]
#[tokio::test]
async fn compact_and_detailed_hits_and_match_offsets_agree_through_both_doors() {
    let f = Fixture::new();
    let text = "🐈 [café] déjà  vu. Retired retirement. café";
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", text),
            json!({"type":"pr-link","prUrl":"https://example.test/pull/1"}),
        ],
        10,
    );
    sessions::reindex(&f.ctx(), false).unwrap();
    let show = cli(&f, &["show", ID_A]);
    assert_eq!(
        mcp(&f, json!({"action":"show","session_id":ID_A})).await,
        show
    );
    for command in ["search", "find"] {
        for (query, mode, needles) in [
            ("cafe", None, vec!["café", "café"]),
            ("\"déjà vu\"", None, vec!["déjà  vu"]),
            (
                "text:retir* OR \"deja vu\"",
                Some("fts"),
                vec!["déjà  vu", "Retired", "retirement"],
            ),
            (
                r"\[café\]|retir\w+",
                Some("regex"),
                vec!["[café]", "Retired", "retirement"],
            ),
        ] {
            for detail in [false, true] {
                let mut args = vec![command, query];
                let mut input = json!({"query":query});
                if let Some(mode) = mode {
                    args.push(if mode == "fts" { "--fts" } else { "--regex" });
                    input[mode] = json!(true);
                }
                if detail {
                    args.push("--detail");
                    input["detail"] = json!(true);
                }
                let result = without_timing(cli(&f, &args));
                assert_eq!(without_timing(mcp_tool(&f, command, input).await), result);
                let hit = &result["hits"][0];
                for field in ["open_with", "pull_requests", "resource"] {
                    assert!(show.get(field).is_some());
                    assert_eq!(hit.get(field), detail.then(|| &show[field]));
                }
                let m = &hit["matches"][0];
                assert_eq!(m["excerpt"], text);
                let matched: Vec<_> = m["match_offsets"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| {
                        &text[r["start"].as_u64().unwrap() as usize
                            ..r["end"].as_u64().unwrap() as usize]
                    })
                    .collect();
                assert_eq!(matched, needles);
            }
        }
        let out = cli_output(&f, &[command, "cafe", "--output", "text"]);
        assert!(out.status.success());
        let plain = String::from_utf8(out.stdout).unwrap();
        assert!(plain.contains(text));
        assert!(!plain.contains('\x1b'));
    }
}

#[test]
fn empty_text_results_report_incomplete_coverage_and_hidden_counts() {
    let f = fixture();
    assert!(cli_output(&f, &["index"]).status.success());
    std::fs::rename(&f.paths.claude_archive, f.dir.path().join("unmounted")).unwrap();
    for command in ["search", "find"] {
        let output = cli_output(
            &f,
            &[
                command,
                "question",
                "--exclude-session",
                ID_B,
                "--output",
                "text",
            ],
        );
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.lines().any(|line| line == "Coverage: exhaustive=false. Hidden: active=0, automated=0, subagents=0, excluded=1, unavailable=1, unrecognized=0"), "{text}");
        assert!(!text.contains("  #"), "{text}");
    }
}
