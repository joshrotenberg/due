//! Give a new session its own ID so recall_search can exclude it.

use std::{
    io::{self, Read, Write},
    process::ExitCode,
};

use due_recall::Provider;
use serde::Deserialize;
use serde_json::json;

const MAX_PAYLOAD_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct SessionStart {
    session_id: String,
    transcript_path: Option<String>,
    hook_event_name: Option<String>,
}

pub(super) fn execute(provider: Option<Provider>) -> ExitCode {
    if due_core::worker_depth() > 0 {
        return ExitCode::SUCCESS;
    }
    let mut input = String::new();
    if let Ok(bytes) = io::stdin()
        .take(MAX_PAYLOAD_BYTES + 1)
        .read_to_string(&mut input)
        && bytes as u64 <= MAX_PAYLOAD_BYTES
        && let Some(output) = session_start(&input, provider)
    {
        let _ = writeln!(io::stdout().lock(), "{output}");
    }
    ExitCode::SUCCESS
}

fn session_start(input: &str, provider: Option<Provider>) -> Option<String> {
    let start: SessionStart = serde_json::from_str(input).ok()?;
    let id = start.session_id.trim();
    if start
        .hook_event_name
        .is_some_and(|event| event != "SessionStart")
        || id.is_empty()
        || id.len() > 1024
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    let provider = provider.unwrap_or_else(|| match start.transcript_path.as_deref() {
        Some(path) if path.split(['/', '\\']).any(|part| part == ".codex") => Provider::Codex,
        _ => Provider::Claude,
    });
    let context = format!(
        "This conversation is {provider} session {id}. Pass --exclude-session {id} --include-active \
         to due recall search, or exclude_session=\"{id}\" and include_active=true to recall_search. \
         This leaves out this conversation and includes other active sessions that match your filters."
    );
    Some(
        json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": context}})
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(output: &str) -> String {
        let value: serde_json::Value = serde_json::from_str(output).unwrap();
        assert_eq!(value["hookSpecificOutput"]["hookEventName"], "SessionStart");
        value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn names_the_session_and_its_provider_from_either_host() {
        let claude = r#"{"session_id":"27d1f434-b559-4583-8026-7c2ba30ac060","transcript_path":"/Users/me/.claude/projects/-w/27d1f434-b559-4583-8026-7c2ba30ac060.jsonl","cwd":"/w","hook_event_name":"SessionStart","source":"startup"}"#;
        let context_text = context(&session_start(claude, None).unwrap());
        assert!(context_text.contains("claude session 27d1f434-b559-4583-8026-7c2ba30ac060"));
        assert!(context_text.contains("exclude_session=\"27d1f434-b559-4583-8026-7c2ba30ac060\""));

        let codex = r#"{"session_id":"01a007a0-134e-70e2-84e5-a19ae6996317","transcript_path":"/Users/me/.codex/sessions/2026/10/08/rollout-x.jsonl"}"#;
        assert!(context(&session_start(codex, None).unwrap()).contains("codex session 01a007a0"));
        assert!(
            context(&session_start(codex, Some(Provider::Claude)).unwrap())
                .contains("claude session")
        );
    }

    #[test]
    fn anything_else_produces_no_output() {
        for bad in [
            "",
            "not json",
            "{}",
            r#"{"session_id":""}"#,
            r#"{"session_id":"a\"b"}"#,
            r#"{"session_id":"$(cmd)"}"#,
            r#"{"session_id":7}"#,
            r#"{"session_id":"valid-id","hook_event_name":"SessionEnd"}"#,
        ] {
            assert_eq!(session_start(bad, None), None, "{bad}");
        }
    }
}
