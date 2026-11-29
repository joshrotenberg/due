//! Regression coverage for issue #15: default subagent exclusions cannot prove absence.

use crate::common::*;
use due_recall::index::SearchOpts;
use due_recall::sessions;
use serde_json::{Value, json};

fn fixture() -> Fixture {
    let f = Fixture::new();
    let mut meta = codex_meta(
        "/w",
        json!({"subagent": {"thread_spawn": {"agent_nickname": "Darwin"}}}),
    );
    meta["payload"]["parent_thread_id"] = json!(ID_B);
    f.codex(ID_A, &[meta, codex_agent_item("quokkafailure")], 3_600);
    f
}

fn assert_hidden_match(r: &Value) {
    assert_eq!(r["sessions_matched"], 0);
    assert_eq!(r["returned"], 0);
    assert_eq!(r["exhaustive"], true);
    assert_eq!(r["absence_is_proof"], false);
    assert_eq!(
        r["hidden"],
        json!({"active": 0, "automated": 0, "subagents": 1, "excluded": 0, "unavailable": 0})
    );
    assert!(r["note"].as_str().unwrap().contains("include_subagents"));
}

#[test]
fn a_match_only_in_a_subagent_does_not_prove_absence_for_terms_fts_or_regex() {
    let f = fixture();
    for (fts, regex) in [(false, false), (true, false), (false, true)] {
        let opts = SearchOpts {
            query: "quokkafailure".into(),
            fts,
            regex,
            ..Default::default()
        };
        let r = sessions::search(&f.ctx(), &opts).unwrap();
        assert_hidden_match(&serde_json::to_value(r).unwrap());
        let included = sessions::search(
            &f.ctx(),
            &SearchOpts {
                include_subagents: Some(true),
                ..opts
            },
        )
        .unwrap();
        assert_eq!(included.sessions_matched, 1);
        assert_eq!(included.hits[0].row.session_id, ID_A);
        assert_eq!(
            serde_json::to_value(&included).unwrap()["hidden"]["subagents"],
            0
        );
        assert_eq!(included.absence_is_proof, None);
        assert!(included.note.is_none());
    }
}
