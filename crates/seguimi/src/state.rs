use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use due_core::Provider;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::{
    Result,
    config::{ReviewerPlan, Settings},
    findings::{Finding, Record},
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
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Review {
    pub at: u64,
    pub reason: String,
    pub reviewer_session: Option<String>,
    pub provenance: Option<Value>,
    pub error: Option<String>,
}

impl Definition {
    pub fn add(&mut self, findings: Vec<Finding>) {
        let mut known: std::collections::HashSet<_> = self
            .findings
            .iter()
            .map(|record| record.finding.fingerprint.clone())
            .collect();
        self.findings
            .extend(findings.into_iter().filter_map(|finding| {
                known
                    .insert(finding.fingerprint.clone())
                    .then(|| Record::new(finding))
            }));
    }
}

#[derive(Clone)]
pub struct Store(PathBuf);

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self(root)
    }

    fn host_path(&self, identity: Identity) -> PathBuf {
        self.0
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
        self.0.join("followers")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupes_current_and_previous_findings_by_fingerprint() {
        let mut definition = Definition {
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
        };
        let finding = |title: &str| Finding {
            severity: crate::findings::Severity::High,
            title: title.into(),
            detail: String::new(),
            evidence: String::new(),
            fingerprint: "same".into(),
        };
        definition.add(vec![finding("original"), finding("duplicate")]);
        definition.add(vec![finding("duplicate again")]);
        assert_eq!(definition.findings.len(), 1);
        assert_eq!(definition.findings[0].finding.title, "original");
    }
}
