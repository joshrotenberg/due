use due_session::redact;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
    pub evidence: String,
    pub fingerprint: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    #[default]
    Open,
    Acknowledged,
    Dismissed,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Record {
    #[serde(flatten)]
    pub finding: Finding,
    pub disposition: Disposition,
    pub delivered: bool,
    pub offered: bool,
    pub blocked: bool,
}

impl Record {
    pub fn new(finding: Finding) -> Self {
        Self {
            finding,
            disposition: Disposition::Open,
            delivered: false,
            offered: false,
            blocked: false,
        }
    }

    pub fn open(&self) -> bool {
        self.disposition == Disposition::Open
    }

    pub fn note(&self) -> String {
        let finding = &self.finding;
        format!(
            "[seguimi] {}: {}\n{}\nEvidence: {}",
            finding.severity.label(),
            finding.title,
            finding.detail,
            finding.evidence
        )
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reply {
    List(Vec<Finding>),
    Object { findings: Vec<Finding> },
    Single(Finding),
}

pub fn parse(text: &str) -> Option<Vec<Finding>> {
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
    let findings = match reply {
        Reply::List(findings) | Reply::Object { findings } => findings,
        Reply::Single(finding) => vec![finding],
    };
    Some(
        findings
            .into_iter()
            .filter(|finding| {
                let id = &finding.fingerprint;
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
                    && !finding.title.trim().is_empty()
            })
            .take(32)
            .map(|mut finding| {
                finding.title = bounded_redaction(&finding.title, 256);
                finding.detail = bounded_redaction(&finding.detail, 1600);
                finding.evidence = bounded_redaction(&finding.evidence, 1000);
                finding
            })
            .collect(),
    )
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
            let findings = parse(&answer).unwrap();
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].fingerprint, "id");
        }
        assert!(parse("[]").unwrap().is_empty());
        assert!(parse("No JSON here.").is_none());
    }
}
