//! `TROVADOR_INDEX_REDACT`: secrets redacted before they are written to the index, not only
//! on output. Off by default, where the index keeps them so a search for a token still
//! finds its session.

use crate::common::*;
use due_recall::index::{Index, SearchOpts};
use due_recall::sessions;
use due_recall::transcript::RecordKind;
use due_recall::{Ctx, Limits};

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", &format!("deploy with {KEY} on zqredactneedle")),
            serde_json::json!({"type": "custom-title", "customTitle": format!("key {KEY}")}),
            claude_assistant("deploying"),
        ],
        100,
    );
    f
}

fn ctx(f: &Fixture, index_redact: bool, redact: bool) -> Ctx {
    f.ctx_with(Limits {
        index_redact,
        redact,
        ..limits()
    })
}

fn search(ctx: &Ctx, query: &str) -> sessions::SearchResult {
    sessions::search(
        ctx,
        &SearchOpts {
            query: query.into(),
            ..Default::default()
        },
    )
    .unwrap()
}

/// Every byte trovador keeps: the index and its WAL and shared-memory files.
fn home_holds(f: &Fixture, needle: &str) -> bool {
    std::fs::read_dir(&f.paths.home)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .any(|e| {
            let bytes = std::fs::read(e.path()).unwrap();
            bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
        })
}

#[test]
fn by_default_the_index_keeps_secrets_so_a_search_for_one_finds_its_session() {
    let f = fixture();
    let c = ctx(&f, false, true);
    let r = search(&c, KEY);
    assert_eq!(r.sessions_matched, 1);
    let excerpt = &r.hits[0].matches[0].excerpt;
    assert!(excerpt.contains("[redacted:anthropic]"), "{excerpt}");
    assert!(home_holds(&f, KEY), "the default index holds the key");
}

#[test]
fn with_index_redaction_no_byte_of_the_index_holds_the_secret() {
    let f = fixture();
    let c = ctx(&f, true, true);
    assert_eq!(search(&c, "zqredactneedle").sessions_matched, 1);
    // Record text, the first prompt in the stored metadata, and the custom title.
    assert!(!home_holds(&f, KEY));
    assert!(!home_holds(&f, "abcdefghijklmnopqrstuvwxyz0123456789"));
    let idx = Index::open(&c.paths, &c.limits).unwrap();
    let rows = idx
        .session_records(due_recall::Provider::Claude, ID_A)
        .unwrap();
    assert_eq!(
        rows[0].2,
        "deploy with [redacted:anthropic] on zqredactneedle"
    );
}

#[test]
fn with_index_redaction_a_search_for_the_secret_finds_nothing() {
    let f = fixture();
    let c = ctx(&f, true, true);
    let r = search(&c, KEY);
    assert_eq!(r.sessions_matched, 0);
}

#[test]
fn a_redacted_match_still_points_at_its_transcript_record() {
    let f = fixture();
    let c = ctx(&f, true, true);
    let r = search(&c, "zqredactneedle");
    let at = r.hits[0].matches[0].index;
    let page = sessions::transcript(&c, ID_A, None, at, Some(1))
        .unwrap()
        .page;
    assert_eq!(page.records[0].kind, RecordKind::User);
    assert!(
        page.records[0]
            .text
            .as_deref()
            .unwrap()
            .contains("zqredactneedle")
    );
}

#[test]
fn without_output_redaction_the_index_still_cannot_return_the_secret_but_a_transcript_can() {
    // --no-redact turns off output redaction only. What the index never stored, an excerpt
    // cannot show; transcripts read the provider's file and still can.
    let f = fixture();
    let c = ctx(&f, true, false);
    let r = search(&c, "zqredactneedle");
    let excerpt = &r.hits[0].matches[0].excerpt;
    assert!(excerpt.contains("[redacted:anthropic]"), "{excerpt}");
    assert!(!excerpt.contains(KEY));
    let page = sessions::transcript(&c, ID_A, None, 0, None).unwrap().page;
    assert!(
        page.records
            .iter()
            .any(|r| r.text.as_deref().is_some_and(|t| t.contains(KEY)))
    );
}

#[test]
fn turning_index_redaction_on_replaces_an_index_that_held_secrets() {
    let f = fixture();
    assert_eq!(search(&ctx(&f, false, true), KEY).sessions_matched, 1);
    assert!(home_holds(&f, KEY));
    let on = ctx(&f, true, true);
    let r = search(&on, "zqredactneedle");
    assert_eq!(r.coverage.refresh.reindexed, 1, "a fresh index file");
    assert!(!home_holds(&f, KEY), "no page of the old file survives");
}

#[test]
fn appended_records_are_redacted_too() {
    use std::io::Write;
    let f = fixture();
    let c = ctx(&f, true, true);
    assert_eq!(search(&c, "zqredactneedle").sessions_matched, 1);
    let path = f
        .paths
        .claude_archive
        .join("-w")
        .join(format!("{ID_A}.jsonl"));
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    let later = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghij";
    writeln!(
        file,
        "{}",
        claude_user("/w", &format!("also {later} zqappendneedle"))
    )
    .unwrap();
    drop(file);
    let r = search(&c, "zqappendneedle");
    assert_eq!(r.coverage.refresh.appended, 1);
    assert!(!home_holds(&f, later));
}

const TOOL_SECRET: &str = "sensitivefixturevalue";
const TOOL_PUBLIC: &str = "ordinaryfixturevalue";

fn tool_fixture(f: &Fixture) -> std::path::PathBuf {
    use serde_json::json;
    // The closing brace falls outside the index cap. Each content block in the
    // result is rendered separately even though the joined result is plain text.
    let payload = json!({"note": TOOL_PUBLIC, "tokens": [TOOL_SECRET], "z": "x".repeat(5000)});
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", "run the tool"),
            json!({"type": "progress"}),
            json!({"type": "progress"}),
            claude_tool_use("example", payload.clone()),
            json!({"type": "user", "message": {"role": "user", "content": [{
                "type": "tool_result", "content": [
                    {"text": "response follows"}, {"text": payload.to_string()}
                ]
            }]}}),
            claude_assistant("finished"),
        ],
        100,
    )
}

#[test]
fn search_and_find_use_the_transcript_key_rules_at_the_same_record_indexes() {
    let f = Fixture::new();
    tool_fixture(&f);
    let opts = SearchOpts {
        query: TOOL_PUBLIC.into(),
        ..Default::default()
    };
    for index_redact in [false, true] {
        let c = ctx(&f, index_redact, true);
        let page = sessions::transcript(&c, ID_A, None, 0, None).unwrap().page;
        assert_eq!(page.records[2].kind, RecordKind::ToolCall);
        assert_eq!(page.records[3].kind, RecordKind::ToolResult);
        assert_eq!(page.records[4].text.as_deref(), Some("finished"));

        let searched = sessions::search(&c, &opts).unwrap();
        let found = sessions::find(&c, &opts).unwrap();
        let matches = &searched.hits[0].matches;
        let placed = &found.hits[0].matches;
        assert_eq!(matches.len(), 2);
        assert_eq!(placed.len(), 2);
        let mut indexes = Vec::new();
        for (hit, located) in matches.iter().zip(placed) {
            assert!(
                &hit.excerpt[hit.match_offsets[0].clone()] == TOOL_PUBLIC,
                "{}",
                hit.excerpt
            );
            assert!(
                hit.excerpt.contains("[redacted:assignment]"),
                "{}",
                hit.excerpt
            );
            assert!(!hit.excerpt.contains(TOOL_SECRET));
            assert_eq!(located.record.excerpt, hit.excerpt);
            assert_eq!(located.record.index, hit.index);
            assert_eq!(located.turn, Some(1));
            indexes.push(hit.index);
        }
        indexes.sort();
        assert_eq!(indexes, [2, 3]);

        let raw = search(&ctx(&f, index_redact, false), TOOL_PUBLIC);
        for hit in &raw.hits[0].matches {
            assert_eq!(hit.excerpt.contains(TOOL_SECRET), !index_redact);
        }
        assert_eq!(home_holds(&f, TOOL_SECRET), !index_redact);
        let secret_hits = search(&c, TOOL_SECRET);
        if index_redact {
            assert!(secret_hits.hits.is_empty());
        } else {
            assert_eq!(secret_hits.hits[0].match_count, 2);
            assert!(
                secret_hits.hits[0]
                    .matches
                    .iter()
                    .all(|m| !m.excerpt.contains(TOOL_SECRET))
            );
        }
    }
}

#[test]
fn search_and_find_return_indexed_tool_excerpts_when_the_source_text_is_gone() {
    let f = Fixture::new();
    let path = tool_fixture(&f);
    let c = f.ctx();
    search(&c, TOOL_PUBLIC);
    // Replace the source bytes but preserve the metadata used by refresh. The
    // indexed session remains visible, and find can detect the stale prefix.
    let meta = std::fs::metadata(&path).unwrap();
    let replacement = std::fs::File::create(path).unwrap();
    replacement.set_len(meta.len()).unwrap();
    replacement.set_modified(meta.modified().unwrap()).unwrap();
    drop(replacement);

    let opts = SearchOpts {
        query: TOOL_PUBLIC.into(),
        regex: true,
        ..Default::default()
    };
    let searched = sessions::search(&c, &opts).unwrap();
    let found = sessions::find(&c, &opts).unwrap();
    let matches = &searched.hits[0].matches;
    assert_eq!(matches.len(), 2);
    assert_eq!(found.hits[0].matches.len(), 2);
    for (m, unplaced) in matches.iter().zip(&found.hits[0].matches) {
        assert!(m.excerpt.contains("[redacted:assignment]"), "{}", m.excerpt);
        assert!(!m.excerpt.contains(TOOL_SECRET));
        assert_eq!(unplaced.record.excerpt, m.excerpt);
        assert_eq!(unplaced.reason, Some(sessions::UnplacedReason::ChangedFile));
    }
}

#[test]
fn the_schema_version_bump_reindexes_unchanged_sessions() {
    let f = Fixture::new();
    tool_fixture(&f);
    let c = f.ctx();
    search(&c, TOOL_PUBLIC);
    let db = rusqlite::Connection::open(due_recall::index::db_path(&c.paths)).unwrap();
    db.execute("UPDATE meta SET value = 5 WHERE key = 'schema'", [])
        .unwrap();
    drop(db);
    let result = search(&c, TOOL_PUBLIC);
    assert_eq!(result.coverage.refresh.reindexed, 1);
    assert_eq!(result.hits[0].matches.len(), 2);
    assert!(
        result.hits[0]
            .matches
            .iter()
            .all(|m| m.excerpt.contains("[redacted:assignment]"))
    );
}

#[test]
fn structured_attachments_and_unrecognized_records_are_redacted_across_reads() {
    use serde_json::json;

    let f = Fixture::new();
    let payload = json!({"note": TOOL_PUBLIC, "tokens": [{"id": TOOL_SECRET}]});
    f.claude("-w", ID_A, &[
        claude_user("/w", "show structured records"),
        json!({"type": "attachment", "attachment": {"type": "structured_output", "data": payload}}),
        json!({"type": "future_record", "payload": payload.to_string(), "bytes": "opaque_fixture"}),
    ], 100);

    let opts = SearchOpts {
        query: TOOL_PUBLIC.into(),
        ..Default::default()
    };
    for index_redact in [false, true] {
        let c = ctx(&f, index_redact, true);
        let page = sessions::transcript(&c, ID_A, None, 0, None).unwrap().page;
        let searched = sessions::search(&c, &opts).unwrap();
        let found = sessions::find(&c, &opts).unwrap();
        let matches = &searched.hits[0].matches;
        assert_eq!(matches.len(), 2);
        assert_eq!(found.hits[0].matches.len(), 2);
        for (i, kind) in [(1, RecordKind::Attachment), (2, RecordKind::Unrecognized)] {
            let record = &page.records[i];
            assert_eq!(record.kind, kind);
            let hit = matches.iter().find(|m| m.index == i).unwrap();
            let located = found.hits[0]
                .matches
                .iter()
                .find(|m| m.record.index == i)
                .unwrap();
            assert_eq!(located.turn, Some(1));
            for text in [
                record.text.as_deref().unwrap(),
                &hit.excerpt,
                &located.record.excerpt,
            ] {
                assert!(text.contains("[redacted:assignment]"), "{text}");
                assert!(text.contains(TOOL_PUBLIC), "{text}");
                assert!(!text.contains(TOOL_SECRET), "{text}");
                assert!(!text.contains("opaque_fixture"), "{text}");
            }
        }
        assert_eq!(
            search(&c, TOOL_SECRET).sessions_matched,
            usize::from(!index_redact)
        );
        let raw = sessions::transcript(&ctx(&f, index_redact, false), ID_A, None, 0, None)
            .unwrap()
            .page;
        for record in &raw.records[1..=2] {
            assert!(record.text.as_ref().unwrap().contains(TOOL_SECRET));
        }
        assert_eq!(home_holds(&f, TOOL_SECRET), !index_redact);
    }
}

#[test]
fn unchanged_projections_store_null_redacted_text() {
    use serde_json::json;
    let f = Fixture::new();
    f.claude("-w", ID_A, &[
        claude_user("/w", TOOL_PUBLIC),
        claude_tool_use("example", json!({"note": TOOL_PUBLIC})),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "content": "{\"inner\":\"ordinaryfixturevalue\"}"}
        ]}}),
        json!({"type": "attachment", "attachment": {"type": "structured_output", "data": {"note": TOOL_PUBLIC}}}),
        json!({"type": "future_record", "note": TOOL_PUBLIC}),
    ], 100);
    search(&f.ctx(), TOOL_PUBLIC);
    let db = rusqlite::Connection::open(due_recall::index::db_path(&f.paths)).unwrap();
    let counts: (i64, i64) = db
        .query_row(
            "SELECT count(*), count(redacted_text) FROM records",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (5, 0));
}
