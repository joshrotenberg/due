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
    Disputed,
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
    #[serde(default)]
    pub reopens: u32,
    #[serde(default)]
    disputed_notified: bool,
    #[serde(default)]
    recheck_suspended: bool,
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
            reopens: 0,
            disputed_notified: false,
            recheck_suspended: false,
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
        let previous = self.status();
        if previous == status {
            return;
        }
        self.status = Some(status);
        self.disposition = None;
        self.delivered = None;
        self.updated_at = Some(at);
        self.recheck_suspended |= previous == Status::Disputed || status == Status::Disputed;
        self.pending_recheck =
            (status == Status::Resolved && !self.recheck_suspended).then(Uuid::new_v4);
        if status == Status::Disputed {
            self.disputed_notified = false;
        }
        if status == Status::New {
            self.offered = false;
        }
    }

    pub fn reopen(&mut self, at: u64) {
        self.reopens = 0;
        self.set_status(Status::New, at);
        self.recheck_suspended = false;
        self.updated_at = Some(at);
    }

    pub fn recheck_still_open(&mut self, limit: u32, at: u64) {
        if limit > 0 && self.reopens >= limit {
            self.set_status(Status::Disputed, at);
        } else {
            self.reopens = self.reopens.saturating_add(1);
            self.set_status(Status::New, at);
        }
    }

    pub fn pending_dispute(&self) -> bool {
        self.status() == Status::Disputed && !self.disputed_notified
    }

    pub fn notify_dispute(&mut self, at: u64) {
        self.disputed_notified = true;
        self.updated_at = Some(at);
    }

    pub fn add_note(&mut self, text: String, at: u64) {
        self.notes.push(Note {
            text,
            created_at: at,
        });
        self.updated_at = Some(at);
    }

    pub fn created_at(&self) -> Option<u64> {
        self.created_at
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
            "range": self.range, "notes": self.notes, "reopens": self.reopens,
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
        let mut line = format!(
            "[seguimi] reviewer finding, verify before acting. {}: {title} ({})",
            self.finding.severity.label(),
            id.uri()
        );
        if self.status() == Status::Disputed {
            line.push_str(&format!(
                " reopened {} times, ask the user before another fix",
                self.reopens
            ));
        }
        line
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
    pub warnings: Vec<String>,
}

fn has_findings(value: &serde_json::Value) -> bool {
    value
        .get("findings")
        .is_some_and(serde_json::Value::is_array)
}

fn parseable(value: &serde_json::Value) -> bool {
    has_findings(value)
        || value
            .as_array()
            .is_some_and(|items| items.is_empty() || items.iter().any(serde_json::Value::is_object))
        || value.get("title").is_some()
        || value.get("fingerprint").is_some()
}

pub fn parse(text: &str) -> Option<ReviewReply> {
    use serde_json::Value;

    let mut start = text.len().saturating_sub(64 * 1024);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let text = &text[start..];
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
        .filter(parseable)
        .last();

    let value = fenced.or_else(|| {
        let mut last = None;
        let mut consumed = 0;
        for (index, _) in text.match_indices(['[', '{']) {
            if index < consumed {
                continue;
            }
            let mut json = serde_json::Deserializer::from_str(&text[index..]).into_iter::<Value>();
            let Some(Ok(value)) = json.next() else {
                continue;
            };
            // A finding nested in a valid array or wrapped result does not
            // count as a separate answer.
            consumed = index + json.byte_offset();
            if parseable(&value) {
                last = Some(value);
            }
        }
        last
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
    for (index, item) in items.into_iter().enumerate() {
        match parse_finding(&item) {
            Ok(finding) if reply.findings.len() < 32 => reply.findings.push(finding),
            Ok(_) => {}
            Err(field) => {
                reply.skipped += 1;
                if reply.warnings.len() < 32 {
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|title| !title.is_empty());
                    let label = title.map_or_else(
                        || format!("Finding item {}", index + 1),
                        |title| format!("Finding {:?}", bounded_redaction(title, 200)),
                    );
                    reply
                        .warnings
                        .push(format!("{label}: unreadable {field} field."));
                }
            }
        }
    }
    Some(reply)
}

fn parse_finding(value: &serde_json::Value) -> Result<Finding, &'static str> {
    use serde_json::Value;

    let object = value.as_object().ok_or("item")?;
    let severity = object
        .get("severity")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let severity = match severity.to_ascii_lowercase().as_str() {
        "medium" => Severity::Medium,
        "high" => Severity::High,
        "critical" => Severity::Critical,
        _ => Severity::Low,
    };
    // Preserve irregular fields by normalizing them rather than losing the finding.
    let title = object
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .ok_or("title")?;
    let mut evidence: Evidence =
        serde_json::from_value(normalize_evidence(object.get("evidence").cloned()))
            .map_err(|_| "evidence")?;
    let detail = match object.get("detail") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => bounded_redaction(text, 1600),
        Some(other) => bounded_redaction(&other.to_string(), 1600),
    };
    match &mut evidence {
        Evidence::Text(text) => *text = bounded_redaction(text, 1000),
        Evidence::Locations(locations) => {
            locations.truncate(16);
            for location in locations {
                location.path = bounded_redaction(&location.path, 512);
            }
        }
    }
    Ok(Finding {
        severity,
        title: bounded_redaction(title, 1024).chars().take(200).collect(),
        detail,
        evidence,
        fingerprint: normalize_fingerprint(object.get("fingerprint"), title),
    })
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
    fn hash(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }

    let Some(original) = fingerprint
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.trim().is_empty())
    else {
        return format!("title-{:016x}", hash(title));
    };
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte);
    let clean: String = original
        .trim()
        .bytes()
        .map(|byte| if allowed(byte) { byte as char } else { '-' })
        .take(128)
        .collect();
    if clean == original {
        return clean;
    }
    let suffix = format!("-{:016x}", hash(original));
    format!("{}{suffix}", head(&clean, 128 - suffix.len()))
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
    fn prefers_the_last_answer_without_selecting_objects_inside_it() {
        let last = r#"{"findings":[{"title":"One"},{"title":"Two"}],"rechecks":[{"id":"b","verdict":"confirmed"}]}"#;
        let text = format!(r#"Example: [{FINDING}]. Answer: {last}"#);
        let reply = parse(&text).unwrap();
        assert_eq!(reply.findings.len(), 2);
        assert_eq!(reply.findings[1].title, "Two");
        assert_eq!(reply.rechecks[0].id, "b");

        let fenced = format!("```json\n{FINDING}\n```\n```json\n{last}\n```\n{FINDING}");
        assert_eq!(parse(&fenced).unwrap().findings[1].title, "Two");
        assert!(
            parse(&format!("{FINDING}\n[]"))
                .unwrap()
                .findings
                .is_empty()
        );
    }

    #[test]
    fn keeps_fingerprintless_findings_and_names_rejected_fields() {
        for text in [r#"{"title":"Bare"}"#, r#"{"title":"Bare","severity":42}"#] {
            let finding = parse(text).unwrap().findings.remove(0);
            assert_eq!(finding.severity, Severity::Low);
            assert!(finding.fingerprint.starts_with("title-"));
        }
        let reply =
            parse(r#"[null,{"title":false,"severity":"high"},{"title":"Kept","severity":{}}]"#)
                .unwrap();
        assert_eq!(reply.findings.len(), 1);
        assert_eq!(reply.findings[0].severity, Severity::Low);
        assert_eq!(
            reply.warnings,
            [
                "Finding item 1: unreadable item field.",
                "Finding item 2: unreadable title field.",
            ]
        );
    }

    #[test]
    fn fingerprints_keep_distinct_originals_after_cleanup_or_truncation() {
        let normal = |key: &str| normalize_fingerprint(Some(&serde_json::json!(key)), "Title");
        assert_eq!(normal("a-b"), "a-b");
        assert_ne!(normal("a/b"), normal("a b"));
        assert_ne!(normal("a/b"), normal("a-b"));
        let prefix = "a".repeat(128);
        let first = normal(&format!("{prefix}x"));
        let second = normal(&format!("{prefix}y"));
        assert_ne!(first, second);
        assert_eq!(first.len(), 128);
        assert_eq!(first, normal(&format!("{prefix}x")));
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
        assert!(
            findings[0]
                .fingerprint
                .starts_with("src-c.rs:-loose-fields-")
        );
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
