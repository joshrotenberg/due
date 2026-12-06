//! Following a transcript written as Claude Code writes one.

use std::io::Write;
use std::time::Duration;

use due_session::SessionFile;
use futures_util::StreamExt;
use regia::agent::{End, Event};
use regia_agents::transcript::{follow, length, offset_mark, parse_offset};

const ID: &str = "11111111-2222-4333-8444-555555555555";
const OLD: &str = r#"{"type":"user","message":{"content":"Earlier."}}
{"type":"assistant","message":{"id":"m0","stop_reason":"end_turn","content":[{"type":"text","text":"Before."}]}}
"#;
const PROMPT: &str = r#"{"type":"user","timestamp":"2026-11-28T10:00:00.000Z","message":{"content":"Fix the test."}}
"#;
const TOOL: &str = r#"{"type":"assistant","timestamp":"2026-11-28T10:00:02.000Z","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"text","text":"Looking."},{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}
{"type":"user","timestamp":"2026-11-28T10:00:03.000Z","message":{"content":[{"type":"tool_result","content":"ok"}]}}
"#;
const END: &str = r#"{"type":"assistant","timestamp":"2026-11-28T10:00:05.000Z","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Fixed."}]}}
"#;
const INTERRUPT: &str = r#"{"type":"user","timestamp":"2026-11-28T10:00:04.000Z","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}
"#;

fn append(path: &std::path::Path, text: &str) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

async fn collect(
    mut events: futures_util::stream::BoxStream<'static, Result<Event, regia::agent::AgentError>>,
) -> Vec<Event> {
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = events.next().await {
            let event = event.unwrap();
            let ended = matches!(event, Event::Ended(_));
            seen.push(event);
            if ended {
                break;
            }
        }
    })
    .await
    .expect("the turn ended in time");
    seen
}

#[test]
fn marks_are_byte_offsets() {
    assert_eq!(parse_offset(&offset_mark(42)).unwrap(), 42);
    assert!(parse_offset(&regia::agent::Mark::new("new:1")).is_err());
    assert_eq!(length(None).unwrap(), 0);
    assert_eq!(
        length(Some(std::path::Path::new("/no/such/file"))).unwrap(),
        0
    );
}

#[tokio::test]
async fn a_turn_after_the_mark_is_followed_to_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{ID}.jsonl"));
    append(&path, OLD);
    let from = length(Some(&path)).unwrap();

    let file = SessionFile::from_path(&path).unwrap();
    let events = follow(move || Ok(Some(file.clone())), from);
    append(&path, PROMPT);
    append(&path, TOOL);
    append(&path, END);

    let seen = collect(events).await;
    assert_eq!(
        seen[0],
        Event::Accepted {
            prompt: Some("Fix the test.".into())
        }
    );
    assert!(seen.contains(&Event::Text("Looking.".into())), "{seen:?}");
    assert!(
        seen.iter()
            .any(|e| matches!(e, Event::Tool { name, .. } if name == "Bash")),
        "{seen:?}"
    );
    let Some(Event::Ended(outcome)) = seen.last() else {
        panic!("{seen:?}");
    };
    assert_eq!(outcome.end, End::Ended);
    assert_eq!(outcome.text, "Fixed.");
    assert_eq!(outcome.took, Duration::from_secs(5));
    assert_eq!(outcome.session_id.as_deref(), Some(ID));
    assert!(!seen.iter().any(|e| *e == Event::Text("Before.".into())));
}

#[tokio::test]
async fn the_file_is_waited_for_and_an_interruption_ends_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{ID}.jsonl"));
    let wanted = path.clone();
    let events = follow(
        move || {
            Ok(wanted
                .exists()
                .then(|| SessionFile::from_path(&wanted))
                .flatten())
        },
        0,
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    append(&path, PROMPT);
    append(&path, TOOL);
    append(&path, INTERRUPT);

    let seen = collect(events).await;
    let Some(Event::Ended(outcome)) = seen.last() else {
        panic!("{seen:?}");
    };
    assert_eq!(outcome.end, End::Interrupted);
    assert_eq!(outcome.text, "Looking.");
}

#[tokio::test]
async fn a_locate_error_ends_the_stream() {
    let mut events = follow(|| Err(std::io::Error::other("no roots")), 0);
    assert!(events.next().await.unwrap().is_err());
    assert!(events.next().await.is_none());
}
