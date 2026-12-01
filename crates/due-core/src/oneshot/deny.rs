//! Import only the deny list from the settings scopes disabled for a Claude run.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use crate::result::DenySkipReason;
use crate::result::{DenyFile, RunError};
#[cfg(unix)]
use rustix::{
    fd::AsFd,
    fs::{AtFlags, CWD, FileType, Mode, OFlags, Stat, fstat, openat, statat},
    io::Errno,
};
#[cfg(unix)]
use std::{collections::HashSet, fs::File, os::unix::ffi::OsStrExt};

#[derive(Default)]
pub(super) struct DenyRules {
    pub rules: Vec<String>,
    pub files: Vec<DenyFile>,
    #[cfg(unix)]
    rule_bytes: usize,
}

impl DenyRules {
    pub fn for_claude(
        cwd: &Path,
        parent: &[(OsString, OsString)],
        managed: Option<&Path>,
    ) -> Result<Self, RunError> {
        #[cfg(unix)]
        return Self::load(
            cwd,
            &config_dir(parent)?,
            managed,
            crate::access::user_id()?,
        );
        #[cfg(not(unix))]
        {
            let _ = (cwd, parent, managed);
            Ok(Self::default())
        }
    }
}

/// Platform location of the administrator's Claude settings file.
pub fn managed_settings_path() -> Option<std::path::PathBuf> {
    // Due's own integration tests build with this feature through a
    // dev-dependency, so they never read the machine's managed settings.
    // Release builds do not enable it.
    #[cfg(feature = "cli-test-fixture")]
    {
        Some(
            std::env::var_os("DUE_TEST_MANAGED_SETTINGS")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| "/nonexistent/due-test-managed-settings.json".into()),
        )
    }
    #[cfg(not(feature = "cli-test-fixture"))]
    if cfg!(target_os = "macos") {
        Some("/Library/Application Support/ClaudeCode/managed-settings.json".into())
    } else if cfg!(target_os = "linux") {
        Some("/etc/claude-code/managed-settings.json".into())
    } else {
        None
    }
}

#[cfg(unix)]
pub(super) fn config_dir(vars: &[(OsString, OsString)]) -> Result<PathBuf, RunError> {
    let get = |key: &str| {
        vars.iter()
            .find(|(k, v)| k == key && !v.is_empty())
            .map(|(_, v)| Path::new(v))
    };
    get("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            get("HOME")
                .map(Path::to_owned)
                .or_else(std::env::home_dir)
                .map(|p| p.join(".claude"))
        })
        .ok_or_else(|| {
            RunError::invalid(
                "Claude --access requires HOME or CLAUDE_CONFIG_DIR to locate user deny rules",
            )
        })
}

#[cfg(unix)]
fn resolve_config(cwd: &Path, path: &Path) -> Result<PathBuf, RunError> {
    super::require_utf8_path(path, "Claude settings directory")?;
    // Claude resolves the config directory lexically before locating its file.
    let mut resolved = PathBuf::new();
    for component in cwd.join(path).components() {
        if component == std::path::Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(component);
        }
    }
    Ok(resolved)
}

#[cfg(unix)]
impl DenyRules {
    pub fn load(
        cwd: &Path,
        config: &Path,
        managed: Option<&Path>,
        uid: u32,
    ) -> Result<Self, RunError> {
        Self::load_with_owner(cwd, config, managed, uid, |owner| owner)
    }

    fn load_with_owner(
        cwd: &Path,
        config: &Path,
        managed: Option<&Path>,
        uid: u32,
        file_owner: impl Fn(u32) -> u32,
    ) -> Result<Self, RunError> {
        let caller = Guard {
            uid,
            managed: false,
            file_owner: &file_owner,
        };
        let mut loader = Loader::default();
        let config = resolve_config(cwd, config)?;
        loader.source(&config, "settings.json", &config, &caller)?;
        for dir in cwd.ancestors() {
            let root = dir
                .join(".git")
                .try_exists()
                .map_err(|e| RunError::io("locate repository settings", e))?;
            if dir == cwd || root {
                for name in ["settings.json", "settings.local.json"] {
                    loader.source(&dir.join(".claude"), name, dir, &caller)?;
                }
            }
            if root {
                break;
            }
        }
        if let Some(path) = managed {
            loader.managed(
                path,
                cwd,
                &Guard {
                    managed: true,
                    ..caller
                },
            )?;
        }
        Ok(loader.denies)
    }

    fn read(&mut self, file: File, path: &Path, base: &Path) -> Result<(), RunError> {
        use std::io::Read;

        const MAX_FILE: u64 = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        file.take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| RunError::io(&format!("read Claude settings {}", path.display()), e))?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(RunError::invalid(format!(
                "Claude settings {} exceed 8 MiB",
                path.display()
            )));
        }
        let invalid = || {
            RunError::invalid(format!(
                "invalid Claude settings in {}: expected a JSON object with an optional permissions.deny string array",
                path.display()
            ))
        };
        let settings: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let rules = settings
            .get("permissions")
            .map(|v| v.as_object().ok_or_else(invalid))
            .transpose()?
            .and_then(|p| p.get("deny"))
            .map(|v| v.as_array().ok_or_else(invalid))
            .transpose()?;
        // Bound expansion while anchoring many small rules to a long path.
        // The completed settings are checked again after JSON escaping.
        let mut count = 0;
        for rule in rules.into_iter().flatten() {
            let rule = rule.as_str().ok_or_else(invalid)?;
            let rule = anchor(rule, base)?;
            self.rule_bytes += rule.len() + 2;
            if self.rule_bytes > super::access::MAX_SETTINGS_BYTES {
                return Err(RunError::invalid(format!(
                    "Claude deny rules from {} exceed the 128 KiB settings limit",
                    path.display()
                )));
            }
            self.rules.push(rule);
            count += 1;
        }
        self.files.push(DenyFile::Applied {
            path: path.to_owned(),
            count,
        });
        Ok(())
    }
}

#[cfg(unix)]
#[derive(Default)]
struct Loader {
    denies: DenyRules,
    seen: HashSet<(PathBuf, u64, u64)>,
}

#[cfg(unix)]
impl Loader {
    fn managed(&mut self, path: &Path, cwd: &Path, guard: &Guard<'_>) -> Result<(), RunError> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(RunError::invalid("invalid managed Claude settings path"));
        };
        match open_source(CWD, parent, parent, FileType::Directory, None)? {
            Source::Open(dir) => {
                self.file(&dir, path, name.as_ref(), cwd, guard)?;
                let dropins = parent.join("managed-settings.d");
                let entries = open_source(
                    &dir,
                    Path::new("managed-settings.d"),
                    &dropins,
                    FileType::Directory,
                    Some(guard),
                )?;
                if let Some(directory) = self.opened(&dropins, entries) {
                    let mut names = Vec::new();
                    for entry in rustix::fs::Dir::read_from(&directory)
                        .map_err(|e| inspect_error(&dropins, e))?
                    {
                        let entry = entry.map_err(|e| inspect_error(&dropins, e))?;
                        let name = entry.file_name().to_bytes();
                        if !name.starts_with(b".") && name.ends_with(b".json") {
                            names.push(PathBuf::from(std::ffi::OsStr::from_bytes(name)));
                        }
                    }
                    names.sort_unstable();
                    for name in names {
                        self.file(&directory, &dropins.join(&name), &name, cwd, guard)?;
                    }
                }
            }
            source => {
                self.opened(path, source);
            }
        }
        Ok(())
    }

    fn opened(&mut self, path: &Path, source: Source) -> Option<File> {
        match source {
            Source::Missing => None,
            Source::Skipped(reason) => {
                self.denies.files.push(DenyFile::Skipped {
                    path: path.to_owned(),
                    reason,
                });
                None
            }
            Source::Open(file) => Some(file),
        }
    }

    fn source(
        &mut self,
        dir: &Path,
        name: &str,
        base: &Path,
        guard: &Guard<'_>,
    ) -> Result<(), RunError> {
        let path = dir.join(name);
        let source = open_source(CWD, dir, dir, FileType::Directory, None)?;
        if let Some(dir) = self.opened(&path, source) {
            self.file(&dir, &path, Path::new(name), base, guard)?;
        }
        Ok(())
    }

    fn file(
        &mut self,
        dir: &File,
        path: &Path,
        name: &Path,
        base: &Path,
        guard: &Guard<'_>,
    ) -> Result<(), RunError> {
        let source = open_source(dir, name, path, FileType::RegularFile, Some(guard))?;
        if let Some(file) = self.opened(path, source) {
            // Keep the first scope for aliases. User settings are visited first.
            let canonical = path.canonicalize().map_err(|e| {
                RunError::io(&format!("resolve Claude settings {}", path.display()), e)
            })?;
            // A path can be replaced after open. Only deduplicate when the
            // canonical name and the identity of the opened file both match.
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata().map_err(|e| {
                RunError::io(&format!("inspect Claude settings {}", path.display()), e)
            })?;
            if self
                .seen
                .insert((canonical, metadata.dev(), metadata.ino()))
            {
                self.denies.read(file, path, base)?;
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
enum Source {
    Missing,
    Skipped(DenySkipReason),
    Open(File),
}

#[cfg(unix)]
struct Guard<'a> {
    uid: u32,
    managed: bool,
    file_owner: &'a dyn Fn(u32) -> u32,
}

#[cfg(unix)]
impl Guard<'_> {
    fn rejection(&self, stat: &Stat) -> Option<DenySkipReason> {
        let owner = (self.file_owner)(stat.st_uid);
        if owner != self.uid && !(self.managed && owner == 0) {
            Some(DenySkipReason::ForeignOwner)
        } else if self.managed && stat.st_mode & 0o022 != 0 {
            Some(DenySkipReason::GroupOrWorldWritable)
        } else {
            None
        }
    }
}

#[cfg(unix)]
fn inspect_error(path: &Path, error: Errno) -> RunError {
    RunError::io(
        &format!("inspect Claude settings {}", path.display()),
        error.into(),
    )
}

#[cfg(unix)]
fn open_source(
    dir: impl AsFd,
    name: &Path,
    path: &Path,
    kind: FileType,
    guard: Option<&Guard<'_>>,
) -> Result<Source, RunError> {
    let error = |e| inspect_error(path, e);
    let before = match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(Source::Missing),
        Err(e) => return Err(error(e)),
    };
    if FileType::from_raw_mode(before.st_mode) == FileType::Symlink {
        return Ok(Source::Skipped(DenySkipReason::Symlink));
    }
    if let Some(reason) = guard.and_then(|g| g.rejection(&before)) {
        return Ok(Source::Skipped(reason));
    }
    if FileType::from_raw_mode(before.st_mode) != kind {
        return Err(RunError::invalid(format!(
            "unexpected file type for Claude settings {}",
            path.display()
        )));
    }
    let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    if kind == FileType::Directory {
        flags |= OFlags::DIRECTORY;
    }
    let file = match openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::LOOP) => return Ok(Source::Skipped(DenySkipReason::Symlink)),
        Err(e) => return Err(error(e)),
    };
    let stat = fstat(&file).map_err(error)?;
    if let Some(reason) = guard.and_then(|g| g.rejection(&stat)) {
        return Ok(Source::Skipped(reason));
    }
    if FileType::from_raw_mode(stat.st_mode) != kind
        || stat.st_dev != before.st_dev
        || stat.st_ino != before.st_ino
    {
        return Err(RunError::invalid(format!(
            "Claude settings {} changed while opening",
            path.display()
        )));
    }
    Ok(Source::Open(file))
}

#[cfg(unix)]
fn anchor(rule: &str, base: &Path) -> Result<String, RunError> {
    // Only a single leading slash depends on the settings source. Bare and
    // ./ globs, ~/ paths, and // absolute paths keep their native meaning.
    if let Some((tool, tail)) = rule.split_once('(')
        && matches!(
            tool,
            "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
        )
        && let Some(pattern) = tail.strip_suffix(')')
        && pattern.starts_with('/')
        && !pattern.starts_with("//")
    {
        let base = base
            .to_str()
            .ok_or_else(|| RunError::invalid("Claude deny rule base must be UTF-8"))?;
        super::access::claude_directory_pattern(base)?;
        return Ok(format!(
            "{tool}(/{base}{pattern})",
            base = base.trim_end_matches('/')
        ));
    }
    Ok(rule.to_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn user_settings_follow_the_launch_environment() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("project");
        let home = tmp.path().join("home");
        let mut vars = vec![("HOME".into(), home.clone().into_os_string())];
        assert_eq!(config_dir(&vars).unwrap(), home.join(".claude"));
        vars.push(("CLAUDE_CONFIG_DIR".into(), "unused/../custom".into()));
        assert_eq!(
            resolve_config(&cwd, &config_dir(&vars).unwrap()).unwrap(),
            cwd.join("custom")
        );
    }

    #[test]
    fn file_and_directory_symlinks_and_foreign_owners_are_reported_before_parsing() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        fs::create_dir(&config).unwrap();
        let foreign = tmp.path().join("managed.json");
        fs::write(&foreign, "invalid private contents").unwrap();
        let link = config.join("settings.json");
        symlink(&foreign, &link).unwrap();
        let project = tmp.path().join(".claude");
        symlink(&config, &project).unwrap();
        let denies =
            DenyRules::load_with_owner(tmp.path(), &config, Some(&foreign), 501, |_| 502).unwrap();
        assert!(denies.rules.is_empty());
        assert_eq!(
            json!(denies.files),
            json!([
                {"path":link, "status":"skipped","reason":"symlink"},
                {"path":project.join("settings.json"), "status":"skipped","reason":"symlink"},
                {"path":project.join("settings.local.json"), "status":"skipped","reason":"symlink"},
                {"path":foreign, "status":"skipped","reason":"foreign_owner"}
            ])
        );
    }

    #[test]
    fn root_owned_user_project_and_local_files_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        let config = cwd.join("config");
        let project = cwd.join(".claude");
        fs::create_dir(&config).unwrap();
        fs::create_dir(&project).unwrap();
        let paths = [
            config.join("settings.json"),
            project.join("settings.json"),
            project.join("settings.local.json"),
        ];
        for path in &paths {
            fs::write(path, "invalid").unwrap();
        }
        let managed = cwd.join("managed-settings.json");
        let denies = DenyRules::load_with_owner(cwd, &config, Some(&managed), 501, |_| 0).unwrap();
        assert!(denies.rules.is_empty());
        let expected: Vec<_> = paths
            .iter()
            .map(|path| json!({"path":path, "status":"skipped", "reason":"foreign_owner"}))
            .collect();
        assert_eq!(json!(denies.files), json!(expected));
    }

    #[test]
    fn managed_files_trust_root_and_caller_and_load_safe_dropins_in_order() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        let managed = cwd.join("managed-settings.json");
        let dir = cwd.join("managed-settings.d");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let write = |p: &Path, rule, mode| {
            fs::write(p, json!({"permissions":{"deny":[rule]}}).to_string()).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
        };
        write(&managed, "base", 0o644);
        write(&dir.join("30.json"), "last", 0o644);
        write(&dir.join("10.json"), "first", 0o600);
        write(&dir.join("20.json"), "group", 0o664);
        write(&dir.join("21.json"), "world", 0o646);
        symlink(&managed, dir.join("22.json")).unwrap();
        for name in [".ignored.json", "backup.json~"] {
            fs::write(dir.join(name), "invalid").unwrap();
        }
        let load = |owner| {
            DenyRules::load_with_owner(cwd, &cwd.join("config"), Some(&managed), 501, |_| owner)
                .unwrap()
        };
        for owner in [0, 501] {
            let denies = load(owner);
            assert_eq!(denies.rules, ["base", "first", "last"]);
            assert_eq!(
                json!(denies.files),
                json!([
                    {"path":managed,"status":"applied","count":1},
                    {"path":dir.join("10.json"),"status":"applied","count":1},
                    {"path":dir.join("20.json"),"status":"skipped","reason":"group_or_world_writable"},
                    {"path":dir.join("21.json"),"status":"skipped","reason":"group_or_world_writable"},
                    {"path":dir.join("22.json"),"status":"skipped","reason":"symlink"},
                    {"path":dir.join("30.json"),"status":"applied","count":1}
                ])
            );
        }
        write(&managed, "private", 0o666);
        assert_eq!(load(0).rules, ["first", "last"]);
        fs::remove_file(&managed).unwrap();
        assert_eq!(load(0).rules, ["first", "last"]);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            json!(load(0).files),
            json!([{"path":dir,"status":"skipped","reason":"group_or_world_writable"}])
        );
        fs::rename(&dir, cwd.join("target")).unwrap();
        symlink(cwd.join("target"), &dir).unwrap();
        assert_eq!(
            json!(load(0).files),
            json!([{"path":dir,"status":"skipped","reason":"symlink"}])
        );
    }

    #[test]
    fn home_as_working_directory_or_repository_keeps_only_the_user_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let config = home.join(".claude");
        let nested = home.join("nested");
        for dir in [&config, &nested, &home.join(".git")] {
            fs::create_dir_all(dir).unwrap();
        }
        let alias = tmp.path().join("alias");
        symlink(&home, &alias).unwrap();
        let config = alias.join(".claude");
        fs::write(
            config.join("settings.json"),
            r#"{"permissions":{"deny":["Read(/key)"]}}"#,
        )
        .unwrap();
        for cwd in [&home, &nested] {
            let denies = DenyRules::load(
                cwd,
                &config,
                Some(&tmp.path().join("managed.json")),
                super::super::access::user_id().unwrap(),
            )
            .unwrap();
            assert_eq!(denies.rules, [format!("Read(/{}/key)", config.display())]);
            assert_eq!(
                json!(denies.files),
                json!([{"path":config.join("settings.json"),"count":1,"status":"applied"}])
            );
        }
    }
}
