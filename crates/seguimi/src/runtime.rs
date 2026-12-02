use crate::{
    Result,
    process::{self, Identity},
    state,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
pub struct Breadcrumb {
    identity: Identity,
    pub depth: u64,
    pub max_depth: u64,
    pub state_dir: PathBuf,
    pub config_path: Option<PathBuf>,
}

#[cfg(unix)]
fn uid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn home() -> Result<PathBuf> {
    use std::{
        ffi::{CStr, OsStr},
        os::unix::ffi::OsStrExt,
    };
    let mut buffer = vec![0; 16_384];
    loop {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: all outputs point to writable storage kept alive through the call.
        let code = unsafe {
            libc::getpwuid_r(
                uid(),
                pwd.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if code == libc::ERANGE && buffer.len() < 1024 * 1024 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code).into());
        }
        if result.is_null() {
            return Err("user has no password database entry".into());
        }
        // SAFETY: a non-null result points to the initialized entry and its strings live in buffer.
        let home = unsafe { CStr::from_ptr((*result).pw_dir) };
        let home = PathBuf::from(OsStr::from_bytes(home.to_bytes()));
        if !home.is_absolute() {
            return Err("password database home is not absolute".into());
        }
        return Ok(home);
    }
}

#[cfg(unix)]
fn paths(create: bool) -> Result<(PathBuf, PathBuf, Option<PathBuf>)> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("SEGUIMI_RUNTIME_DIR") {
        let dir = std::path::absolute(dir)?;
        return Ok((dir.clone(), dir.join("legacy-state"), None));
    }

    use std::os::unix::fs::DirBuilderExt;
    let home = home()?;
    directory(&home, false)?;
    let mut parent = home.clone();
    for component in [".local", "state"] {
        parent.push(component);
        if create {
            match fs::DirBuilder::new().mode(0o700).create(&parent) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        directory(&parent, false)?;
    }
    Ok((
        parent.join("seguimi-runtime"),
        parent.join("seguimi"),
        Some(home.join(".config/seguimi/config.toml")),
    ))
}

#[cfg(unix)]
fn directory(path: &Path, private: bool) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.uid() != uid()
        || if private {
            meta.mode() & 0o7777 != 0o700
        } else {
            meta.mode() & 0o022 != 0
        }
    {
        return Err("seguimi runtime directory has unsafe ownership or mode".into());
    }
    Ok(())
}

#[cfg(unix)]
fn read_record<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != uid() || meta.mode() & 0o7777 != 0o600 {
        return Err("seguimi runtime record has unsafe ownership or mode".into());
    }
    if meta.len() > 16 * 1024 {
        return Err("oversized seguimi runtime record".into());
    }
    Ok(Some(serde_json::from_reader(file)?))
}

#[cfg(unix)]
fn path_for(dir: &Path, identity: Identity) -> PathBuf {
    dir.join(format!("{}-{}.json", identity.pid, identity.start))
}

pub fn ancestor() -> Option<Breadcrumb> {
    #[cfg(unix)]
    {
        let (dir, legacy, config_path) = logged(paths(false))?;
        let use_dir = logged(directory(&dir, true)).is_some();
        let servers = legacy.join("servers");
        let use_legacy = logged(directory(&legacy, false)).is_some()
            && logged(directory(&servers, false)).is_some();
        process::ancestor_identities().find_map(|identity| {
            if use_dir
                && let Some(breadcrumb) =
                    logged(read_record::<Breadcrumb>(&path_for(&dir, identity))).flatten()
            {
                if breadcrumb.identity == identity
                    && breadcrumb.state_dir.is_absolute()
                    && breadcrumb
                        .config_path
                        .as_ref()
                        .is_none_or(|path| path.is_absolute())
                {
                    return Some(breadcrumb);
                }
                eprintln!("seguimi: ignoring mismatched runtime breadcrumb");
            }
            let depth = use_legacy
                .then(|| logged(read_record::<u64>(&path_for(&servers, identity))).flatten())
                .flatten()?;
            // Legacy records do not carry a config limit. Use the default config.
            let max_depth = crate::config::Config::load_at(config_path.as_deref(), false)
                .map_or(0, |config| config.max_depth);
            Some(Breadcrumb {
                identity,
                depth,
                max_depth,
                state_dir: legacy.clone(),
                config_path: config_path.clone(),
            })
        })
    }
    #[cfg(not(unix))]
    None
}

#[cfg(unix)]
fn logged<T>(result: Result<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            if !error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                eprintln!("seguimi: ignoring runtime record or directory: {error}");
            }
            None
        }
    }
}

pub struct Registration(PathBuf);

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = state::remove_file(&self.0);
    }
}

pub fn publish(
    depth: u64,
    max_depth: u64,
    state_dir: PathBuf,
    config_path: Option<PathBuf>,
) -> Result<Option<Registration>> {
    let Some(identity) = process::identity() else {
        return Ok(None);
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let (dir, _, _) = paths(true)?;
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        directory(&dir, true)?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let stale = name.to_str().is_some_and(|name| {
                if let Some(identity) = state::registration_host(name)
                    && path_for(&dir, identity) == entry.path()
                {
                    return !process::live(identity);
                }
                name.starts_with(".tmp")
                    && entry
                        .metadata()
                        .ok()
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age.as_secs() >= 300)
            });
            if stale {
                let _ = state::remove_file(&entry.path());
            }
        }
        let path = path_for(&dir, identity);
        state::write(
            &path,
            &Breadcrumb {
                identity,
                depth,
                max_depth,
                state_dir,
                config_path,
            },
        )?;
        Ok(Some(Registration(path)))
    }
    #[cfg(not(unix))]
    {
        let _ = (identity, depth, max_depth, state_dir, config_path);
        Ok(None)
    }
}
