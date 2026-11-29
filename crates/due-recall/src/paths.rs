//! Where the provider archives are and where due recall keeps its own state.
//!
//! Every path the library touches comes from a `Paths` value. Fixture tests use
//! [`Paths::under`] to keep their archives and state in a temporary directory.

use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct HomeConflict(String);

#[derive(Clone, Debug)]
pub struct Paths {
    /// `~/.claude/projects`: one directory per project, one JSONL file per session.
    pub claude_archive: PathBuf,
    /// `~/.codex/sessions`: date-nested `rollout-*-<uuid>.jsonl` or `.jsonl.zst` files.
    pub codex_archive: PathBuf,
    /// `~/.codex/archived_sessions`: where Codex moves a thread when it is archived. Flat,
    /// same file names.
    pub codex_archived: PathBuf,
    /// The Recall cache directory. `DUE_RECALL_HOME` overrides its default of
    /// `$XDG_CACHE_HOME/due/recall` for an absolute XDG path or `~/.cache/due/recall`.
    pub home: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let var = |k: &str| crate::env_var(k).map(PathBuf::from);
        let defaults = Self::under(&home);
        let codex_archive = var("CODEX_ARCHIVE");
        let codex_archived = var("CODEX_ARCHIVED")
            // Beside the sessions root, so overriding that root moves both.
            .or_else(|| {
                Some(
                    codex_archive
                        .as_deref()?
                        .parent()?
                        .join("archived_sessions"),
                )
            })
            .unwrap_or(defaults.codex_archived);
        Self {
            claude_archive: var("CLAUDE_ARCHIVE").unwrap_or(defaults.claude_archive),
            codex_archived,
            codex_archive: codex_archive.unwrap_or(defaults.codex_archive),
            home: var("HOME").unwrap_or_else(|| default_cache(defaults.home)),
        }
    }

    /// Checks the Recall cache before any index operation. The legacy home
    /// setting is used here only to identify the directory to protect.
    pub fn validate_recall_home(&self) -> Result<(), HomeConflict> {
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let legacy = std::env::var_os("TROVADOR_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".trovador"));
        if same_location(&resolved_path(&self.home), &resolved_path(&legacy)) {
            let default = default_cache(home.join(".cache/due/recall"));
            let default_message =
                if same_location(&resolved_path(&default), &resolved_path(&legacy)) {
                    format!(
                        "Its default directory, {}, points to trovador's home.",
                        default.display()
                    )
                } else {
                    format!("Its default directory is {}.", default.display())
                };
            return Err(HomeConflict(format!(
                "due recall keeps its own index. {default_message} Set DUE_RECALL_HOME to a directory separate from trovador's home."
            )));
        }
        Ok(())
    }

    /// The archive and cache defaults under one root, independent of the environment.
    pub fn under(root: &Path) -> Self {
        Self {
            claude_archive: root.join(".claude").join("projects"),
            codex_archive: root.join(".codex").join("sessions"),
            codex_archived: root.join(".codex").join("archived_sessions"),
            home: root.join(".cache/due/recall"),
        }
    }
}

/// Follow symlinks in the existing prefix, then handle missing components
/// lexically. A parent component can return to an existing directory.
fn resolved_path(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let Some((ancestor, mut resolved)) = path
        .ancestors()
        .find_map(|part| part.canonicalize().ok().map(|real| (part, real)))
    else {
        return path;
    };
    let tail = path.strip_prefix(ancestor).expect("ancestor is a prefix");
    for part in tail.components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                if let Ok(real) = resolved.canonicalize() {
                    resolved = real;
                }
            }
            _ => {}
        }
    }
    resolved
}

#[cfg(unix)]
fn same_existing(left: &Path, right: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;

    let left = fs::metadata(left).ok()?;
    let right = fs::metadata(right).ok()?;
    Some((left.dev(), left.ino()) == (right.dev(), right.ino()))
}

#[cfg(not(unix))]
fn same_existing(left: &Path, right: &Path) -> Option<bool> {
    Some(left.canonicalize().ok()? == right.canonicalize().ok()?)
}

fn same_location(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    if let Some(same) = same_existing(left, right) {
        return same;
    }
    match (
        left.parent(),
        right.parent(),
        left.file_name(),
        right.file_name(),
    ) {
        (Some(a), Some(b), Some(x), Some(y)) => {
            if x == y {
                return same_location(a, b);
            }
            match (x.to_str(), y.to_str()) {
                (Some(x), Some(y)) => {
                    x.to_lowercase() == y.to_lowercase()
                        && same_location(a, b)
                        && case_insensitive(a)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

fn case_insensitive(parent: &Path) -> bool {
    fn probe(path: &Path) -> Option<bool> {
        let name = path.file_name()?.to_str()?;
        let mut variant = name.to_ascii_uppercase();
        if variant == name {
            variant = name.to_ascii_lowercase();
        }
        if variant == name {
            return None;
        }
        if fs::symlink_metadata(path).ok()?.is_symlink() {
            return None;
        }
        let other = path.with_file_name(variant);
        match fs::symlink_metadata(&other) {
            Ok(meta) if meta.is_symlink() => Some(false),
            Ok(_) => same_existing(path, &other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
            Err(_) => None,
        }
    }

    // Probe the existing directory without writing to it. If its names offer
    // no way to tell, refuse the possible alias.
    let Some(parent) = parent.ancestors().find(|part| part.is_dir()) else {
        return true;
    };
    fs::read_dir(parent)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .find_map(|entry| probe(&entry.path()))
        .unwrap_or(true)
}

fn default_cache(home_cache: PathBuf) -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map_or(home_cache, |path| path.join("due/recall"))
}

pub use crate::private::{private_dir, private_file};

/// Tightens a file that already exists to 0600. Missing files are not an error.
pub fn make_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}
