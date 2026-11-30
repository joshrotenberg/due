use due_recall::{
    Limits,
    archive::find_session,
    transcript::{Projection, RecordKind},
};
use serde_json::{Value, json};

use crate::common::*;

#[test]
fn structured_tool_redaction_preserves_record_structure() {
    let f = Fixture::new();
    let secret = json!({"tokens": ["synthetic-value"]});
    let encoded = secret.to_string();
    let blocks = json!([{"text": ""}, {"text": encoded}, {"text": ""}]);
    let claude_result = |content| {
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "content": content}
        ]}})
    };
    f.claude(
        "-w",
        ID_A,
        &[
            claude_user("/w", "before tools"),
            claude_tool_use("example", secret.clone()),
            claude_result(json!(encoded)),
            claude_result(blocks.clone()),
            claude_result(json!([{"text": ""}, {"text": ""}])),
            claude_assistant("after tools"),
        ],
        100,
    );

    let response = |payload| json!({"type": "response_item", "payload": payload});
    f.codex(
        ID_B,
        &[
            codex_meta("/w", json!("cli")),
            response(json!({"type": "function_call", "arguments": encoded})),
            response(json!({"type": "function_call_output", "output": secret})),
            response(json!({"type": "custom_tool_call", "input": encoded})),
            response(json!({"type": "custom_tool_call_output", "output": encoded})),
            response(json!({"type": "function_call_output"})),
            response(json!({"type": "function_call_output", "output": [secret]})),
            codex_response("assistant", "after tools"),
        ],
        100,
    );
    f.codex(
        ID_C,
        &[
            codex_meta("/w", json!("cli")),
            codex_item(json!({"type": "DynamicToolCall", "tool": "empty",
                "content_items": [{"text": ""}, {"text": ""}]})),
            codex_item(json!({"type": "DynamicToolCall", "tool": "blocks",
                "arguments": secret, "content_items": blocks})),
            codex_item(json!({"type": "CommandExecution", "command": encoded,
                "aggregated_output": encoded})),
            codex_item(
                json!({"type": "CommandExecution", "parsed_cmd": [{"cmd": encoded}],
                "stdout": encoded, "stderr": encoded}),
            ),
            codex_item(json!({"type": "McpToolCall", "arguments": secret,
                "result": {"content": blocks}})),
            codex_item(json!({"type": "McpToolCall", "error": {"message": encoded}})),
            codex_item(json!({"type": "FunctionCallOutput", "output": secret})),
            codex_item(json!({"type": "FunctionCallOutput", "output": encoded})),
            codex_item(json!({"type": "Extension", "action": secret})),
            codex_agent_item("after tools"),
        ],
        100,
    );

    for (id, calls, results) in [(ID_A, 1, 3), (ID_B, 2, 4), (ID_C, 7, 7)] {
        let entry = find_session(&f.paths, id, None).unwrap();
        let project = |redact| {
            Projection::open_snapshot(
                &entry,
                &Limits {
                    redact,
                    ..Limits::default()
                },
            )
            .unwrap()
            .collect::<Vec<_>>()
        };
        let original = project(false);
        let redacted = project(true);
        let shape = |records: &[due_recall::transcript::Record]| {
            records
                .iter()
                .map(|r| (r.index, r.kind, r.name.clone(), r.count))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&original), shape(&redacted), "{id}");
        assert_eq!(
            redacted
                .iter()
                .filter(|r| r.kind == RecordKind::ToolCall)
                .count(),
            calls
        );
        assert_eq!(
            redacted
                .iter()
                .filter(|r| r.kind == RecordKind::ToolResult)
                .count(),
            results
        );
        assert_eq!(
            redacted.last().unwrap().text.as_deref(),
            Some("after tools")
        );

        for (raw, clean) in original.iter().zip(&redacted) {
            let (Some(raw), Some(clean)) = (raw.text.as_deref(), clean.text.as_deref()) else {
                continue;
            };
            if raw.contains("synthetic-value") {
                assert!(!clean.contains("synthetic-value"), "{id}: {clean}");
                assert!(clean.contains("[redacted:assignment]"), "{id}: {clean}");
            }
            if id == ID_A && raw == encoded {
                assert_eq!(
                    serde_json::from_str::<Value>(clean).unwrap()["tokens"][0],
                    "[redacted:assignment]"
                );
                assert_eq!(clean, clean.trim());
            }
        }
    }
}
