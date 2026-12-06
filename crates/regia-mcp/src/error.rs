//! Why a tool call failed.

use regia::agent::AgentError;
use regia::fleet::FleetError;
use regia::session::Step;
use regia::{PaneError, Refusal, SessionError, TurnError};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tower_mcp::CallToolResult;

use crate::view::{HolderView, StatusView};

/// A failed tool call: a kind to branch on, a message to read, and
/// details that depend on the kind.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Failure {
    kind: &'static str,
    message: String,
    details: Map<String, Value>,
}

impl Failure {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            details: Map::new(),
        }
    }

    /// The arguments were wrong.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_input", message)
    }

    pub fn not_found(session: &str) -> Self {
        Self::new("not_found", format!("no session named {session:?}"))
    }

    /// Something outside the call's control went wrong.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }

    fn with(mut self, name: &str, value: impl Serialize) -> Self {
        let value = serde_json::to_value(value).unwrap_or(Value::Null);
        if !value.is_null() {
            self.details.insert(name.to_owned(), value);
        }
        self
    }

    #[cfg(test)]
    pub fn kind(&self) -> &'static str {
        self.kind
    }

    /// `{"kind", "message", ...details}`.
    fn body(self) -> Value {
        let mut body = Map::new();
        body.insert("kind".into(), self.kind.into());
        body.insert("message".into(), self.message.into());
        body.extend(self.details);
        Value::Object(body)
    }

    /// An error result: `{"error": {"kind", "message", ...}}`.
    pub fn into_result(self) -> CallToolResult {
        let mut result = json_result(json!({"error": self.body()}));
        result.is_error = true;
        result
    }
}

/// A result with `value` as its structured content and as JSON text.
pub(crate) fn json_result(value: Value) -> CallToolResult {
    let mut result = CallToolResult::text(value.to_string());
    result.structured_content = Some(value);
    result
}

/// The result of a tool that answers with JSON.
pub(crate) fn reply<T: Serialize>(result: Result<T, Failure>) -> CallToolResult {
    let value = result.and_then(|value| {
        serde_json::to_value(value).map_err(|error| Failure::failed(error.to_string()))
    });
    match value {
        Ok(value) => json_result(value),
        Err(failure) => failure.into_result(),
    }
}

fn refused(refusal: Refusal) -> Failure {
    match refusal {
        Refusal::NotReady(status) => {
            let status = StatusView::from(status);
            Failure::new("not_ready", format!("the program is {}", status.phrase()))
                .with("status", status)
        }
        Refusal::Held(holder) => {
            let message = Refusal::Held(holder.clone()).to_string();
            Failure::new("held", message).with("holder", HolderView::from(holder))
        }
        Refusal::DraftConflict { screen } => Failure::new(
            "draft_conflict",
            "the input area holds text this server did not type",
        )
        .with("screen", screen.text()),
    }
}

fn step(step: Step) -> &'static str {
    match step {
        Step::Paste => "paste",
        Step::Submit => "submit",
        Step::Accept => "accept",
    }
}

impl From<PaneError> for Failure {
    fn from(error: PaneError) -> Self {
        let message = error.to_string();
        match error {
            PaneError::Gone => Self::new("not_found", "the session is gone"),
            PaneError::NameTaken(_) => Self::new("name_taken", message),
            PaneError::InvalidName(_) | PaneError::InvalidInput(_) => Self::invalid(message),
            PaneError::NoSocket | PaneError::Transport(_) | PaneError::Io(_) => {
                Self::failed(message)
            }
        }
    }
}

impl From<AgentError> for Failure {
    fn from(error: AgentError) -> Self {
        let message = error.to_string();
        match error {
            AgentError::Unsupported { .. } => Self::new("unsupported", message),
            AgentError::UnknownMark(_) => Self::invalid(message),
            AgentError::Pane(error) => error.into(),
            AgentError::Io(_) => Self::failed(message),
        }
    }
}

impl From<SessionError> for Failure {
    fn from(error: SessionError) -> Self {
        let message = error.to_string();
        match error {
            SessionError::Refused(refusal) => refused(refusal),
            SessionError::NotSubmitted { reason } => {
                Self::new("not_submitted", message).with("reason", refused(reason).body())
            }
            SessionError::NotAccepted { screen } => {
                Self::new("not_accepted", message).with("screen", screen.text())
            }
            SessionError::Indeterminate { step: failed } => {
                Self::new("indeterminate", message).with("step", step(failed))
            }
            SessionError::NotFound(program) => Self::new(
                "program_not_found",
                format!("the program {program:?} was not found"),
            ),
            SessionError::ExitedAtStartup { code, screen } => {
                Self::new("exited_at_startup", message)
                    .with("exit", code)
                    .with("screen", screen.text())
            }
            SessionError::NameTaken(_) => Self::new("name_taken", message),
            SessionError::OtherSession { .. } => Self::invalid(message),
            SessionError::Turn(TurnError::Failed(_)) => Self::new("turn_failed", message),
            SessionError::Turn(TurnError::Unfinished) => Self::new("turn_unfinished", message),
            SessionError::Limit { max } => Self::new("limit", message).with("max", max),
            SessionError::Agent(error) => error.into(),
            SessionError::Pane(error) => error.into(),
            SessionError::WrongAgent { .. }
            | SessionError::Server(_)
            | SessionError::NoStateDir
            | SessionError::Io(_) => Self::failed(message),
        }
    }
}

impl From<FleetError> for Failure {
    fn from(error: FleetError) -> Self {
        let message = error.to_string();
        match error {
            FleetError::NotFound(name) => Self::not_found(&name),
            FleetError::UnknownAgent { session, agent } => Self::new(
                "unknown_plugin",
                format!(
                    "session {session:?} runs plugin {agent:?}, which this server does not have"
                ),
            )
            .with("plugin", agent),
            FleetError::Session(error) => error.into(),
            FleetError::Pane(error) => error.into(),
            FleetError::WrongType { .. } | FleetError::Transport(_) | FleetError::Server(_) => {
                Self::failed(message)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use regia::agent::{Holder, Status};
    use regia::pane::Screen;

    use super::*;

    fn body(error: impl Into<Failure>) -> Value {
        error.into().body()
    }

    fn screen(text: &str) -> Screen {
        Screen {
            lines: text.lines().map(str::to_owned).collect(),
            ..Screen::default()
        }
    }

    #[test]
    fn a_refusal_says_why_nothing_was_typed() {
        assert_eq!(
            body(SessionError::Refused(Refusal::NotReady(Status::Busy))),
            json!({
                "kind": "not_ready",
                "message": "the program is busy",
                "status": {"state": "busy"},
            })
        );
        assert_eq!(
            body(SessionError::Refused(Refusal::Held(Holder::Person))),
            json!({
                "kind": "held",
                "message": "a person has the keyboard",
                "holder": {"type": "person"},
            })
        );
        assert_eq!(
            body(SessionError::Refused(Refusal::DraftConflict {
                screen: screen("regia$ half a com\n"),
            })),
            json!({
                "kind": "draft_conflict",
                "message": "the input area holds text this server did not type",
                "screen": "regia$ half a com",
            })
        );
    }

    #[test]
    fn a_failed_submit_names_its_step_or_its_reason() {
        let typed = SessionError::NotSubmitted {
            reason: Refusal::Held(Holder::Person),
        };
        let typed = body(typed);
        assert_eq!(typed["kind"], "not_submitted");
        assert_eq!(typed["reason"]["kind"], "held");
        assert_eq!(
            body(SessionError::Indeterminate { step: Step::Paste })["step"],
            "paste"
        );
        let unaccepted = body(SessionError::NotAccepted {
            screen: screen("> hello"),
        });
        assert_eq!(unaccepted["kind"], "not_accepted");
        assert_eq!(unaccepted["screen"], "> hello");
    }

    #[test]
    fn a_failed_start_says_what_stopped_it() {
        assert_eq!(
            body(SessionError::NotFound("nope".into())),
            json!({"kind": "program_not_found", "message": "the program \"nope\" was not found"})
        );
        let exited = body(SessionError::ExitedAtStartup {
            code: Some(3),
            screen: screen("sh: nope: not found"),
        });
        assert_eq!(exited["kind"], "exited_at_startup");
        assert_eq!(exited["exit"], 3);
        assert_eq!(exited["screen"], "sh: nope: not found");
        assert_eq!(
            body(SessionError::NameTaken("a".into()))["kind"],
            "name_taken"
        );
        let limit = body(SessionError::Limit { max: 2 });
        assert_eq!(limit["kind"], "limit");
        assert_eq!(limit["max"], 2);
        assert_eq!(
            body(PaneError::InvalidName("a b".into()))["kind"],
            "invalid_input"
        );
    }

    #[test]
    fn a_missing_session_or_plugin_is_named() {
        assert_eq!(
            body(FleetError::NotFound("a".into())),
            json!({"kind": "not_found", "message": "no session named \"a\""})
        );
        assert_eq!(body(PaneError::Gone)["kind"], "not_found");
        let unknown = body(FleetError::UnknownAgent {
            session: "a".into(),
            agent: "codex".into(),
        });
        assert_eq!(unknown["kind"], "unknown_plugin");
        assert_eq!(unknown["plugin"], "codex");
    }

    #[test]
    fn an_error_result_is_flagged_and_structured() {
        let result = Failure::invalid("cwd must be an absolute path").into_result();
        assert!(result.is_error);
        let expected = json!({"error": {
            "kind": "invalid_input",
            "message": "cwd must be an absolute path",
        }});
        assert_eq!(result.structured_content, Some(expected.clone()));
        assert_eq!(
            serde_json::from_str::<Value>(&result.all_text()).unwrap(),
            expected
        );

        let ok = reply(Ok::<_, Failure>(json!({"name": "a"})));
        assert!(!ok.is_error);
        assert_eq!(ok.structured_content, Some(json!({"name": "a"})));
        assert_eq!(Failure::failed("x").kind(), "failed");
    }
}
