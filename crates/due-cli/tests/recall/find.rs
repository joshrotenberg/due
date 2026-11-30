use std::process::Command;

use due_recall::sessions;
use serde_json::{Value, json};

use crate::common::*;

fn command(f: &Fixture, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_due"));
    command
        .args(args)
        .env_clear()
        .env("HOME", f.dir.path())
        .env("CLAUDE_CONFIG_DIR", f.dir.path().join(".claude"))
        .env("CODEX_HOME", f.dir.path().join(".codex"))
        .env("TROVADOR_HOME", f.dir.path().join("legacy"))
        .env("DUE_RECALL_HOME", &f.paths.home)
        .env("DUE_RECALL_CLAUDE_ARCHIVE", &f.paths.claude_archive)
        .env("DUE_RECALL_CODEX_ARCHIVE", &f.paths.codex_archive)
        .env("DUE_RECALL_CODEX_ARCHIVED", &f.paths.codex_archived)
        .env("DUE_RECALL_ACTIVE_WINDOW_S", "0");
    command
}

fn read(command: &mut Command) -> Value {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn at(second: usize, mut record: Value) -> Value {
    record["timestamp"] = json!(format!("2026-10-07T12:00:{second:02}.000Z"));
    record
}

fn claude_answer(id: &str, text: &str) -> Value {
    let mut record = claude_assistant(text);
    record["message"]["id"] = json!(id);
    record["message"]["stop_reason"] = json!("end_turn");
    record
}

fn claude_note(text: &str) -> Value {
    json!({"type": "system", "subtype": "away_summary", "content": text})
}

fn response(payload: Value) -> Value {
    json!({"type": "response_item", "payload": payload})
}

fn codex_reasoning(text: &str) -> Value {
    response(json!({"type": "reasoning", "summary": [{"text": text}]}))
}

fn codex_complete() -> Value {
    json!({"type": "event_msg", "payload": {"type": "task_complete"}})
}

fn claude_turns() -> Vec<Value> {
    vec![
        at(0, claude_note("beforeanyturn")),
        at(1, claude_user("/work", "locateneedle prompt")),
        at(
            2,
            json!({"type": "assistant", "message": {"role": "assistant",
            "id": "working", "stop_reason": "tool_use", "content": [
                {"type": "thinking", "thinking": "locateneedle reasoning"},
                {"type": "tool_use", "name": "Read", "input": {"path": "locateneedle call"}}
            ]}}),
        ),
        at(
            3,
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "content": "locateneedle output"}
            ]}}),
        ),
        at(5, claude_answer("a", "finished the first turn")),
        at(5, claude_note("locateneedle gap")),
        claude_note("clocklessrecord"),
        at(5, claude_user("/work", "second prompt")),
        at(7, claude_answer("b", "locateneedle answer")),
        at(8, claude_user("/work", "third prompt")),
        at(9, claude_answer("c", "third answer")),
    ]
}

fn codex_turns() -> Vec<Value> {
    let started = |second| at(second, codex_event("task_started", ""));
    let answer = |second, text| {
        at(
            second,
            response(
                json!({"type": "message", "role": "assistant", "phase": "final_answer",
                "content": [{"type": "output_text", "text": text}]}),
            ),
        )
    };
    vec![
        codex_meta("/work", json!("cli")),
        at(0, codex_reasoning("beforeanyturn")),
        started(1),
        at(2, codex_response("user", "locateneedle prompt")),
        at(3, codex_reasoning("locateneedle reasoning")),
        at(
            4,
            response(
                json!({"type": "function_call", "name": "read", "arguments": "locateneedle call"}),
            ),
        ),
        at(
            5,
            response(json!({"type": "function_call_output", "output": "locateneedle output"})),
        ),
        answer(8, "finished the first turn"),
        at(8, codex_complete()),
        at(8, codex_reasoning("locateneedle gap")),
        codex_reasoning("clocklessrecord"),
        started(8),
        at(10, codex_response("user", "second prompt")),
        answer(11, "locateneedle answer"),
        at(12, codex_complete()),
        started(13),
        at(14, codex_response("user", "third prompt")),
        answer(15, "third answer"),
        at(16, codex_complete()),
    ]
}

fn two_providers() -> Fixture {
    let f = Fixture::new();
    f.claude("-work", ID_A, &claude_turns(), 30);
    f.codex(ID_B, &codex_turns(), 30);
    sessions::reindex(&f.ctx(), false).unwrap();
    f
}

#[test]
fn find_places_both_providers_matches_in_the_same_turns_as_last() {
    let f = two_providers();
    let opts = ["locateneedle", "--per-session", "6"];
    let mut found = read(command(&f, &["recall", "find"]).args(opts));
    assert_eq!(found["returned"], 2);
    for hit in found["hits"].as_array().unwrap() {
        let id = hit["session_id"].as_str().unwrap();
        assert_eq!(hit["turns_total"], 3);
        assert_eq!(hit["match_count"], 6);
        let matches = hit["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 6);
        for (word, kind, turn) in [
            ("prompt", "user", 1),
            ("call", "tool_call", 1),
            ("output", "tool_result", 1),
            ("reasoning", "reasoning", 1),
            ("gap", if id == ID_A { "system" } else { "reasoning" }, 1),
            ("answer", "assistant", 2),
        ] {
            let matched = matches
                .iter()
                .find(|m| m["excerpt"].as_str().unwrap().contains(word))
                .unwrap();
            assert_eq!(matched["type"], kind, "{matched}");
            assert_eq!(matched["turn"], turn, "{matched}");
            assert!(matched.get("reason").is_none(), "{matched}");
            let index = matched["index"].to_string();
            let page = read(&mut command(
                &f,
                &[
                    "recall",
                    "transcript",
                    id,
                    "--offset",
                    &index,
                    "--limit",
                    "1",
                ],
            ));
            assert_eq!(page["records"][0]["index"], matched["index"]);
            assert!(page["records"][0]["text"].as_str().unwrap().contains(word));
            if matches!(word, "prompt" | "answer") {
                let turn = matched["turn"].to_string();
                let last = read(&mut command(
                    &f,
                    &["session", "last", "--turn", &turn, id, "--output", "json"],
                ));
                assert_eq!(last["turns_total"], hit["turns_total"]);
                assert_eq!(last["turns"].as_array().unwrap().len(), 1);
                assert_eq!(last["turns"][0]["n"], matched["turn"]);
                assert_eq!(last["turns"][0][word], format!("locateneedle {word}"));
            }
        }
        let range = read(&mut command(
            &f,
            &[
                "session", "last", "-n", "2", "--turn", "2", id, "--output", "json",
            ],
        ));
        assert_eq!(range["turns"][0]["n"], 1);
        assert_eq!(range["turns"][1]["n"], 2);
    }

    let mut search = read(command(&f, &["recall", "search"]).args(opts));
    for hit in found["hits"].as_array_mut().unwrap() {
        hit.as_object_mut().unwrap().remove("turns_total");
        for matched in hit["matches"].as_array_mut().unwrap() {
            matched.as_object_mut().unwrap().remove("turn");
        }
    }
    for result in [&mut search, &mut found] {
        result["coverage"]["refresh"]
            .as_object_mut()
            .unwrap()
            .remove("ms");
    }
    assert_eq!(search, found);
}

fn assert_unplaced(hit: &Value, reason: &str, total: Value) {
    assert_eq!(hit["turns_total"], total, "{hit}");
    let matches = hit["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "{hit}");
    assert!(matches[0].get("turn").is_none(), "{hit}");
    assert_eq!(matches[0]["reason"], reason, "{hit}");
}

#[test]
fn find_keeps_matches_before_the_first_turn_or_in_a_session_with_no_turns() {
    let f = two_providers();
    f.claude("-work", ID_C, &[at(0, claude_note("neverturned"))], 20);
    f.codex(
        ID_D,
        &[
            codex_meta("/work", json!("cli")),
            at(0, codex_reasoning("neverturned")),
        ],
        20,
    );
    for (query, reason, total) in [
        ("beforeanyturn", "before_first_turn", json!(3)),
        ("neverturned", "no_turns", json!(0)),
    ] {
        let result = read(&mut command(&f, &["recall", "find", query]));
        assert_eq!(result["returned"], 2, "{result}");
        for hit in result["hits"].as_array().unwrap() {
            assert_unplaced(hit, reason, total.clone());
        }
    }
}

#[test]
fn find_keeps_matches_in_compressed_rollouts() {
    let f = Fixture::new();
    f.codex_zstd(ID_B, &codex_turns(), 20, true);
    let result = read(&mut command(
        &f,
        &[
            "recall",
            "find",
            "locateneedle prompt",
            "--archived",
            "true",
        ],
    ));
    assert_eq!(result["returned"], 1, "{result}");
    assert_unplaced(&result["hits"][0], "compressed_file", Value::Null);
}

#[cfg(unix)]
#[test]
fn find_and_search_drop_files_the_scan_could_not_see() {
    use crate::common::readonly_fixture::ReadOnly;
    use std::fs;

    let f = Fixture::new();
    let deleted = f.claude("-work", ID_A, &claude_turns(), 20);
    let hidden = f.codex(ID_B, &codex_turns(), 20);
    sessions::reindex(&f.ctx(), false).unwrap();
    let _readonly = ReadOnly::new(&f.paths.home);
    fs::remove_file(deleted).unwrap();
    let root = hidden.parent().unwrap();
    let original = fs::metadata(root).unwrap().permissions();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(root, fs::Permissions::from_mode(0o000)).unwrap();
    let results = ["find", "search"]
        .map(|command_name| command(&f, &["recall", command_name, "locateneedle prompt"]).output());
    fs::set_permissions(root, original).unwrap();

    for result in results {
        let output = result.unwrap();
        assert!(output.status.success(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["returned"], 0, "{value}");
        assert_eq!(value["hidden"]["unavailable"], 2, "{value}");
        assert_eq!(value["hits"], json!([]), "{value}");
    }
}

#[cfg(unix)]
#[test]
fn find_places_indexed_prefixes_after_append_and_rejects_rewrites_that_grow() {
    use crate::common::readonly_fixture::ReadOnly;
    use std::fs::{self, OpenOptions};
    use std::io::Write;

    for append in [true, false] {
        let f = Fixture::new();
        let claude = f.claude("-work", ID_A, &claude_turns(), 20);
        let codex = f.codex(ID_B, &codex_turns(), 20);
        sessions::reindex(&f.ctx(), false).unwrap();
        let _readonly = ReadOnly::new(&f.paths.home);
        for (path, suffix) in [
            (claude, claude_user("/work", "a later turn")),
            (codex, codex_event("task_started", "")),
        ] {
            if append {
                let mut tail = OpenOptions::new().append(true).open(path).unwrap();
                writeln!(tail, "{suffix}").unwrap();
            } else {
                let old_size = fs::metadata(&path).unwrap().len() as usize;
                fs::write(path, " ".repeat(old_size + 1)).unwrap();
            }
        }
        let result = read(&mut command(
            &f,
            &["recall", "find", "locateneedle prompt", "--include-active"],
        ));
        assert_eq!(result["returned"], 2, "{result}");
        for hit in result["hits"].as_array().unwrap() {
            if append {
                assert_eq!(hit["turns_total"], 3, "{hit}");
                assert_eq!(hit["matches"][0]["turn"], 1, "{hit}");
            } else {
                assert_unplaced(hit, "changed_file", Value::Null);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn find_reports_a_hash_read_error_as_unreadable_file() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let path = f.claude("-work", ID_A, &claude_turns(), 20);
    sessions::reindex(&f.ctx(), false).unwrap();
    let mode = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let output = command(&f, &["recall", "find", "locateneedle prompt"]).output();
    fs::set_permissions(path, mode).unwrap();
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["returned"], 1, "{result}");
    assert_unplaced(&result["hits"][0], "unreadable_file", Value::Null);
}

#[test]
fn find_detects_a_rewritten_match_with_the_same_file_size_and_mtime() {
    use std::fs;

    let f = Fixture::new();
    let mut claude = claude_turns();
    let mut codex = codex_turns();
    let padding = "x".repeat(4096);
    let claude_pad = json!({"type": "system", "content": padding});
    let codex_pad = codex_event("token_count", &padding);
    for (records, padding) in [(&mut claude, claude_pad), (&mut codex, codex_pad)] {
        records.insert(1, padding.clone());
        records.push(padding);
    }
    let paths = [
        f.claude("-work", ID_A, &claude, 20),
        f.codex(ID_B, &codex, 20),
    ];
    sessions::reindex(&f.ctx(), false).unwrap();
    for path in paths {
        let original = fs::read_to_string(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let changed = original.replace("locateneedle prompt", "rewriteneedl prompt");
        assert_eq!(changed.len(), original.len());
        fs::write(&path, changed).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }
    let result = read(&mut command(&f, &["recall", "find", "locateneedle prompt"]));
    assert_eq!(result["returned"], 2, "{result}");
    for hit in result["hits"].as_array().unwrap() {
        assert_unplaced(hit, "changed_file", Value::Null);
    }
}

#[test]
fn find_defaults_to_five_sessions_and_three_matches_with_search_filters() {
    let f = Fixture::new();
    for n in 0..6 {
        f.claude("-work", &format!("session-{n}"), &claude_turns(), n + 20);
    }
    let result = read(&mut command(
        &f,
        &[
            "recall",
            "find",
            "locate.*needle",
            "--regex",
            "--provider",
            "claude",
            "--project",
            "/work",
            "--recent",
        ],
    ));
    assert_eq!(result["mode"], "regex");
    assert_eq!(result["returned"], 5);
    assert_eq!(result["next_offset"], 5);
    for hit in result["hits"].as_array().unwrap() {
        assert_eq!(hit["matches"].as_array().unwrap().len(), 3);
    }

    let mut capped = command(&f, &["recall", "find", "locateneedle", "--limit", "6"]);
    capped
        .env("DUE_RECALL_RESPONSE_MAX_CHARS", "1")
        .env("DUE_RECALL_PER_SESSION_MAX", "2");
    let result = read(&mut capped);
    assert_eq!(result["returned"], 1);
    assert_eq!(result["next_offset"], 1);
    assert_eq!(result["hits"][0]["matches"].as_array().unwrap().len(), 2);
    let truncated = result["truncated_by"].as_str().unwrap();
    assert!(truncated.contains("DUE_RECALL_RESPONSE_MAX_CHARS"));
    assert!(truncated.contains("DUE_RECALL_PER_SESSION_MAX"));
}

#[test]
fn missing_and_backwards_start_times_use_file_order_for_both_providers() {
    for stamp in [None, Some("2026-10-07T11:59:59.000Z")] {
        let f = Fixture::new();
        let mut claude = claude_turns();
        let claude_start = claude
            .iter_mut()
            .find(|r| r["message"]["content"] == "second prompt")
            .unwrap();
        let mut codex = codex_turns();
        let codex_start = codex
            .iter_mut()
            .filter(|r| r["payload"]["type"] == "task_started")
            .nth(1)
            .unwrap();
        for start in [claude_start, codex_start] {
            if let Some(stamp) = stamp {
                start["timestamp"] = json!(stamp);
            } else {
                start.as_object_mut().unwrap().remove("timestamp");
            }
        }
        if stamp.is_none() {
            let first_reply = claude
                .iter_mut()
                .find(|r| r["message"]["id"] == "b")
                .unwrap();
            first_reply.as_object_mut().unwrap().remove("timestamp");
        }
        f.claude("-work", ID_A, &claude, 20);
        f.codex(ID_B, &codex, 20);
        for id in [ID_A, ID_B] {
            let last = read(&mut command(
                &f,
                &["session", "last", "--turn", "2", id, "--output", "json"],
            ));
            assert_eq!(last["turns"][0]["started_at"].as_str(), stamp);
        }
        for (query, turn) in [
            ("locateneedle gap", 1),
            ("clocklessrecord", 1),
            ("second prompt", 2),
            ("locateneedle answer", 2),
        ] {
            let result = read(&mut command(&f, &["recall", "find", query]));
            assert_eq!(result["returned"], 2, "{result}");
            for hit in result["hits"].as_array().unwrap() {
                assert_eq!(hit["turns_total"], 3, "{hit}");
                assert_eq!(hit["matches"][0]["turn"], turn, "{hit}");
            }
        }
    }
}

#[test]
fn an_answer_at_the_next_turns_millisecond_stays_with_its_own_turn() {
    let f = two_providers();
    let result = read(&mut command(
        &f,
        &["recall", "find", "finished the first turn"],
    ));
    assert_eq!(result["returned"], 2, "{result}");
    for hit in result["hits"].as_array().unwrap() {
        assert_eq!(hit["matches"][0]["turn"], 1, "{hit}");
    }
}

#[test]
fn earlier_claude_prompts_can_precede_the_start_line_of_the_next_turn() {
    let f = Fixture::new();
    f.claude(
        "-work",
        ID_A,
        &[
            at(0, claude_user("/work", "first ordinary prompt")),
            at(1, claude_answer("a", "first answer")),
            at(2, claude_user("/work", "retainedneedle")),
            at(
                3,
                claude_user("/work", "<command-name>/status</command-name>"),
            ),
            at(
                4,
                claude_user(
                    "/work",
                    "<local-command-stdout>commandneedle</local-command-stdout>",
                ),
            ),
            at(5, claude_answer("b", "another answer")),
            at(6, claude_user("/work", "droppedneedle")),
            at(7, claude_user("/work", "chosenneedle")),
            at(8, claude_answer("c", "final answer")),
        ],
        20,
    );
    for (query, turn, prompt) in [
        ("retainedneedle", 1, "first ordinary prompt"),
        ("commandneedle", 2, "retainedneedle"),
        ("droppedneedle", 2, "retainedneedle"),
        ("chosenneedle", 3, "chosenneedle"),
    ] {
        let result = read(&mut command(&f, &["recall", "find", query]));
        let matched = &result["hits"][0]["matches"][0];
        assert_eq!(matched["turn"], turn, "{query}: {result}");
        let number = turn.to_string();
        let last = read(&mut command(
            &f,
            &[
                "session", "last", "--turn", &number, ID_A, "--output", "json",
            ],
        ));
        assert_eq!(last["turns"][0]["prompt"], prompt);
        if turn == 2 {
            assert_eq!(last["turns"][0]["started_at"], "2026-10-07T12:00:04.000Z");
        }
    }
}

#[test]
fn placement_budget_keeps_search_hits_and_reports_it_ran_out() {
    let f = two_providers();
    let result = read(
        command(&f, &["recall", "find", "locateneedle prompt"])
            .env("DUE_RECALL_FIND_BUDGET_MS", "0"),
    );
    assert_eq!(result["returned"], 2, "{result}");
    assert!(
        result["note"]
            .as_str()
            .unwrap()
            .contains("DUE_RECALL_FIND_BUDGET_MS")
    );
    for hit in result["hits"].as_array().unwrap() {
        assert_unplaced(hit, "budget", Value::Null);
    }
}
