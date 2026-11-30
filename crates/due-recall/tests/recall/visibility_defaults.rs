//! Configured defaults for the three groups search and list hide (`TROVADOR_INCLUDE_*`),
//! and explicit choices on each call overriding them in both directions.
//!
//! Before, `include_active`, `include_automated` and `include_subagents` were plain
//! booleans: a default could not be changed, and a caller could not ask to hide a group,
//! since `false` and "not given" were the same value.

use crate::common::*;
use due_recall::Limits;
use due_recall::index::SearchOpts;
use due_recall::sessions::{self, Ctx, ListOpts};
#[cfg(feature = "mcp")]
use serde_json::Value;
use serde_json::json;
#[cfg(feature = "mcp")]
use tower_mcp::TestClient;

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

fn ctx(f: &Fixture, all: bool) -> Ctx {
    f.ctx_with(Limits {
        active_window_s: 600,
        include_active: all,
        include_automated: all,
        include_subagents: all,
        ..limits()
    })
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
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

fn listed(ctx: &Ctx, opts: ListOpts) -> Vec<String> {
    let r = sessions::list(ctx, &opts).unwrap();
    sorted(r.sessions.into_iter().map(|s| s.session_id).collect())
}

fn ids(v: &[&str]) -> Vec<String> {
    sorted(v.iter().map(|s| s.to_string()).collect())
}

#[test]
fn search_hides_each_group_by_default_and_a_true_call_brings_it_back() {
    let f = fixture();
    let c = ctx(&f, false);
    assert_eq!(searched(&c, SearchOpts::default()), ids(&[ID_A]));
    for (opts, extra) in [
        (
            SearchOpts {
                include_active: Some(true),
                ..Default::default()
            },
            ID_D,
        ),
        (
            SearchOpts {
                include_automated: Some(true),
                ..Default::default()
            },
            ID_B,
        ),
        (
            SearchOpts {
                include_subagents: Some(true),
                ..Default::default()
            },
            ID_C,
        ),
    ] {
        assert_eq!(searched(&c, opts), ids(&[ID_A, extra]));
    }
}

#[test]
fn configured_defaults_include_each_group_and_a_false_call_hides_it() {
    let f = fixture();
    let c = ctx(&f, true);
    assert_eq!(
        searched(&c, SearchOpts::default()),
        ids(&[ID_A, ID_B, ID_C, ID_D])
    );
    for (opts, gone) in [
        (
            SearchOpts {
                include_active: Some(false),
                ..Default::default()
            },
            ID_D,
        ),
        (
            SearchOpts {
                include_automated: Some(false),
                ..Default::default()
            },
            ID_B,
        ),
        (
            SearchOpts {
                include_subagents: Some(false),
                ..Default::default()
            },
            ID_C,
        ),
    ] {
        let mut want = ids(&[ID_A, ID_B, ID_C, ID_D]);
        want.retain(|id| id != gone);
        assert_eq!(searched(&c, opts), want, "{gone} should be hidden");
    }
}

#[test]
fn a_hidden_count_and_note_follow_the_configured_default() {
    let f = fixture();
    let r = sessions::search(
        &ctx(&f, true),
        &SearchOpts {
            query: NEEDLE.into(),
            include_subagents: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        (r.hidden.active, r.hidden.automated, r.hidden.subagents),
        (0, 0, 1)
    );
    assert!(r.note.unwrap().contains("include_subagents"));
}

#[test]
fn list_follows_the_configured_defaults_and_explicit_choices() {
    let f = fixture();
    // list never hides active sessions.
    assert_eq!(
        listed(&ctx(&f, false), ListOpts::default()),
        ids(&[ID_A, ID_D])
    );
    assert_eq!(
        listed(&ctx(&f, true), ListOpts::default()),
        ids(&[ID_A, ID_B, ID_C, ID_D])
    );
    assert_eq!(
        listed(
            &ctx(&f, true),
            ListOpts {
                include_subagents: Some(false),
                include_automated: Some(false),
                ..Default::default()
            }
        ),
        ids(&[ID_A, ID_D])
    );
    assert_eq!(
        listed(
            &ctx(&f, false),
            ListOpts {
                include_subagents: Some(true),
                ..Default::default()
            }
        ),
        ids(&[ID_A, ID_C, ID_D])
    );
}

#[cfg(feature = "mcp")]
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

#[cfg(feature = "mcp")]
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

#[cfg(feature = "mcp")]
#[tokio::test]
async fn the_mcp_tools_use_the_configured_default_unless_a_call_says_otherwise() {
    let f = fixture();
    let mut client = TestClient::from_router(due_recall::mcp::router(ctx(&f, true)));
    client.initialize().await;
    let all = client
        .call_tool_json("search", json!({"query": NEEDLE}))
        .await;
    assert_eq!(hit_ids(&all), ids(&[ID_A, ID_B, ID_C, ID_D]));
    let fewer = client
        .call_tool_json(
            "search",
            json!({"query": NEEDLE, "include_subagents": false, "include_active": false}),
        )
        .await;
    assert_eq!(hit_ids(&fewer), ids(&[ID_A, ID_B]));
    let list = client
        .call_tool_json(
            "sessions",
            json!({"action": "list", "include_automated": false}),
        )
        .await;
    assert_eq!(session_ids(&list), ids(&[ID_A, ID_C, ID_D]));
}
