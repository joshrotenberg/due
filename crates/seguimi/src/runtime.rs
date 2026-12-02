use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    Result,
    process::{self, Identity},
    state,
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
fn directory() -> PathBuf {
    // SAFETY: geteuid has no arguments or preconditions.
    Path::new("/tmp").join(format!("seguimi-runtime-{}", unsafe { libc::geteuid() }))
}

#[cfg(unix)]
fn private_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no arguments or preconditions.
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(
            "seguimi runtime directory must be a private directory owned by this user".into(),
        );
    }
    Ok(())
}

#[cfg(unix)]
fn path_for(dir: &Path, identity: Identity) -> PathBuf {
    dir.join(format!("{}-{}.json", identity.pid, identity.start))
}

pub fn ancestor() -> Option<Breadcrumb> {
    #[cfg(unix)]
    {
        let dir = directory();
        // Hooks only read breadcrumbs. An absent directory is normal.
        if private_directory(&dir).is_err() {
            return None;
        }
        process::ancestor_identities().find_map(|identity| {
            state::read::<Breadcrumb>(&path_for(&dir, identity))
                .ok()
                .flatten()
                .filter(|breadcrumb| breadcrumb.identity == identity)
        })
    }
    #[cfg(not(unix))]
    None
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
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        let dir = directory();
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        private_directory(&dir)?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if let Some(identity) = entry
                .file_name()
                .to_str()
                .and_then(state::registration_host)
                && !process::live(identity)
            {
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
