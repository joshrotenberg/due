//! What the tools answer with.

use std::collections::BTreeMap;

use regia::agent::{Holder, Status};
use regia::fleet::SessionInfo;
use regia::session::Keyboard;
use serde::Serialize;

/// What a program is doing: `state` is one of `starting`, `ready`,
/// `drafting`, `busy`, `dialog` and `exited`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct StatusView {
    pub state: &'static str,
    /// The text in the input area, when `drafting`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    /// The question asked, when `dialog`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog: Option<DialogView>,
    /// The program's exit status, when `exited` and tmux knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct DialogView {
    pub kind: String,
    pub text: String,
    /// The label of each answer.
    pub choices: Vec<String>,
}

impl StatusView {
    fn of(state: &'static str) -> Self {
        Self {
            state,
            draft: None,
            dialog: None,
            exit: None,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.state == "ready"
    }

    /// The state in a sentence: "the program is ...".
    pub fn phrase(&self) -> &'static str {
        match self.state {
            "starting" => "starting",
            "ready" => "ready",
            "drafting" => "holding a draft",
            "busy" => "busy",
            "dialog" => "showing a dialog",
            _ => "not running",
        }
    }
}

impl From<Status> for StatusView {
    fn from(status: Status) -> Self {
        match status {
            Status::Starting => Self::of("starting"),
            Status::Ready => Self::of("ready"),
            Status::Drafting(draft) => Self {
                draft: Some(draft),
                ..Self::of("drafting")
            },
            Status::Busy => Self::of("busy"),
            Status::Dialog(dialog) => Self {
                dialog: Some(DialogView {
                    kind: dialog.kind,
                    text: dialog.text,
                    choices: dialog.choices.into_iter().map(|c| c.label).collect(),
                }),
                ..Self::of("dialog")
            },
            Status::Exited(exit) => Self {
                exit,
                ..Self::of("exited")
            },
        }
    }
}

/// One session, as `start`, `list` and `status` report it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SessionView {
    pub name: String,
    pub plugin: String,
    pub cwd: String,
    pub labels: BTreeMap<String, String>,
    /// The agent's own id for the session, once it is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The program is running.
    pub alive: bool,
    /// When the session was started, as an RFC 3339 time.
    pub created: String,
    /// This server does not have the session's plugin, so it can list,
    /// capture and kill the session but not read its status or drive it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unknown_plugin: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusView>,
    /// Why there is no status, if reading it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl SessionView {
    pub fn new(info: SessionInfo, status: Option<StatusView>, error: Option<String>) -> Self {
        Self {
            name: info.name,
            plugin: info.agent,
            cwd: info.cwd.to_string_lossy().into_owned(),
            labels: info.labels,
            session_id: info.session_id,
            alive: info.alive,
            created: humantime::format_rfc3339_seconds(info.created).to_string(),
            unknown_plugin: !info.known,
            status,
            error,
        }
    }
}

/// Who besides regia is attached to a session.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct KeyboardView {
    /// A person is attached and can type. regia types nothing meanwhile.
    pub person: bool,
    /// People attached read-only.
    pub watchers: usize,
}

impl From<Keyboard> for KeyboardView {
    fn from(keyboard: Keyboard) -> Self {
        Self {
            person: keyboard.person,
            watchers: keyboard.watchers,
        }
    }
}

/// Who holds a session.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum HolderView {
    /// A person is attached to it.
    Person,
    /// A regia process is driving it.
    Lease { pid: u32 },
    /// Another process has the agent session open.
    Process { pid: u32, kind: String },
}

impl From<Holder> for HolderView {
    fn from(holder: Holder) -> Self {
        match holder {
            Holder::Person => Self::Person,
            Holder::Lease { pid, .. } => Self::Lease { pid },
            Holder::Process { pid, kind } => Self::Process { pid, kind },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use regia::agent::{Choice, Dialog};
    use regia::pane::Keys;
    use serde_json::json;

    use super::*;

    fn value(view: impl Serialize) -> serde_json::Value {
        serde_json::to_value(view).unwrap()
    }

    #[test]
    fn a_status_names_its_state_and_carries_only_what_the_state_has() {
        assert_eq!(
            value(StatusView::from(Status::Ready)),
            json!({"state": "ready"})
        );
        assert_eq!(
            value(StatusView::from(Status::Starting)),
            json!({"state": "starting"})
        );
        assert_eq!(
            value(StatusView::from(Status::Busy)),
            json!({"state": "busy"})
        );
        assert_eq!(
            value(StatusView::from(Status::Drafting("fix the".into()))),
            json!({"state": "drafting", "draft": "fix the"})
        );
        assert_eq!(
            value(StatusView::from(Status::Exited(Some(2)))),
            json!({"state": "exited", "exit": 2})
        );
        assert_eq!(
            value(StatusView::from(Status::Exited(None))),
            json!({"state": "exited"})
        );
        let dialog = Status::Dialog(Dialog {
            kind: "trust".into(),
            text: "Do you trust this folder?".into(),
            choices: vec![
                Choice {
                    label: "Yes".into(),
                    keys: Keys::from(["Enter"]),
                },
                Choice {
                    label: "No".into(),
                    keys: Keys::from(["Down", "Enter"]),
                },
            ],
        });
        assert_eq!(
            value(StatusView::from(dialog)),
            json!({"state": "dialog", "dialog": {
                "kind": "trust",
                "text": "Do you trust this folder?",
                "choices": ["Yes", "No"],
            }})
        );
    }

    #[test]
    fn a_session_has_its_plugin_folder_labels_and_start_time() {
        let info = SessionInfo {
            name: "review".into(),
            agent: "claude".into(),
            known: true,
            cwd: PathBuf::from("/work"),
            labels: BTreeMap::from([("role".to_owned(), "review".to_owned())]),
            session_id: Some("abc".into()),
            alive: true,
            exit: None,
            created: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        };
        let view = SessionView::new(info.clone(), Some(Status::Ready.into()), None);
        assert_eq!(
            value(view),
            json!({
                "name": "review",
                "plugin": "claude",
                "cwd": "/work",
                "labels": {"role": "review"},
                "session_id": "abc",
                "alive": true,
                "created": "2023-11-14T22:13:20Z",
                "status": {"state": "ready"},
            })
        );

        let stranger = SessionInfo {
            known: false,
            session_id: None,
            labels: BTreeMap::new(),
            ..info
        };
        assert_eq!(
            value(SessionView::new(stranger, None, None)),
            json!({
                "name": "review",
                "plugin": "claude",
                "cwd": "/work",
                "labels": {},
                "alive": true,
                "created": "2023-11-14T22:13:20Z",
                "unknown_plugin": true,
            })
        );
    }

    #[test]
    fn a_holder_says_what_kind_it_is() {
        assert_eq!(
            value(HolderView::from(Holder::Person)),
            json!({"type": "person"})
        );
        let lease = Holder::Lease {
            pid: 7,
            since: UNIX_EPOCH,
        };
        assert_eq!(
            value(HolderView::from(lease)),
            json!({"type": "lease", "pid": 7})
        );
        let process = Holder::Process {
            pid: 9,
            kind: "claude-interactive".into(),
        };
        assert_eq!(
            value(HolderView::from(process)),
            json!({"type": "process", "pid": 9, "kind": "claude-interactive"})
        );
    }
}
