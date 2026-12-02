use due_session::redact;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::state::SessionKey;

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub evidence: Evidence,
    pub fingerprint: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Evidence {
    Text(String),
    Locations(Vec<Location>),
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Location {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    New,
    Delivered,
    Acked,
    Dismissed,
    Resolved,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Disposition {
    Open,
    Acknowledged,
    Dismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Id {
    pub follower: Uuid,
    pub index: usize,
}

impl std::fmt::Display for Id {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}-{}", self.follower, self.index + 1)
    }
}

impl std::str::FromStr for Id {
    type Err = &'static str;

    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        let invalid = "invalid finding ID";
        let (follower, number) = text.rsplit_once('-').ok_or(invalid)?;
        let id = Self {
            follower: follower.parse().map_err(|_| invalid)?,
            index: number
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .ok_or(invalid)?,
        };
        if text != id.to_string() {
            return Err(invalid);
        }
        Ok(id)
    }
}

impl Id {
    pub fn uri(self) -> String {
        format!("seguimi://findings/{self}")
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Range {
    pub start_byte: u64,
    pub end_byte: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Attribution {
    pub id: Uuid,
    pub completed_at: u64,
    pub provenance: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Note {
    text: String,
    created_at: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Record {
    #[serde(flatten)]
    pub finding: Finding,
    // These two fields let existing logs retain their status after an upgrade.
    #[serde(skip_serializing_if = "Option::is_none")]
    disposition: Option<Disposition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Status>,
    pub offered: bool,
    pub blocked: bool,
    created_at: Option<u64>,
    updated_at: Option<u64>,
    review: Option<Attribution>,
    range: Option<Range>,
    #[serde(default)]
    notes: Vec<Note>,
    pub pending_recheck: Option<Uuid>,
}

impl Record {
    pub fn new(finding: Finding, review: &Attribution, range: Range) -> Self {
        Self {
            finding,
            status: Some(Status::New),
            disposition: None,
            delivered: None,
            offered: false,
            blocked: false,
            created_at: Some(review.completed_at),
            updated_at: Some(review.completed_at),
            range: Some(range),
            review: Some(review.clone()),
            notes: Vec::new(),
            pending_recheck: None,
        }
    }

    pub fn status(&self) -> Status {
        self.status.unwrap_or(match self.disposition {
            Some(Disposition::Acknowledged) => Status::Acked,
            Some(Disposition::Dismissed) => Status::Dismissed,
            _ if self.delivered == Some(true) => Status::Delivered,
            _ => Status::New,
        })
    }

    pub fn set_status(&mut self, status: Status, at: u64) {
        if self.status() == status {
            return;
        }
        self.status = Some(status);
        self.disposition = None;
        self.delivered = None;
        self.updated_at = Some(at);
        self.pending_recheck = (status == Status::Resolved).then(Uuid::new_v4);
        if status == Status::New {
            self.offered = false;
            self.blocked = false;
        }
    }

    pub fn add_note(&mut self, text: String, at: u64) {
        self.notes.push(Note {
            text,
            created_at: at,
        });
        self.updated_at = Some(at);
    }

    pub fn open(&self) -> bool {
        matches!(self.status(), Status::New | Status::Delivered)
    }

    pub fn document(&self, id: Id, session: &SessionKey) -> serde_json::Value {
        let finding = &self.finding;
        serde_json::json!({
            "id": id.to_string(), "follower": id.follower, "session": session,
            "severity": finding.severity, "title": finding.title, "detail": finding.detail,
            "evidence": finding.evidence, "fingerprint": finding.fingerprint, "status": self.status(),
            "created_at": self.created_at, "updated_at": self.updated_at, "review": self.review,
            "range": self.range, "notes": self.notes,
        })
    }

    pub fn push_line(&self, id: Id) -> String {
        let title = self
            .finding
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "[seguimi] {}: {title} ({})",
            self.finding.severity.label(),
            id.uri()
        )
    }

    pub fn stop_reason(&self, id: Id) -> String {
        format!("{}\n{}", self.push_line(id), self.finding.detail)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Confirmed,
    StillOpen,
}

#[derive(Debug, Deserialize)]
pub struct RecheckResult {
    pub id: String,
    pub verdict: Verdict,
    pub detail: Option<String>,
}

#[derive(Debug, Default)]
pub struct ReviewReply {
    pub findings: Vec<Finding>,
    pub rechecks: Vec<RecheckResult>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reply {
    List(Vec<Finding>),
    WithRechecks(ReviewReplyEnvelope),
    Wrapped { findings: Vec<Finding> },
    Single(Finding),
}

// Require a key so unrelated JSON objects are not mistaken for a review.
#[derive(Deserialize)]
struct ReviewReplyEnvelope {
    #[serde(default)]
    findings: Vec<Finding>,
    rechecks: Vec<RecheckResult>,
}

pub fn parse(text: &str) -> Option<ReviewReply> {
    let text = head(text, 64 * 1024);
    let fenced = text.split("```").skip(1).step_by(2).find_map(|body| {
        serde_json::from_str(
            body.trim()
                .strip_prefix("json")
                .unwrap_or(body.trim())
                .trim(),
        )
        .ok()
    });
    let reply = fenced.or_else(|| {
        text.match_indices(['[', '{']).find_map(|(index, _)| {
            serde_json::Deserializer::from_str(&text[index..])
                .into_iter::<Reply>()
                .next()
                .and_then(std::result::Result::ok)
        })
    })?;
    let mut reply = match reply {
        Reply::List(findings) | Reply::Wrapped { findings } => ReviewReply {
            findings,
            rechecks: Vec::new(),
        },
        Reply::WithRechecks(reply) => ReviewReply {
            findings: reply.findings,
            rechecks: reply.rechecks,
        },
        Reply::Single(finding) => ReviewReply {
            findings: vec![finding],
            rechecks: Vec::new(),
        },
    };
    reply.findings.retain(|finding| {
        let id = &finding.fingerprint;
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            && !finding.title.trim().is_empty()
    });
    reply.findings.truncate(32);
    reply.rechecks.truncate(32);
    for finding in &mut reply.findings {
        finding.title = bounded_redaction(&finding.title, 256);
        finding.detail = bounded_redaction(&finding.detail, 1600);
        match &mut finding.evidence {
            Evidence::Text(text) => *text = bounded_redaction(text, 1000),
            Evidence::Locations(locations) => {
                locations.truncate(16);
                for location in locations {
                    location.path = bounded_redaction(&location.path, 512);
                }
            }
        }
    }
    Some(reply)
}

pub fn bounded_redaction(text: &str, limit: usize) -> String {
    head(&redact::redact_str(text), limit).replace('\u{2014}', "-")
}

pub fn head(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDING: &str =
        r#"{"severity":"high","title":"T","detail":"D","evidence":"E","fingerprint":"id"}"#;

    #[test]
    fn extracts_fenced_bare_and_wrapped_findings() {
        for answer in [
            format!("Review\n```json\n[{FINDING}]\n```\nDone"),
            format!("Review: [{FINDING}] Done"),
            format!(r#"{{"findings":[{FINDING}]}}"#),
            FINDING.to_owned(),
        ] {
            let findings = parse(&answer).unwrap().findings;
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].fingerprint, "id");
        }
        assert!(parse("[]").unwrap().findings.is_empty());
        assert!(parse("No JSON here.").is_none());
    }
}
