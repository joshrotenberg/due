//! Manage the single Codex SessionStart group owned by a Due installation.

use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Result, absolute, json_bytes, resolved};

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
    entry: Value,
    created: Created,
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
}

struct HookFile {
    bytes: Vec<u8>,
    permissions: fs::Permissions,
    multiple_links: bool,
}

pub(super) enum HookStatus {
    Absent,
    Managed,
    Unmanaged,
}

fn path() -> Result<PathBuf> {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
        .ok_or_else(|| "cannot resolve Codex home; set CODEX_HOME".to_owned())?;
    // Resolve directory aliases but leave hooks.json itself subject to the
    // regular-file check, including when it is a dangling symlink.
    let file = absolute(&home.join("hooks.json"))?;
    Ok(resolved(file.parent().expect("validated absolute path")).join("hooks.json"))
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
) -> io::Result<()> {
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
    if create {
        file.persist_noclobber(path)?;
    } else {
        file.persist(path)?;
    }
    sync_parent(parent)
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
    let path = path()?;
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
            });
        }
        Self::prepare_at(root, previous, desired, path()?)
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
        // If the file vanished, the new file belongs to this install.
        let created = previous
            .filter(|_| before.is_some())
            .map_or(created, |record| record.created);
        let mut plan = Self {
            record: None,
            change: None,
            unmanaged: unmanaged.then(|| path.clone()),
            path: Some(path.clone()),
            before,
            after: None,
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
            created,
        });
        Ok(plan)
    }

    pub fn apply(&self) -> Result<()> {
        self.replace(
            self.before.as_ref().map(|file| file.bytes.as_slice()),
            self.after.as_deref(),
        )
    }

    pub fn restore(&self) -> Result<()> {
        if self.change.is_none() {
            return Ok(());
        }
        self.replace(
            self.after.as_deref(),
            self.before.as_ref().map(|file| file.bytes.as_slice()),
        )
    }

    fn replace(&self, expected: Option<&[u8]>, replacement: Option<&[u8]>) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let current = read(path)?;
        if current.as_ref().map(|file| file.bytes.as_slice()) != expected {
            return Err(format!(
                "{} changed during plugin setup; retry the command",
                path.display()
            ));
        }
        if self.change.is_none() {
            return Ok(());
        }
        check_links(path, current.as_ref())?;
        let result = match replacement {
            Some(bytes) => {
                let permissions = current
                    .as_ref()
                    .or(self.before.as_ref())
                    .map(|file| file.permissions.clone());
                write(path, bytes, permissions, current.is_none())
            }
            None => fs::remove_file(path)
                .and_then(|()| sync_parent(path.parent().expect("hooks file has a parent"))),
        };
        result.map_err(|error| format!("{}: {error}", path.display()))
    }
}
