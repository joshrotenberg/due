use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use crate::result::RunError;

const MISSING_PROFILE_LIMIT: usize = 20;

pub fn directory() -> Result<PathBuf, RunError> {
    for (key, suffix) in [
        ("DUE_PROFILES_DIR", ""),
        ("XDG_CONFIG_HOME", "due/profiles"),
        ("HOME", ".config/due/profiles"),
    ] {
        if let Some(value) = env::var_os(key) {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err(RunError::invalid(format!("{key} must be absolute")));
            }
            return Ok(if suffix.is_empty() {
                path
            } else {
                path.join(suffix)
            });
        }
    }
    Err(RunError::invalid(
        "no profile directory is configured; set DUE_PROFILES_DIR",
    ))
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn list(dir: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let filename = entry.file_name();
        if let Some(name) = filename
            .to_str()
            .and_then(|filename| filename.strip_suffix(".json"))
            .filter(|name| valid_name(name))
            && entry.path().is_file()
        {
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

pub fn read(name: &str) -> Result<(PathBuf, String), RunError> {
    if !valid_name(name) {
        return Err(RunError::invalid(
            "--profile NAME must contain 1 to 64 ASCII letters, digits, underscores or hyphens",
        ));
    }
    let dir = directory()?;
    let path = dir.join(format!("{name}.json"));
    match read_regular_file(&path) {
        Ok(source) => Ok((path, source)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let available = match list(&dir) {
                Ok(names) if names.is_empty() => "available profiles: none".to_owned(),
                Ok(mut names) => {
                    names.truncate(MISSING_PROFILE_LIMIT);
                    format!("available profiles: {}", names.join(", "))
                }
                Err(error) => format!("cannot list profiles in {}: {error}", dir.display()),
            };
            Err(RunError::invalid(format!(
                "profile file {} not found; {available}",
                path.display()
            )))
        }
        Err(error) => Err(RunError::invalid(format!(
            "cannot read profile file {}: {error}",
            path.display()
        ))),
    }
}

fn read_regular_file(path: &Path) -> io::Result<String> {
    require_regular(fs::metadata(path)?)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A replacement between the metadata check and open must not block on a FIFO.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = options.open(path)?;
    require_regular(file.metadata()?)?;
    io::read_to_string(file)
}

fn require_regular(metadata: fs::Metadata) -> io::Result<()> {
    if metadata.is_file() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ))
    }
}
