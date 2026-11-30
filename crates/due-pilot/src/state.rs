use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use due_session::{Provider, Roots, SessionFile, find_active, find_new_codex_tui};
use sha2::{Digest, Sha256};

use crate::{Error, Refusal};

pub(crate) struct Slot {
    pub dir: PathBuf,
    pub socket: String,
}

impl Slot {
    pub fn here(roots: &Roots, cwd: &str) -> Self {
        let hash = Sha256::digest(cwd.as_bytes());
        let id: String = hash[..4].iter().map(|byte| format!("{byte:02x}")).collect();
        Self::new(roots.pilot_state.join(id))
    }

    pub fn new(dir: PathBuf) -> Self {
        let socket = format!(
            "pilot-{}",
            dir.file_name().unwrap_or_default().to_string_lossy()
        );
        Self { dir, socket }
    }

    pub fn value(&self, name: &str) -> io::Result<Option<String>> {
        read(&self.dir.join(name)).map(|text| {
            text.map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        })
    }

    pub fn write(&self, name: &str, value: impl std::fmt::Display) -> io::Result<()> {
        self.write_raw(name, &format!("{value}\n"))
    }

    pub fn write_raw(&self, name: &str, text: &str) -> io::Result<()> {
        // Concurrent readers see a complete value.
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(text.as_bytes())?;
        file.persist(self.dir.join(name))?;
        Ok(())
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.dir.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub fn owner(&self) -> Result<(), Error> {
        match self.value("owner")?.as_deref() {
            Some("due") => Ok(()),
            Some(other) => Err(self
                .refused(
                    Refusal::OpenElsewhere,
                    format!("This pilot is owned by {other:?}. Use the tool that started it."),
                )
                .held_by("script-pilot")),
            None => Err(self
                .refused(
                    Refusal::OpenElsewhere,
                    "This pilot has no Due owner marker. Use the tool that started it.",
                )
                .held_by("script-pilot")),
        }
    }

    pub fn lock(&self) -> Result<Option<File>, Error> {
        // Lock the directory itself so the state layout needs no lock file.
        let dir = match File::open(&self.dir) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match dir.try_lock() {
            Ok(()) if same_directory(&dir, &self.dir)? => Ok(Some(dir)),
            Ok(()) => Err(self.refused(Refusal::Busy, "The pilot state changed. Retry.")),
            Err(TryLockError::WouldBlock) => Err(self.refused(
                Refusal::Busy,
                "Another pilot command is changing the pilot. Retry.",
            )),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub fn pane(&self) -> Result<String, Error> {
        self.value("pane")?
            .filter(|pane| {
                pane.strip_prefix('%').is_some_and(|id| {
                    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
                })
            })
            .ok_or_else(|| {
                Error::failed(
                    "No pane id for this directory. Run due pilot stop, then start again.",
                )
            })
    }

    pub fn provider(&self) -> io::Result<Option<Provider>> {
        Ok(self.value("provider")?.and_then(|name| name.parse().ok()))
    }

    pub fn offset(&self, name: &str) -> io::Result<Option<u64>> {
        self.value(name)?
            .map(|value| {
                value.parse().map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid pilot {name}: {error}"),
                    )
                })
            })
            .transpose()
    }

    pub fn file(&self, roots: &Roots) -> io::Result<Option<SessionFile>> {
        let provider = self.provider()?;
        if provider == Some(Provider::Codex)
            && let Some(path) = self.value("session-file")?
        {
            return Ok(SessionFile::from_path(path)
                .filter(|file| file.provider == Provider::Codex && !file.compressed));
        }
        match (provider, self.value("session-id")?) {
            (Some(provider), Some(id)) => Ok(find_active(roots, provider, &id)
                .ok()
                .filter(|file| file.id == id)),
            _ => Ok(None),
        }
    }

    pub fn discover(
        &self,
        roots: &Roots,
        cwd: &Path,
        prompt: &str,
    ) -> io::Result<Option<SessionFile>> {
        let file = match self.file(roots)? {
            Some(file) => Some(file),
            None => self.codex_rollout(roots, cwd, Some(prompt))?,
        };
        Ok(file)
    }

    pub fn codex_rollout(
        &self,
        roots: &Roots,
        cwd: &Path,
        prompt: Option<&str>,
    ) -> io::Result<Option<SessionFile>> {
        if self.provider()? != Some(Provider::Codex) {
            return Ok(None);
        }
        Ok(self
            .offset("started")?
            .and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)))
            .and_then(|started| find_new_codex_tui(roots, cwd, started, prompt)))
    }

    pub fn remember(&self, file: &SessionFile) -> io::Result<()> {
        if file.provider == Provider::Codex && self.value("session-id")?.is_none() {
            self.write("session-file", checked_path(&file.path)?)?;
            self.write("session-id", &file.id)?;
        }
        Ok(())
    }

    pub fn refused(&self, reason: Refusal, message: impl Into<String>) -> Error {
        Error::refused(reason, message, self.value("session-id").ok().flatten())
    }
}

pub(crate) fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not a regular pilot state file", path.display()),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    fs::read_to_string(path).map(Some).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Cannot read {}: {error}", path.display()),
        )
    })
}

pub(crate) fn checked_path(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Pilot paths must contain valid UTF-8",
        )
    })
}

pub(crate) fn millis(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(unix)]
fn same_directory(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let opened = file.metadata()?;
    match fs::metadata(path) {
        Ok(current) => Ok((opened.dev(), opened.ino()) == (current.dev(), current.ino())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
fn same_directory(_file: &File, path: &Path) -> io::Result<bool> {
    path.try_exists()
}
