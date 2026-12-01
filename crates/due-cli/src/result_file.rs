use std::{
    fs::{self, Metadata, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::{
    fs::{File, Permissions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};

pub struct Reservation {
    path: PathBuf,
    #[cfg(unix)]
    identity: (u64, u64),
    // Keep the inode alive even if another process unlinks the reservation.
    #[cfg(unix)]
    _file: File,
}

impl Reservation {
    pub fn new(path: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(path)?;
        #[cfg(unix)]
        let identity = file_identity(&file.metadata()?);
        #[cfg(not(unix))]
        drop(file);
        Ok(Self {
            path: path.to_owned(),
            #[cfg(unix)]
            identity,
            #[cfg(unix)]
            _file: file,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn publish(&self, bytes: &[u8]) -> io::Result<()> {
        let directory = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut builder = tempfile::Builder::new();
        builder.prefix(".due-result-");
        #[cfg(unix)]
        builder.permissions(Permissions::from_mode(0o600));
        let mut file = builder.tempfile_in(directory)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.as_file().sync_all()?;

        // This check narrows the race. The path can still change before persist.
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if self.matches(&metadata) => {}
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {
                return Err(io::Error::other(
                    "result file was replaced or removed after reservation",
                ));
            }
        }
        // Dropping the NamedTempFile, including through PersistError, removes
        // the temporary file on failure.
        file.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }

    fn matches(&self, metadata: &Metadata) -> bool {
        #[cfg(unix)]
        let same_file = self.identity == file_identity(metadata);
        #[cfg(not(unix))]
        let same_file = true;
        metadata.is_file() && same_file
    }
}

#[cfg(unix)]
fn file_identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}
