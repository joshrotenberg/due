//! Where the provider archives are and where due recall keeps its own state.
//!
//! Every path the library touches comes from a `Paths` value. Fixture tests use
//! [`Paths::under`] to keep their archives and state in a temporary directory.

use std::path::{Path, PathBuf};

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
        let var = |k: &str| {
            crate::env_var(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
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
            home: var("HOME")
                .or_else(|| {
                    std::env::var_os("XDG_CACHE_HOME")
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                        .map(|path| path.join("due/recall"))
                })
                .unwrap_or(defaults.home),
        }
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
