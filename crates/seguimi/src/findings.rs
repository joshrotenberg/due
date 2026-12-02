use due_session::redact;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::state::{ReviewerStart, SessionKey};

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
    pub reviewer_provider: Option<due_core::Provider>,
    pub reviewer_selection: Option<crate::config::ReviewerSelection>,
    pub provenance: Option<serde_json::Value>,
    pub reviewer_start: Option<ReviewerStart>,
    pub resume_error: Option<String>,
    pub transcript_note: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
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
    created_at: Option<u64>,
    updated_at: Option<u64>,
    review: Option<Attribution>,
    range: Option<Range>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_session: Option<SessionKey>,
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
            created_at: Some(review.completed_at),
            updated_at: Some(review.completed_at),
            range: Some(range),
            review: Some(review.clone()),
            origin_session: None,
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

    pub fn preserve_origin(&mut self, session: &SessionKey) {
        self.origin_session.get_or_insert_with(|| session.clone());
    }

    pub fn is_from_current_target(&self, target: &SessionKey) -> bool {
        self.origin_session
            .as_ref()
            .is_none_or(|origin| origin == target)
    }

    pub fn document(&self, id: Id, session: &SessionKey) -> serde_json::Value {
        let finding = &self.finding;
        let session = self.origin_session.as_ref().unwrap_or(session);
        serde_json::json!({
            "id": id.to_string(), "follower": id.follower, "session": session,
            "severity": finding.severity, "title": finding.title, "detail": finding.detail,
            "evidence": finding.evidence, "fingerprint": finding.fingerprint, "status": self.status(),
            "created_at": self.created_at, "updated_at": self.updated_at, "review": self.review,
            "range": self.range, "notes": self.notes,
        })
    }

    pub fn push_line(&self, id: Id) -> String {
        let title = bounded_redaction(&self.finding.title, 4096);
        let title: String = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect();
        format!(
            "[seguimi] reviewer finding, verify before acting. {}: {title} ({})",
            self.finding.severity.label(),
            id.uri()
        )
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
    pub skipped: usize,
}

fn has_findings(value: &serde_json::Value) -> bool {
    value
        .get("findings")
        .is_some_and(serde_json::Value::is_array)
}

fn parseable(value: &serde_json::Value) -> bool {
    has_findings(value) || value.is_array() || value.get("fingerprint").is_some()
}

pub fn parse(text: &str) -> Option<ReviewReply> {
    use serde_json::Value;

    let text = head(text, 64 * 1024);
    let fenced = text
        .split("```")
        .skip(1)
        .step_by(2)
        .filter_map(|body| {
            let body = body.trim();
            let body = body
                .strip_prefix("json")
                .or_else(|| body.strip_prefix("JSON"))
                .unwrap_or(body);
            serde_json::from_str(body.trim()).ok()
        })
        .find(parseable);

    let value = fenced.or_else(|| {
        let mut fallback = None;
        for (index, _) in text.match_indices(['[', '{']) {
            let Some(Ok(value)) = serde_json::Deserializer::from_str(&text[index..])
                .into_iter::<Value>()
                .next()
            else {
                continue;
            };
            if has_findings(&value) {
                return Some(value);
            }
            if fallback.is_none() && parseable(&value) {
                fallback = Some(value);
            }
        }
        fallback
    })?;

    let mut reply = ReviewReply::default();
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut object) if object.get("findings").is_some_and(Value::is_array) => {
            if let Some(Value::Array(rechecks)) = object.remove("rechecks") {
                reply.rechecks = rechecks
                    .into_iter()
                    .filter_map(|value| serde_json::from_value(value).ok())
                    .take(32)
                    .collect();
            }
            let Some(Value::Array(findings)) = object.remove("findings") else {
                unreachable!()
            };
            findings
        }
        single => vec![single],
    };
    for item in items {
        match parse_finding(item) {
            Some(finding) if reply.findings.len() < 32 => reply.findings.push(finding),
            Some(_) => {}
            None => reply.skipped += 1,
        }
    }
    Some(reply)
}

fn parse_finding(mut value: serde_json::Value) -> Option<Finding> {
    use serde_json::Value;

    let object = value.as_object_mut()?;
    let severity = object.get("severity")?.as_str()?.to_ascii_lowercase();
    let severity = match severity.as_str() {
        "medium" => Severity::Medium,
        "high" => Severity::High,
        "critical" => Severity::Critical,
        _ => Severity::Low,
    };
    object.insert("severity".into(), Value::String(severity.label().into()));
    // A finding is kept whenever it has a title. Reviewers vary the shape of
    // the other fields, so normalize them instead of dropping the item.
    let title = object.get("title")?.as_str()?.trim().to_owned();
    if title.is_empty() {
        return None;
    }
    let evidence = normalize_evidence(object.remove("evidence"));
    object.insert("evidence".into(), evidence);
    if !object.get("detail").is_some_and(Value::is_string) {
        let detail = match object.remove("detail") {
            None | Some(Value::Null) => String::new(),
            Some(other) => other.to_string(),
        };
        object.insert("detail".into(), Value::String(detail));
    }
    let fingerprint = normalize_fingerprint(object.get("fingerprint"), &title);
    object.insert("fingerprint".into(), Value::String(fingerprint));
    let mut finding: Finding = serde_json::from_value(value).ok()?;
    finding.title = bounded_redaction(&finding.title, 1024)
        .chars()
        .take(200)
        .collect();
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
    Some(finding)
}

/// Keep a list made only of locations as locations. Anything else becomes
/// text, one entry per line, so a mixed list never costs the finding.
fn normalize_evidence(evidence: Option<serde_json::Value>) -> serde_json::Value {
    use serde_json::Value;

    fn location(entry: &Value) -> Option<Value> {
        let object = entry.as_object()?;
        let path = object.get("path")?.as_str()?;
        let line = match object.get("line") {
            Some(Value::Number(line)) => line.as_u64(),
            Some(Value::String(line)) => line.trim().parse().ok(),
            _ => None,
        };
        let mut location = serde_json::Map::new();
        location.insert("path".into(), Value::String(path.to_owned()));
        if let Some(line) = line {
            location.insert("line".into(), Value::from(line));
        }
        Some(Value::Object(location))
    }

    fn line(entry: &Value) -> String {
        match (location(entry), entry) {
            (Some(location), _) => match location.get("line") {
                Some(line) => format!("{}:{line}", location["path"].as_str().unwrap_or_default()),
                None => location["path"].as_str().unwrap_or_default().to_owned(),
            },
            (None, Value::String(text)) => text.clone(),
            (None, other) => other.to_string(),
        }
    }

    match evidence {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(Value::String(text)) => Value::String(text),
        Some(Value::Array(entries)) => {
            let locations: Vec<Value> = entries.iter().filter_map(location).collect();
            if locations.len() == entries.len() {
                Value::Array(locations)
            } else {
                Value::String(entries.iter().map(line).collect::<Vec<_>>().join("\n"))
            }
        }
        Some(other) => Value::String(line(&other)),
    }
}

/// A usable fingerprint: the reviewer's, with other characters replaced, or
/// one derived from the title when it gave none.
fn normalize_fingerprint(fingerprint: Option<&serde_json::Value>, title: &str) -> String {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte);
    let clean: String = fingerprint
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .trim()
        .bytes()
        .map(|byte| if allowed(byte) { byte as char } else { '-' })
        .take(128)
        .collect();
    if clean.bytes().any(|byte| byte.is_ascii_alphanumeric()) {
        return clean;
    }
    // FNV-1a over the title keeps the fallback stable across reviews.
    let hash = title.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("title-{hash:016x}")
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

    #[test]
    fn keeps_findings_whose_fields_have_other_shapes() {
        // The shape a live reviewer returned: locations and a text note in one list.
        let mixed = r#"[{"severity":"low","title":"Empty input","detail":"D",
            "evidence":[{"path":"src/a.clj","line":171},{"path":"test/a.clj","line":"97"},
                "Reproduced: (decompress (byte-array 0)) => empty"],
            "fingerprint":"empty-input"}]"#;
        let findings = parse(mixed).unwrap().findings;
        assert_eq!(findings.len(), 1);
        let Evidence::Text(text) = &findings[0].evidence else {
            panic!("mixed evidence becomes text");
        };
        assert_eq!(
            text,
            "src/a.clj:171\ntest/a.clj:97\nReproduced: (decompress (byte-array 0)) => empty"
        );

        let locations = r#"[{"severity":"high","title":"T","detail":"D",
            "evidence":[{"path":"a.rs","line":"12"},{"path":"b.rs"}],"fingerprint":"id"}]"#;
        let findings = parse(locations).unwrap().findings;
        assert!(matches!(&findings[0].evidence, Evidence::Locations(list) if list.len() == 2));

        // No detail, an object as evidence, and a fingerprint with other characters.
        let loose = r#"[{"severity":"medium","title":"Loose fields",
            "evidence":{"path":"c.rs","line":3},"fingerprint":"src/c.rs: loose fields"}]"#;
        let findings = parse(loose).unwrap().findings;
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].detail, "");
        assert_eq!(findings[0].fingerprint, "src-c.rs:-loose-fields");
        assert!(matches!(&findings[0].evidence, Evidence::Text(text) if text == "c.rs:3"));

        // A missing fingerprint is derived from the title and is stable.
        let derived = |title: &str| {
            let reply = format!(r#"[{{"severity":"low","title":"{title}"}}]"#);
            parse(&reply).unwrap().findings.remove(0).fingerprint
        };
        assert_eq!(derived("Same title"), derived("Same title"));
        assert_ne!(derived("Same title"), derived("Other title"));
        assert!(derived("Same title").starts_with("title-"));

        // A finding still needs a title.
        assert!(
            parse(r#"[{"severity":"low","title":" ","fingerprint":"x"}]"#)
                .is_none_or(|reply| reply.findings.is_empty())
        );
    }
}
