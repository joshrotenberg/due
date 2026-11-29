//! The turns of a session, each with who started it, its prompt, how it
//! ended and its answer. And the same as messages, by type.
//!
//! Turn history uses the same boundaries as live follow. Claude Code records
//! the prompt before the turn. Codex records the turn's start before the prompt.
//!
//! Who started a turn:
//!
//! | | Claude Code | Codex |
//! |---|---|---|
//! | A person | Plain text, or a tag of the person's own, such as a slash command | The trigger `composer`, `user`, `queue` or `remote_ios` |
//! | A headless caller | The record's entrypoint is `sdk-cli` or `sdk-ts` | The trigger `exec` |
//! | The harness | Any other tag: a finished task, a schedule, another session's message | Any other trigger |

use std::io;

use crate::events::Event;
use crate::follow::history;
use crate::{Provider, SessionFile};

/// Who started a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum From {
    Person,
    Headless,
    Harness,
}

impl From {
    pub fn name(&self) -> &'static str {
        match self {
            From::Person => "person",
            From::Headless => "headless",
            From::Harness => "harness",
        }
    }
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Ended,
    Interrupted,
    /// Still going, or a prompt that nothing has answered yet.
    Open,
    /// Another turn began over it: Codex started a turn while this one was
    /// open.
    Lost,
}

impl End {
    pub fn name(self) -> &'static str {
        match self {
            End::Ended => "ended",
            End::Interrupted => "interrupted",
            End::Open => "open",
            End::Lost => "lost",
        }
    }
}

/// What a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// What started a turn, or was sent during one.
    Prompt,
    /// The final text of a turn.
    Answer,
    /// Text the model wrote between tool calls.
    Note,
    /// A tool call: its name and what it was called with.
    Tool,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Prompt, Kind::Answer, Kind::Note, Kind::Tool];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Prompt => "prompt",
            Kind::Answer => "answer",
            Kind::Note => "note",
            Kind::Tool => "tool",
        }
    }
}

/// One message of a turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub turn: usize,
    pub kind: Kind,
    pub at: Option<i64>,
    pub text: Option<String>,
    /// The tool's name.
    pub name: Option<String>,
    /// A prompt sent while the turn was open.
    pub steer: bool,
    /// For the prompt that started the turn.
    pub from: Option<From>,
    pub event: Option<String>,
}

/// One turn that has been, or is.
#[derive(Debug, Clone, PartialEq)]
pub struct PastTurn {
    pub n: usize,
    pub from: Option<From>,
    /// The tag or the trigger that says where the prompt came from.
    pub event: Option<String>,
    /// `None` when no prompt is recorded for the turn.
    pub prompt: Option<String>,
    /// Prompts sent while the turn was open.
    pub steers: Vec<String>,
    pub end: End,
    /// Why it ended, as the file says: `end_turn`, `task_complete`,
    /// `interrupted`.
    pub reason: Option<String>,
    pub answer: Option<String>,
    pub started: Option<i64>,
    pub ended: Option<i64>,
    pub took_s: Option<f64>,
    /// The tools it called, in order.
    pub tools: Vec<String>,
    pub notes: usize,
    /// Its notes, tool calls and steers, in order.
    items: Vec<Message>,
    prompt_at: Option<i64>,
}

/// What a person did locally, which starts no turn by itself.
const LOCAL: [&str; 5] = [
    "local-command-stdout",
    "local-command-stderr",
    "bash-input",
    "bash-stdout",
    "bash-stderr",
];

/// Tags on what a person did, not the harness.
fn by_person(tag: &str) -> bool {
    LOCAL.contains(&tag) || tag == "command-name" || tag == "command-message"
}

/// Codex turn triggers that are a person at a client.
const PERSON_TRIGGERS: [&str; 4] = ["composer", "user", "remote_ios", "queue"];

#[derive(Clone)]
struct Asked {
    text: String,
    tag: Option<String>,
    entrypoint: Option<String>,
    at: Option<i64>,
}

impl Asked {
    fn local(&self) -> bool {
        self.tag.as_deref().is_some_and(|tag| LOCAL.contains(&tag))
    }
}

/// A turn while it is being put together.
#[derive(Clone)]
struct Building {
    turn: PastTurn,
    tag: Option<String>,
    entrypoint: Option<String>,
    trigger: Option<String>,
}

impl Building {
    fn new(n: usize, started: Option<i64>, trigger: Option<String>) -> Self {
        Building {
            turn: PastTurn {
                n,
                from: None,
                event: None,
                prompt: None,
                steers: Vec::new(),
                end: End::Open,
                reason: None,
                answer: None,
                started,
                ended: None,
                took_s: None,
                tools: Vec::new(),
                notes: 0,
                items: Vec::new(),
                prompt_at: None,
            },
            tag: None,
            entrypoint: None,
            trigger,
        }
    }

    fn take(&mut self, asked: Asked) {
        self.turn.prompt = Some(asked.text);
        self.turn.prompt_at = asked.at;
        self.tag = asked.tag;
        self.entrypoint = asked.entrypoint;
    }

    fn item(&mut self, kind: Kind, at: Option<i64>, text: Option<String>, name: Option<String>) {
        let turn = self.turn.n;
        self.turn.items.push(Message {
            turn,
            kind,
            at,
            text,
            name,
            steer: kind == Kind::Prompt,
            from: None,
            event: None,
        });
    }

    /// The turn, with who started it.
    fn finish(mut self, end: End) -> PastTurn {
        self.turn.end = end;
        let (from, event) = match (&self.trigger, &self.tag) {
            (Some(trigger), _) if PERSON_TRIGGERS.contains(&trigger.as_str()) => {
                (Some(From::Person), None)
            }
            (Some(trigger), _) if trigger == "exec" => (Some(From::Headless), None),
            (Some(trigger), _) => (Some(From::Harness), Some(trigger.clone())),
            (None, Some(tag)) if !by_person(tag) => (Some(From::Harness), Some(tag.clone())),
            (None, _) if self.turn.prompt.is_none() => (None, None),
            (None, tag) => {
                let headless = matches!(self.entrypoint.as_deref(), Some("sdk-cli" | "sdk-ts"));
                (
                    Some(if headless {
                        From::Headless
                    } else {
                        From::Person
                    }),
                    tag.clone(),
                )
            }
        };
        self.turn.from = from;
        self.turn.event = event;
        self.turn
    }
}

/// Folds events into turns, one event at a time.
pub(crate) struct Fold {
    provider: Provider,
    done: Vec<PastTurn>,
    open: Option<Building>,
    /// Prompts written since the last turn began, waiting for theirs.
    pending: Vec<Asked>,
}

impl Fold {
    pub(crate) fn new(provider: Provider) -> Self {
        Fold {
            provider,
            done: Vec::new(),
            open: None,
            pending: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, event: Event) {
        match event {
            Event::Prompt {
                at,
                text,
                tag,
                entrypoint,
                ..
            } => {
                let asked = Asked {
                    text,
                    tag,
                    entrypoint,
                    at,
                };
                match &mut self.open {
                    Some(turn)
                        if self.provider == Provider::Codex && turn.turn.prompt.is_none() =>
                    {
                        turn.take(asked)
                    }
                    Some(turn) => {
                        turn.turn.steers.push(asked.text.clone());
                        turn.item(Kind::Prompt, asked.at, Some(asked.text), None);
                    }
                    None => {
                        // A local command is two records: its name, then
                        // its output.
                        let name_before = self
                            .pending
                            .last()
                            .is_some_and(|before| before.tag.as_deref() == Some("command-name"));
                        if asked.local() && name_before {
                            self.pending.pop();
                        }
                        self.pending.push(asked);
                    }
                }
            }
            Event::Started { n, at, trigger } => {
                if let Some(before) = self.open.take() {
                    self.done.push(before.finish(End::Lost));
                }
                let mut turn = Building::new(n, at, trigger);
                // The last prompt that is not a local command, or the last.
                let chosen = self
                    .pending
                    .iter()
                    .rposition(|asked| !asked.local())
                    .or(self.pending.len().checked_sub(1));
                if let Some(index) = chosen {
                    turn.take(self.pending.swap_remove(index));
                }
                self.pending.clear();
                self.open = Some(turn);
            }
            Event::Tool { name, at, input } => {
                if let Some(turn) = &mut self.open {
                    turn.turn.tools.push(name.clone());
                    turn.item(Kind::Tool, at, input, Some(name));
                }
            }
            Event::Note { at, text } => {
                if let Some(turn) = &mut self.open {
                    turn.turn.notes += 1;
                    turn.item(Kind::Note, at, Some(text), None);
                }
            }
            Event::Ended {
                reason,
                text,
                at,
                took_s,
                ..
            } => {
                if let Some(mut turn) = self.open.take() {
                    turn.turn.reason = Some(reason);
                    turn.turn.answer = text;
                    turn.turn.ended = at;
                    turn.turn.took_s = took_s;
                    self.done.push(turn.finish(End::Ended));
                }
            }
            Event::Interrupted {
                reason, at, took_s, ..
            } => {
                if let Some(mut turn) = self.open.take() {
                    turn.turn.reason = Some(reason);
                    turn.turn.ended = at;
                    turn.turn.took_s = took_s;
                    self.done.push(turn.finish(End::Interrupted));
                }
            }
        }
    }

    /// The turns that are over, oldest first.
    pub(crate) fn done(&self) -> &[PastTurn] {
        &self.done
    }

    /// The turn still open, or a prompt nothing has answered yet. A local
    /// command at the end is not a prompt.
    pub(crate) fn current(&self) -> Option<PastTurn> {
        if let Some(turn) = &self.open {
            return Some(turn.clone().finish(End::Open));
        }
        let waiting = self.pending.last().filter(|waiting| !waiting.local())?;
        let mut turn = Building::new(self.done.len() + 1, waiting.at, None);
        turn.take(waiting.clone());
        Some(turn.finish(End::Open))
    }

    /// Every turn, with the current one last.
    pub(crate) fn finish(mut self) -> Vec<PastTurn> {
        if let Some(current) = self.current() {
            self.done.push(current);
        }
        self.done
    }
}

/// Folds events into turns.
pub(crate) fn turns(provider: Provider, events: Vec<Event>) -> Vec<PastTurn> {
    let mut fold = Fold::new(provider);
    for event in events {
        fold.push(event);
    }
    fold.finish()
}

/// Every turn of a session, oldest first.
pub fn last(file: &SessionFile) -> io::Result<Vec<PastTurn>> {
    let (events, _) = history(file)?;
    Ok(turns(file.provider, events))
}

/// The messages of turns, in order: each turn's prompt, its notes, tool
/// calls and steers, then its answer.
pub fn messages(turns: &[PastTurn]) -> Vec<Message> {
    let mut all = Vec::new();
    for turn in turns {
        if turn.prompt.is_some() {
            all.push(Message {
                turn: turn.n,
                kind: Kind::Prompt,
                at: turn.prompt_at,
                text: turn.prompt.clone(),
                name: None,
                steer: false,
                from: turn.from.clone(),
                event: turn.event.clone(),
            });
        }
        all.extend(turn.items.iter().cloned());
        if turn.answer.is_some() {
            all.push(Message {
                turn: turn.n,
                kind: Kind::Answer,
                at: turn.ended,
                text: turn.answer.clone(),
                name: None,
                steer: false,
                from: None,
                event: None,
            });
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Steps;

    fn fold(provider: Provider, lines: &[&str]) -> Vec<PastTurn> {
        let mut steps = Steps::new(provider);
        let mut events = Vec::new();
        for line in lines {
            steps.line(line, &mut events);
        }
        steps.flush(&mut events);
        turns(provider, events)
    }

    const P1: &str = r#"{"type":"user","timestamp":"2026-11-28T10:00:00.000Z","entrypoint":"cli","message":{"content":"Fix the test."}}"#;
    const NOTE_TOOL: &str = r#"{"type":"assistant","timestamp":"2026-11-28T10:00:02.000Z","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"text","text":"Looking."},{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}"#;
    const STEER: &str = r#"{"type":"user","timestamp":"2026-11-28T10:00:03.000Z","message":{"content":"Also the docs."}}"#;
    const END: &str = r#"{"type":"assistant","timestamp":"2026-11-28T10:00:05.000Z","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Done."}]}}"#;
    const TASK: &str = r#"{"type":"user","timestamp":"2026-11-28T10:01:00.000Z","message":{"content":"<task-notification><summary>Build done</summary></task-notification>"}}"#;
    const SDK: &str = r#"{"type":"user","timestamp":"2026-11-28T10:02:00.000Z","entrypoint":"sdk-cli","message":{"content":"Review the diff."}}"#;
    const NAME: &str =
        r#"{"type":"user","message":{"content":"<command-name>/model</command-name>"}}"#;
    const OUT: &str = r#"{"type":"user","message":{"content":"<local-command-stdout>Set model</local-command-stdout>"}}"#;

    #[test]
    fn claude_a_turn_has_its_prompt_its_work_and_its_answer() {
        let turns = fold(Provider::Claude, &[P1, NOTE_TOOL, STEER, END]);
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert_eq!((turn.n, turn.end), (1, End::Ended));
        assert_eq!(turn.from, Some(From::Person));
        assert_eq!(turn.event, None);
        assert_eq!(turn.prompt.as_deref(), Some("Fix the test."));
        assert_eq!(turn.steers, ["Also the docs."]);
        assert_eq!(turn.answer.as_deref(), Some("Done."));
        assert_eq!(turn.reason.as_deref(), Some("end_turn"));
        assert_eq!(turn.tools, ["Bash"]);
        assert_eq!(turn.notes, 1);
        assert_eq!(turn.took_s, Some(5.0));

        let all = messages(&turns);
        let kinds: Vec<(Kind, Option<&str>, bool)> = all
            .iter()
            .map(|m| (m.kind, m.text.as_deref(), m.steer))
            .collect();
        assert_eq!(
            kinds,
            [
                (Kind::Prompt, Some("Fix the test."), false),
                (Kind::Note, Some("Looking."), false),
                (Kind::Tool, Some(r#"{"command":"ls"}"#), false),
                (Kind::Prompt, Some("Also the docs."), true),
                (Kind::Answer, Some("Done."), false),
            ]
        );
        assert_eq!(messages(&turns)[2].name.as_deref(), Some("Bash"));
    }

    #[test]
    fn claude_who_started_a_turn_comes_from_the_tag_and_the_entrypoint() {
        let turns = fold(Provider::Claude, &[P1, END, TASK, END, SDK, END]);
        let who: Vec<(Option<From>, Option<&str>)> = turns
            .iter()
            .map(|turn| (turn.from.clone(), turn.event.as_deref()))
            .collect();
        assert_eq!(
            who,
            [
                (Some(From::Person), None),
                (Some(From::Harness), Some("task-notification")),
                (Some(From::Headless), None),
            ]
        );
        assert_eq!(turns[1].prompt.as_deref(), Some("Build done"));
    }

    #[test]
    fn claude_a_local_command_is_no_turn_and_a_prompt_with_no_answer_is_open() {
        assert_eq!(fold(Provider::Claude, &[P1, END, NAME, OUT]).len(), 1);
        assert_eq!(fold(Provider::Claude, &[NAME, OUT]).len(), 0);
        // The prompt before a local command is the one a later turn takes.
        let turns = fold(Provider::Claude, &[P1, NAME, OUT, END]);
        assert_eq!(turns[0].prompt.as_deref(), Some("Fix the test."));

        let turns = fold(Provider::Claude, &[P1, END, P1]);
        assert_eq!(turns.len(), 2);
        assert_eq!((turns[1].n, turns[1].end), (2, End::Open));
        assert_eq!(turns[1].answer, None);
    }

    #[test]
    fn claude_a_turn_with_no_prompt_is_from_nobody() {
        let turns = fold(Provider::Claude, &[END]);
        assert_eq!(turns[0].from, None);
        assert_eq!(turns[0].prompt, None);
        assert_eq!(messages(&turns).len(), 1);
    }

    fn started(trigger: &str) -> String {
        format!(
            r#"{{"type":"event_msg","timestamp":"2026-11-28T10:00:00.000Z","payload":{{"type":"task_started","turn_attribution":{{"turn_trigger":"{trigger}"}}}}}}"#
        )
    }
    const PROMPT: &str = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Review the diff."}]}}"#;
    const SECOND: &str = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"And the tests."}]}}"#;
    const COMMENT: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Reading."}]}}"#;
    const CALL: &str = r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"ls\"}"}}"#;
    const COMPLETE: &str = r#"{"type":"event_msg","timestamp":"2026-11-28T10:00:09.000Z","payload":{"type":"task_complete","last_agent_message":"No findings."}}"#;
    const ABORTED: &str =
        r#"{"type":"event_msg","payload":{"type":"turn_aborted","reason":"interrupted"}}"#;

    #[test]
    fn codex_a_turn_takes_the_first_prompt_after_its_start() {
        let exec = started("exec");
        let turns = fold(
            Provider::Codex,
            &[&exec, PROMPT, COMMENT, CALL, SECOND, COMPLETE],
        );
        let turn = &turns[0];
        assert_eq!(turn.from, Some(From::Headless));
        assert_eq!(turn.prompt.as_deref(), Some("Review the diff."));
        assert_eq!(turn.steers, ["And the tests."]);
        assert_eq!((turn.notes, turn.tools.len()), (1, 1));
        assert_eq!(turn.answer.as_deref(), Some("No findings."));
        assert_eq!(messages(&turns)[2].text.as_deref(), Some(r#"{"cmd":"ls"}"#));
    }

    #[test]
    fn codex_the_trigger_says_who_started_a_turn() {
        for (trigger, from, event) in [
            ("composer", From::Person, None),
            ("queue", From::Person, None),
            ("exec", From::Headless, None),
            ("guardian_review", From::Harness, Some("guardian_review")),
        ] {
            let line = started(trigger);
            let turns = fold(Provider::Codex, &[&line, PROMPT, COMPLETE]);
            assert_eq!(turns[0].from, Some(from), "{trigger}");
            assert_eq!(turns[0].event.as_deref(), event, "{trigger}");
        }
    }

    #[test]
    fn codex_a_turn_another_began_over_is_lost_and_an_abort_has_no_answer() {
        let line = started("composer");
        let turns = fold(Provider::Codex, &[&line, PROMPT, &line, ABORTED, &line]);
        let ends: Vec<End> = turns.iter().map(|turn| turn.end).collect();
        assert_eq!(ends, [End::Lost, End::Interrupted, End::Open]);
        assert_eq!(turns[1].answer, None);
        assert_eq!(turns[1].reason.as_deref(), Some("interrupted"));
    }
}
