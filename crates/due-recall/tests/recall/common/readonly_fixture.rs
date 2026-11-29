use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::*;
use due_recall::index::SearchOpts;
use due_recall::sessions;

pub struct ReadOnly(Vec<(PathBuf, Permissions)>);

impl ReadOnly {
    pub fn new(dir: &Path) -> Self {
        let mut paths = vec![dir.to_path_buf()];
        paths.extend(fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()));
        let guard = Self(
            paths
                .into_iter()
                .map(|p| {
                    let permissions = fs::metadata(&p).unwrap().permissions();
                    (p, permissions)
                })
                .collect(),
        );
        for (path, _) in guard.0.iter().rev() {
            let mode = if path.is_dir() { 0o500 } else { 0o400 };
            fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        }
        // Verify that the test exercises OS denial, not just a mode-bit branch.
        assert_eq!(
            fs::File::create(dir.join("write-probe"))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        guard
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        // Restore the directory first so TempDir can clean up even after an assertion.
        for (path, permissions) in &self.0 {
            fs::set_permissions(path, permissions.clone()).unwrap();
        }
    }
}

pub fn fixture() -> Fixture {
    let f = Fixture::new();
    f.claude("-w", ID_A, &[claude_user("/w", "checkpointneedle")], 100);
    sessions::reindex(&f.ctx(), false).unwrap();
    f
}

pub fn opts(query: &str) -> SearchOpts {
    SearchOpts {
        query: query.into(),
        ..Default::default()
    }
}
