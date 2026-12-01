//! Manage the single Codex SessionStart group owned by a Due installation.

use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Result, codex_file, json_bytes, resolved};

const EVENT: &str = "SessionStart";

pub(super) fn session_start(binary: &Path, provider: &str) -> Value {
    let quoted = binary
        .to_str()
        .expect("validated executable path")
        .replace('\'', "'\"'\"'");
    json!({"hooks": [{
        "type": "command",
        "command": format!("'{quoted}' recall hook session-start --provider {provider} || true"),
        "timeout": 5
    }]})
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Created {
    File,
    Hooks,
    SessionStart,
    Nothing,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(super) struct HookRecord {
    path: PathBuf,
    pub(super) entry: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cli_version: Option<String>,
    created: Created,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_evidence: Option<FileEvidence>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct FileEvidence {
    sha256: [u8; 32],
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<FileIdentity>,
    // A filesystem can recycle an inode after the original file is unlinked.
    #[serde(skip_serializing_if = "Option::is_none")]
    birth_time: Option<std::time::Duration>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct FileIdentity {
    index: u64,
}

#[derive(PartialEq)]
struct FileState {
    evidence: FileEvidence,
    // Device numbers can change between mounts. Compare them only within this operation.
    device: Option<u64>,
}

impl FileState {
    fn new(_file: &fs::File, info: &fs::Metadata, bytes: &[u8]) -> Self {
        #[cfg(unix)]
        let location = {
            use std::os::unix::fs::MetadataExt;
            Some((info.dev(), info.ino()))
        };
        #[cfg(windows)]
        let location = winapi_util::file::information(_file)
            .ok()
            .map(|info| (info.volume_serial_number(), info.file_index()));
        #[cfg(not(any(unix, windows)))]
        let location: Option<(u64, u64)> = None;
        Self {
            device: location.map(|(device, _)| device),
            evidence: FileEvidence {
                sha256: Sha256::digest(bytes).into(),
                identity: location.map(|(_, index)| FileIdentity { index }),
                birth_time: info
                    .created()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()),
            },
        }
    }
}

/// A planned edit of the Codex user hooks file.
#[derive(Clone, Serialize)]
pub struct HookChange {
    /// User hooks file under CODEX_HOME.
    pub path: PathBuf,
    /// Create, update, or delete the file itself.
    pub action: &'static str,
    /// Exact SessionStart group to remove, if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove: Option<Value>,
    /// SessionStart group to add, if absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add: Option<Value>,
}

pub(super) struct HookPlan {
    pub record: Option<HookRecord>,
    pub change: Option<HookChange>,
    pub unmanaged: Option<PathBuf>,
    path: Option<PathBuf>,
    before: Option<HookFile>,
    after: Option<Vec<u8>>,
    applied: Option<FileState>,
    original: Option<tempfile::TempPath>,
}

struct HookFile {
    bytes: Vec<u8>,
    state: FileState,
    permissions: fs::Permissions,
    multiple_links: bool,
}

pub(super) enum HookStatus {
    Absent,
    Managed,
    Unmanaged,
}

fn read(path: &Path) -> Result<Option<HookFile>> {
    let error_at_path = |error| format!("{}: {error}", path.display());
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => {}
        Ok(_) => return Err(format!("not a regular file: {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error_at_path(error)),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(error_at_path)?;
    let info = file.metadata().map_err(error_at_path)?;
    if !info.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    #[cfg(unix)]
    let multiple_links = {
        use std::os::unix::fs::MetadataExt;
        info.nlink() > 1
    };
    #[cfg(not(unix))]
    let multiple_links = false;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(error_at_path)?;
    Ok(Some(HookFile {
        state: FileState::new(&file, &info, &bytes),
        bytes,
        permissions: info.permissions(),
        multiple_links,
    }))
}

fn check_links(path: &Path, file: Option<&HookFile>) -> Result<()> {
    if file.is_some_and(|file| file.multiple_links) {
        return Err(format!(
            "refusing to replace hard-linked hooks file {}",
            path.display()
        ));
    }
    Ok(())
}

fn sync_parent(parent: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

fn write(
    path: &Path,
    bytes: &[u8],
    permissions: Option<fs::Permissions>,
    create: bool,
) -> io::Result<FileState> {
    let parent = path.parent().expect("hooks file has a parent");
    let builder = tempfile::Builder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::PermissionsExt;
        let mut builder = builder;
        if permissions.is_none() {
            builder.permissions(fs::Permissions::from_mode(0o666));
        }
        builder
    };
    let mut file = builder.tempfile_in(parent)?;
    file.write_all(bytes)?;
    if let Some(permissions) = permissions {
        file.as_file().set_permissions(permissions)?;
    }
    file.as_file().sync_all()?;
    let installed = if create {
        file.persist_noclobber(path)?
    } else {
        file.persist(path)?
    };
    sync_parent(parent)?;
    Ok(FileState::new(&installed, &installed.metadata()?, bytes))
}

fn groups(document: &Value) -> Option<&Vec<Value>> {
    document["hooks"][EVENT].as_array()
}

fn parse(path: &Path, bytes: Option<&[u8]>) -> Result<(Value, Created)> {
    let Some(bytes) = bytes else {
        return Ok((json!({}), Created::File));
    };
    let document: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("{}: invalid JSON: {error}", path.display()))?;
    let shape = || {
        format!(
            "{}: expected a hooks object with SessionStart hook groups",
            path.display()
        )
    };
    let root = document.as_object().ok_or_else(shape)?;
    let created = match root.get("hooks") {
        None => Created::Hooks,
        Some(hooks) => match hooks.as_object().ok_or_else(shape)?.get(EVENT) {
            None => Created::SessionStart,
            Some(entries) => {
                if !entries.as_array().is_some_and(|entries| {
                    entries.iter().all(|group| {
                        group["hooks"]
                            .as_array()
                            .is_some_and(|hooks| hooks.iter().all(Value::is_object))
                    })
                }) {
                    return Err(shape());
                }
                Created::Nothing
            }
        },
    };
    Ok((document, created))
}

impl HookRecord {
    fn owns_file(&self, file: &HookFile) -> bool {
        match &self.file_evidence {
            Some(evidence) => evidence == &file.state.evidence,
            None => file.bytes == json_bytes(&json!({"hooks": {EVENT: [&self.entry]}})),
        }
    }

    fn check_path(&self, path: &Path) -> Result<()> {
        if path != self.path {
            return Err(format!(
                "the managed Codex hook is recorded at {}, but the current CODEX_HOME uses {}. Use the previous CODEX_HOME to manage that hook",
                self.path.display(),
                path.display()
            ));
        }
        Ok(())
    }
}

pub(super) fn inspect(record: Option<&HookRecord>, binary: Option<&Path>) -> Result<HookStatus> {
    let path = codex_file("hooks.json")?;
    if let Some(record) = record {
        record.check_path(&path)?;
    }
    let file = read(&path)?;
    let (document, _) = parse(&path, file.as_ref().map(|file| file.bytes.as_slice()))?;
    let Some(groups) = groups(&document) else {
        return Ok(HookStatus::Absent);
    };
    if record.is_some_and(|record| groups.contains(&record.entry)) {
        Ok(HookStatus::Managed)
    } else if binary.is_some_and(|binary| groups.contains(&session_start(binary, "codex"))) {
        Ok(HookStatus::Unmanaged)
    } else {
        Ok(HookStatus::Absent)
    }
}

impl HookPlan {
    pub fn prepare(
        root: &Path,
        previous: Option<&HookRecord>,
        desired: Option<Value>,
    ) -> Result<Self> {
        if previous.is_none() && desired.is_none() {
            return Ok(Self {
                record: None,
                change: None,
                unmanaged: None,
                path: None,
                before: None,
                after: None,
                applied: None,
                original: None,
            });
        }
        Self::prepare_at(root, previous, desired, codex_file("hooks.json")?)
    }

    pub(super) fn prepare_at(
        root: &Path,
        previous: Option<&HookRecord>,
        desired: Option<Value>,
        path: PathBuf,
    ) -> Result<Self> {
        if path.starts_with(resolved(root)) {
            return Err("Codex hooks.json must be outside the managed package".into());
        }
        if let Some(previous) = previous {
            previous.check_path(&path)?;
        }
        if desired.is_some() && !path.parent().is_some_and(Path::is_dir) {
            return Err(format!(
                "Codex home directory must exist to install --hook: {}",
                path.parent().expect("hooks file has a parent").display()
            ));
        }
        let before = read(&path)?;
        let (mut document, created) =
            parse(&path, before.as_ref().map(|file| file.bytes.as_slice()))?;
        let contains = |entry| groups(&document).is_some_and(|groups| groups.contains(entry));
        let remove = previous
            .filter(|record| Some(&record.entry) != desired.as_ref() && contains(&record.entry))
            .map(|record| record.entry.clone());
        let add = desired.as_ref().filter(|entry| !contains(entry)).cloned();
        let unmanaged = desired.as_ref().is_some_and(|entry| {
            contains(entry) && !previous.is_some_and(|record| &record.entry == entry)
        });
        // For a replacement, claim only the structure this install adds.
        let created = if let (Some(record), Some(file)) = (previous, &before)
            && (record.created != Created::File || record.owns_file(file))
        {
            record.created
        } else {
            created
        };
        let mut plan = Self {
            record: None,
            change: None,
            unmanaged: unmanaged.then(|| path.clone()),
            path: Some(path.clone()),
            before,
            after: None,
            applied: None,
            original: None,
        };
        if remove.is_some() || add.is_some() {
            check_links(&path, plan.before.as_ref())?;
            let entries = &mut document["hooks"][EVENT];
            if entries.is_null() {
                *entries = json!([]);
            }
            let entries = entries.as_array_mut().expect("validated hook groups");
            if let Some(position) = remove
                .as_ref()
                .and_then(|entry| entries.iter().position(|group| group == entry))
            {
                entries.splice(position..=position, add.iter().cloned());
            } else {
                entries.extend(add.iter().cloned());
            }
            if entries.is_empty() && !matches!(created, Created::Nothing) {
                let hooks = document["hooks"].as_object_mut().expect("validated hooks");
                hooks.remove(EVENT);
                if hooks.is_empty() && matches!(created, Created::File | Created::Hooks) {
                    document
                        .as_object_mut()
                        .expect("validated root")
                        .remove("hooks");
                }
            }
            let delete = matches!(created, Created::File)
                && document.as_object().is_some_and(serde_json::Map::is_empty);
            let action = match (delete, &plan.before) {
                (true, _) => "delete",
                (false, None) => "create",
                (false, Some(_)) => "update",
            };
            plan.after = (!delete).then(|| json_bytes(&document));
            plan.change = Some(HookChange {
                path: path.clone(),
                action,
                remove,
                add,
            });
        }
        plan.record = desired.filter(|_| !unmanaged).map(|entry| HookRecord {
            path,
            entry,
            cli_version: None,
            created,
            file_evidence: None,
        });
        Ok(plan)
    }

    /// Retain the original file until the setup marker commits or restore is called.
    pub fn apply(&mut self) -> Result<()> {
        self.apply_inner(true)
    }

    pub fn apply_for_uninstall(&mut self) -> Result<()> {
        self.apply_inner(false)
    }

    fn apply_inner(&mut self, reversible: bool) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let current = checked_file(path, self.before.as_ref().map(|file| &file.state))?;
        self.applied = if self.change.is_none() {
            current.map(|file| file.state)
        } else {
            check_links(path, current.as_ref())?;
            let mut absent = current.is_none();
            if reversible && let Some(file) = &current {
                let (backup, moved) = backup_original(path)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                // A replacement between the check and the backup belongs to the user.
                if let Err(error) = checked_file(&backup, Some(&file.state)) {
                    if moved {
                        restore_original(backup, path, false)?;
                    }
                    return Err(error);
                }
                self.original = Some(backup);
                absent = moved;
            }
            let parent = path.parent().expect("hooks file has a parent");
            let result = match &self.after {
                Some(bytes) => {
                    write(path, bytes, current.map(|file| file.permissions), absent).map(Some)
                }
                None if absent => sync_parent(parent).map(|()| None),
                None => fs::remove_file(path)
                    .and_then(|()| sync_parent(parent))
                    .map(|()| None),
            };
            result.map_err(|error| {
                let error = format!("{}: {error}", path.display());
                if let Some(backup) = self.original.take()
                    && let Err(restore) = recover_failed_edit(path, backup, self.before.as_ref())
                {
                    return format!("{error}; {restore}");
                }
                error
            })?
        };
        if let Some(record) = &mut self.record
            && record.created == Created::File
        {
            record.file_evidence = self.applied.as_ref().map(|state| state.evidence.clone());
        }
        Ok(())
    }

    pub fn restore(&mut self) -> Result<()> {
        let Some(change) = &self.change else {
            return Ok(());
        };
        let path = &change.path;
        let current = checked_file(path, self.applied.as_ref())?;
        check_links(path, current.as_ref())?;
        if let Some(original) = self.original.take() {
            restore_original(original, path, current.is_some())?;
        } else if self.before.is_none() {
            fs::remove_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
        } else {
            return Err(format!("missing hook backup for {}", path.display()));
        }
        sync_parent(path.parent().expect("hooks file has a parent"))
            .map_err(|error| format!("{}: {error}", path.display()))
    }
}

fn checked_file(path: &Path, expected: Option<&FileState>) -> Result<Option<HookFile>> {
    let file = read(path)?;
    if file.as_ref().map(|file| &file.state) != expected {
        return Err(format!(
            "{} changed during plugin setup; retry the command",
            path.display()
        ));
    }
    Ok(file)
}

// Keep the original inode until the marker commits, including on volumes without hard links.
fn backup_original(path: &Path) -> io::Result<(tempfile::TempPath, bool)> {
    let parent = path.parent().expect("hooks file has a parent");
    let mut builder = tempfile::Builder::new();
    builder.prefix(".due-hooks-");
    if let Ok(link) = builder.make_in(parent, |backup| fs::hard_link(path, backup)) {
        return Ok((link.into_temp_path(), false));
    }
    let backup = builder.tempfile_in(parent)?.into_temp_path();
    fs::rename(path, &backup)?;
    Ok((backup, true))
}

// A failed publish or directory sync can leave the name absent or already replaced.
fn recover_failed_edit(
    path: &Path,
    mut original: tempfile::TempPath,
    before: Option<&HookFile>,
) -> Result<()> {
    match read(path) {
        Ok(None) => restore_original(original, path, false),
        Ok(Some(file)) if before.is_some_and(|old| old.state == file.state) => Ok(()),
        _ => {
            original.disable_cleanup(true);
            Err(format!("original hook file kept at {}", original.display()))
        }
    }
}

fn restore_original(original: tempfile::TempPath, path: &Path, replace: bool) -> Result<()> {
    let result = if replace {
        original.persist(path)
    } else {
        original.persist_noclobber(path)
    };
    result.map_err(|mut error| {
        error.path.disable_cleanup(true);
        format!(
            "could not restore {} from {}: {}",
            path.display(),
            error.path.display(),
            error.error
        )
    })
}
