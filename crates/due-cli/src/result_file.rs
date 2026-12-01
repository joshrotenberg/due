use std::{
    fs::OpenOptions,
    io::{self, BufWriter, Write},
    path::Path,
};

use crate::result::RunResult;

pub fn reserve(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?;
    Ok(())
}

pub fn write(path: &Path, result: &RunResult) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".due-result-");
    #[cfg(unix)]
    {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};
        builder.permissions(Permissions::from_mode(0o600));
    }
    let mut file = builder.tempfile_in(directory)?;
    {
        let mut writer = BufWriter::new(file.as_file_mut());
        write_json(&mut writer, result)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    // Persist atomically replaces the reservation. On error, dropping the
    // NamedTempFile (including through PersistError) removes the temporary file.
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub fn write_json(mut writer: impl Write, result: &RunResult) -> io::Result<()> {
    serde_json::to_writer(&mut writer, result)?;
    writeln!(writer)
}
