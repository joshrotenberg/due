use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use due_core::Provider;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    Result,
    config::{ReviewerPlan, Settings},
    findings::{
        Attribution, Finding, Id, Range, Record, ReviewReply, Status, Verdict, bounded_redaction,
    },
    process::Identity,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct SessionKey {
    pub provider: Provider,
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Target {
    #[serde(flatten)]
    pub key: SessionKey,
    pub transcript_path: PathBuf,
    pub cwd: Option<PathBuf>,
}

impl Target {
    pub fn file(&self) -> due_session::SessionFile {
        let provider = match self.key.provider {
            Provider::Claude => due_session::Provider::Claude,
            Provider::Codex => due_session::Provider::Codex,
        };
        due_session::SessionFile::with_identity(provider, &self.key.id, &self.transcript_path)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    Session(SessionKey),
    Process(Identity),
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Definition {
    pub id: Uuid,
    pub owner: Option<Owner>,
    pub target: Target,
    pub settings: Settings,
    pub reviewer: ReviewerPlan,
    pub paused: bool,
    pub last_review: Option<Review>,
    pub error: Option<String>,
    pub cursor: usize,
    pub findings: Vec<Record>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_log: Option<Vec<usize>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Review {
    pub at: u64,
    pub id: Option<Uuid>,
    pub completed_at: Option<u64>,
    pub reason: String,
    pub reviewer_session: Option<String>,
    pub provenance: Option<Value>,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct PendingRecheck {
    id: String,
    title: String,
    #[serde(skip)]
    token: Uuid,
}

impl Definition {
    pub fn finding_id(&self, index: usize) -> Id {
        Id {
            follower: self.id,
            index,
        }
    }

    pub fn update_count(&self) -> usize {
        self.update_log
            .as_ref()
            .map_or(self.findings.len(), Vec::len)
    }

    pub fn update_index(&self, offset: usize) -> usize {
        self.update_log.as_ref().map_or(offset, |log| log[offset])
    }

    pub fn record_reopen(&mut self, index: usize) {
        self.update_log
            .get_or_insert_with(|| (0..self.findings.len()).collect())
            .push(index);
    }

    pub fn pending_rechecks(&self) -> Vec<PendingRecheck> {
        self.findings
            .iter()
            .enumerate()
            .filter_map(|(index, record)| {
                Some(PendingRecheck {
                    id: self.finding_id(index).to_string(),
                    title: record.finding.title.clone(),
                    token: record.pending_recheck?,
                })
            })
            .take(32)
            .collect()
    }

    pub fn apply_review(
        &mut self,
        requested: &[PendingRecheck],
        reply: ReviewReply,
        review: &Attribution,
        range: Range,
    ) {
        for result in reply.rechecks {
            let Some(request) = requested.iter().find(|request| request.id == result.id) else {
                continue;
            };
            let Ok(id) = result.id.parse::<Id>() else {
                continue;
            };
            let Some(record) = self.findings.get_mut(id.index) else {
                continue;
            };
            // A resolution created while the review ran belongs to a later review.
            if record.pending_recheck != Some(request.token) {
                continue;
            }
            record.pending_recheck = None;
            if matches!(result.verdict, Verdict::StillOpen) {
                record.set_status(Status::New, review.completed_at);
                let detail = result
                    .detail
                    .as_deref()
                    .map(|detail| bounded_redaction(detail, 1600));
                let mut note = format!("Recheck {} reported this finding still open.", review.id);
                if let Some(detail) = detail.filter(|detail| !detail.trim().is_empty()) {
                    note.push(' ');
                    note.push_str(&detail);
                }
                record.add_note(note, review.completed_at);
                self.record_reopen(id.index);
            }
        }
        self.add(reply.findings, review, range);
    }

    fn add(&mut self, findings: Vec<Finding>, review: &Attribution, range: Range) {
        let mut known: std::collections::HashSet<_> = self
            .findings
            .iter()
            .map(|record| record.finding.fingerprint.clone())
            .collect();
        for finding in findings {
            if known.insert(finding.fingerprint.clone()) {
                if let Some(log) = &mut self.update_log {
                    log.push(self.findings.len());
                }
                self.findings.push(Record::new(finding, review, range));
            }
        }
    }
}

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    changed: Arc<Notify>,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            changed: Arc::new(Notify::new()),
        }
    }

    pub async fn changed(&self) {
        self.changed.notified().await;
    }

    fn host_path(&self, identity: Identity) -> PathBuf {
        self.root
            .join("hosts")
            .join(format!("{}-{}.json", identity.pid, identity.start))
    }

    pub fn register(&self, identity: Identity, target: &Target) -> Result<()> {
        let path = self.host_path(identity);
        fs::create_dir_all(path.parent().unwrap())?;
        if let Some(_lock) = lock(&path, false)? {
            write(&path, target)?;
        }
        Ok(())
    }

    pub fn registered(&self, identity: Identity) -> Result<Option<Target>> {
        read(&self.host_path(identity))
    }

    pub fn unregister(&self, identity: Identity, key: &SessionKey) -> Result<()> {
        let path = self.host_path(identity);
        if !path.is_file() {
            return Ok(());
        }
        if let Some(_lock) = lock(&path, false)?
            && read::<Target>(&path)?.is_some_and(|target| target.key == *key)
        {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn followers(&self) -> PathBuf {
        self.root.join("followers")
    }

    fn path(&self, id: Uuid) -> PathBuf {
        self.followers().join(format!("{id}.json"))
    }

    pub fn create(&self, definition: &Definition) -> Result<()> {
        fs::create_dir_all(self.followers())?;
        write(&self.path(definition.id), definition)
    }

    pub fn get(&self, id: Uuid) -> Result<Option<Definition>> {
        read(&self.path(id))
    }

    pub fn ids(&self) -> Result<Vec<Uuid>> {
        let entries = match fs::read_dir(self.followers()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut ids: Vec<_> = entries
            .filter_map(std::result::Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name();
                Uuid::parse_str(name.to_str()?.strip_suffix(".json")?).ok()
            })
            .collect();
        ids.sort_unstable();
        Ok(ids)
    }

    pub fn update<T>(
        &self,
        id: Uuid,
        blocking: bool,
        change: impl FnOnce(&mut Definition) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let path = self.path(id);
        let Some(_lock) = lock(&path, blocking)? else {
            return Ok(None);
        };
        let Some(mut definition) = read(&path)? else {
            return Ok(None);
        };
        let result = change(&mut definition)?;
        if result.is_some() {
            write(&path, &definition)?;
            self.changed.notify_one();
        }
        Ok(result)
    }

    pub fn remove(&self, id: Uuid) -> Result<()> {
        let path = self.path(id);
        let _lock = lock(&path, true)?;
        fs::remove_file(path)?;
        Ok(())
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match File::open(path) {
        Ok(file) => Ok(Some(serde_json::from_reader(BufReader::new(file))?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn lock(path: &Path, blocking: bool) -> io::Result<Option<File>> {
    // Keep the sidecar inode stable across replacement and deletion.
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    if blocking {
        file.lock()?;
    } else {
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(Some(file))
}

fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().unwrap())?;
    {
        let mut writer = io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition() -> Definition {
        Definition {
            id: Uuid::new_v4(),
            owner: None,
            target: Target {
                key: SessionKey {
                    provider: Provider::Claude,
                    id: "a".into(),
                },
                transcript_path: "a.jsonl".into(),
                cwd: None,
            },
            settings: Settings::default(),
            reviewer: crate::config::Config::default()
                .reviewer(&Settings::default(), Provider::Claude)
                .unwrap()
                .0,
            paused: false,
            last_review: None,
            error: None,
            cursor: 0,
            findings: Vec::new(),
            update_log: None,
        }
    }

    fn finding(title: &str) -> Finding {
        Finding {
            severity: crate::findings::Severity::High,
            title: title.into(),
            detail: String::new(),
            evidence: crate::findings::Evidence::Text(String::new()),
            fingerprint: "same".into(),
        }
    }

    fn attribution() -> Attribution {
        Attribution {
            id: Uuid::new_v4(),
            completed_at: 1000,
            provenance: None,
        }
    }

    const RANGE: Range = Range {
        start_byte: 0,
        end_byte: 10,
    };

    #[test]
    fn dedupes_current_and_previous_findings_by_fingerprint() {
        let mut definition = definition();
        let review = attribution();
        definition.add(
            vec![finding("original"), finding("duplicate")],
            &review,
            RANGE,
        );
        definition.add(vec![finding("duplicate again")], &review, RANGE);
        assert_eq!(definition.findings.len(), 1);
        assert_eq!(definition.findings[0].finding.title, "original");
    }
    #[test]
    fn stale_recheck_does_not_overwrite_a_new_resolution() {
        use crate::findings::RecheckResult;
        let mut definition = definition();
        let review = attribution();
        definition.add(vec![finding("original")], &review, RANGE);
        definition.findings[0].set_status(Status::Resolved, 2000);
        let first_resolution = definition.pending_rechecks();
        definition.findings[0].set_status(Status::New, 2100);
        definition.findings[0].set_status(Status::Resolved, 2200);
        let current_resolution = definition.pending_rechecks();
        let id = definition.finding_id(0).to_string();
        let reply = |verdict| ReviewReply {
            findings: Vec::new(),
            rechecks: vec![RecheckResult {
                id: id.clone(),
                verdict,
                detail: None,
            }],
        };

        definition.apply_review(&first_resolution, reply(Verdict::StillOpen), &review, RANGE);
        assert_eq!(definition.findings[0].status(), Status::Resolved);
        assert_eq!(definition.pending_rechecks().len(), 1);
        assert_eq!(definition.update_count(), 1);
        definition.apply_review(
            &current_resolution,
            reply(Verdict::Confirmed),
            &review,
            RANGE,
        );
        assert_eq!(definition.findings[0].status(), Status::Resolved);
        assert!(definition.pending_rechecks().is_empty());
    }
}
