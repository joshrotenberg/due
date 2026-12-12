//! Package, install, inspect and remove the local Due plugin.

mod hooks;
mod inspect;
mod remove;

pub use hooks::HookChange;
use hooks::{HookPlan, HookRecord, session_start};
pub use inspect::{CodexMcpConfig, HostStatus, PackageStatus, StatusOptions, StatusReport, status};
pub use remove::{DirectoryOutcome, HostRemoval, UninstallOptions, UninstallReport, uninstall};

use std::{
    fs::{self, OpenOptions},
    future::Future,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

const MARKER: &str = ".due-install.json";
const LOCK: &str = ".due-init.lock";
const MARKETPLACE: &str = "due-local";
const PLUGIN_ID: &str = "due@due-local";
const MANIFEST: &str = include_str!("../../../plugin/due/plugin.json");
const LEGACY_MANIFEST: &str = "plugin/due/plugin.json";
const CODEX_MANIFEST: &str = "plugin/due/.codex-plugin/plugin.json";
const MCP_CONFIG: &str = "plugin/due/.mcp.json";
const CLAUDE_HOOKS: &str = "plugin/due/hooks/hooks.json";
const HOST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: u64 = 64 * 1024;
const KILLED_OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// Native hosts whose local plugin registration is managed by the installer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    /// Claude Code and Codex.
    Both,
    /// Claude Code only.
    Claude,
    /// Codex only.
    Codex,
}

/// Inputs for the bundled delegate plugin installation.
pub struct InstallOptions {
    /// Preview the plan without writes or native host commands.
    pub dry_run: bool,
    /// Include the plugin's stdio MCP server.
    pub mcp: bool,
    /// Install the session-start recall hook for the selected hosts.
    pub hook: bool,
    /// Select the hosts to configure.
    pub host: Host,
    /// Override the managed marketplace directory.
    pub install_dir: Option<PathBuf>,
    /// Override the Claude Code executable.
    pub claude_bin: Option<PathBuf>,
    /// Override the Codex executable.
    pub codex_bin: Option<PathBuf>,
    /// Path to the Due executable represented by the setup report.
    pub due_binary: PathBuf,
    /// Version of the Due executable represented by the setup report.
    pub cli_version: String,
}

/// Native command role in a setup plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Check existing marketplace registrations.
    InspectMarketplace,
    /// Register the managed local marketplace.
    AddMarketplace,
    /// Check whether the delegate plugin is installed.
    InspectPlugins,
    /// Install the delegate plugin.
    Install,
    /// Refresh an installed delegate plugin.
    Update,
    /// Uninstall the delegate plugin.
    Uninstall,
    /// Remove the managed local marketplace registration.
    RemoveMarketplace,
}

/// One native command in an installation, removal or inspection plan.
#[derive(Debug, Clone, Serialize)]
pub struct HostCommand {
    /// Role of this step.
    pub action: Action,
    /// Selected host name.
    pub host: String,
    /// Resolved native executable.
    pub executable: PathBuf,
    /// Arguments passed without a shell.
    pub args: Vec<String>,
}

/// The files and host commands selected during planning.
#[derive(Serialize)]
pub struct Plan {
    ready: bool,
    /// Managed marketplace directory.
    pub install_dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    binary: Option<PathBuf>,
    /// Files the plan writes, or removes for an uninstall.
    pub files: Vec<PathBuf>,
    /// Obsolete package files removed by an install.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files_removed: Vec<PathBuf>,
    /// Managed package marker rewritten when an uninstall keeps the package.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marker_update: Option<PathBuf>,
    /// Planned change to the Codex user hooks file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_hooks: Option<HookChange>,
    /// A matching Codex hook group that belongs to the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_hook_unmanaged: Option<PathBuf>,
    /// Candidate native commands in execution order.
    pub commands: Vec<HostCommand>,
    /// Advisory about a version-specific Due executable path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_warning: Option<String>,
    /// Preflight diagnostics.
    pub issues: Vec<String>,
}

/// Observed result of a native host command.
#[derive(Serialize)]
pub struct Step {
    /// Command that ran.
    pub command: HostCommand,
    success: bool,
    cancelled: bool,
    exit_code: Option<i32>,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    /// Diagnostic, if the command failed.
    pub error: Option<String>,
}

/// Versioned setup receipt returned for dry runs and applications.
#[derive(Serialize)]
pub struct Report {
    schema_version: u32,
    cli_version: String,
    /// Setup outcome used by the CLI and JSON receipt.
    pub status: &'static str,
    /// Prepared plan, if one could be built.
    pub plan: Option<Plan>,
    files_written: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files_removed: Vec<PathBuf>,
    completed_steps: Vec<Step>,
    skipped_steps: Vec<HostCommand>,
    /// Failed native step, if execution reached one.
    pub failed_step: Option<Step>,
    /// Setup diagnostic, if available.
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Metadata {
    format_version: u32,
    managed_by: String,
    cli_version: String,
    /// Due version that wrote the Claude hook, which a Codex-only install retains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_hook_version: Option<String>,
    /// Hosts whose registration uses this directory. Absent in metadata
    /// written before host tracking, where the users are unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hosts: Option<Vec<String>>,
    #[serde(default)]
    bundle: BundleOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codex_hook: Option<HookRecord>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct BundleOptions {
    mcp: bool,
    claude_hook: bool,
}

impl BundleOptions {
    fn files(self) -> impl Iterator<Item = &'static str> {
        [
            self.mcp.then_some(MCP_CONFIG),
            self.claude_hook.then_some(CLAUDE_HOOKS),
        ]
        .into_iter()
        .flatten()
    }
}

impl InstallOptions {
    fn bundle(&self, root: &Path, metadata: Option<&Metadata>) -> Result<BundleOptions> {
        let old = metadata.map_or_else(BundleOptions::default, |metadata| metadata.bundle);
        if self.host != Host::Both
            && metadata.is_some_and(|metadata| {
                let other = if self.host == Host::Codex {
                    "claude"
                } else {
                    "codex"
                };
                metadata
                    .hosts
                    .as_ref()
                    .is_none_or(|hosts| hosts.iter().any(|host| host == other))
            })
            && (old.mcp != self.mcp
                || (self.mcp
                    && fs::read(root.join(MCP_CONFIG)).ok().as_deref()
                        != Some(mcp_config(&self.due_binary).as_slice())))
        {
            return Err("changing the shared MCP declaration requires selecting both hosts with --host both".into());
        }
        Ok(BundleOptions {
            mcp: self.mcp,
            claude_hook: if self.host == Host::Codex {
                old.claude_hook
            } else {
                self.hook
            },
        })
    }

    fn package_inputs(
        &self,
        root: &Path,
        bundle: BundleOptions,
        metadata: Option<&Metadata>,
        hook: Option<&HookPlan>,
    ) -> Result<PackageInputs> {
        let mut inputs = PackageInputs::current(bundle, &self.due_binary, false);
        if self.host == Host::Codex && bundle.claude_hook {
            inputs.claude_hook = match fs::read(root.join(CLAUDE_HOOKS)) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(format!("read retained Claude hook: {error}")),
            };
        }
        let record = match hook {
            Some(plan) => plan.record.as_ref(),
            None => metadata.and_then(|m| m.codex_hook.as_ref()),
        };
        inputs.codex_hook = record.map(|r| r.entry.clone());
        Ok(inputs)
    }

    fn codex_hook(&self, root: &Path, metadata: Option<&Metadata>) -> Result<Option<HookPlan>> {
        if self.host == Host::Claude {
            return Ok(None);
        }
        let mut plan = HookPlan::prepare(
            root,
            metadata.and_then(|metadata| metadata.codex_hook.as_ref()),
            self.hook.then(|| session_start(&self.due_binary, "codex")),
        )?;
        if let Some(record) = &mut plan.record {
            record.cli_version = Some(self.cli_version.clone());
        }
        Ok(Some(plan))
    }
}

/// Host and path selection shared by install, uninstall and status.
struct Selection<'a> {
    host: Host,
    install_dir: Option<&'a Path>,
    claude_bin: Option<&'a Path>,
    codex_bin: Option<&'a Path>,
}

/// A selected host and the executable its commands would start.
struct ResolvedHost {
    name: &'static str,
    executable: PathBuf,
    available: bool,
}

impl ResolvedHost {
    fn command(&self, action: Action, args: &[&str]) -> HostCommand {
        HostCommand {
            action,
            host: self.name.into(),
            executable: self.executable.clone(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }
}

/// Resolves the selected hosts' executables without starting them.
fn resolve_hosts(selection: &Selection) -> Result<Vec<ResolvedHost>> {
    let mut hosts = Vec::new();
    for (name, override_bin) in [
        ("claude", selection.claude_bin),
        ("codex", selection.codex_bin),
    ] {
        if !matches!(
            (selection.host, name),
            (Host::Both, _) | (Host::Claude, "claude") | (Host::Codex, "codex")
        ) {
            continue;
        }
        let requested = override_bin.unwrap_or(Path::new(name));
        if requested.to_str().is_none() {
            return Err("host executable path must be valid UTF-8".into());
        }
        let (executable, available) = match which::which(requested) {
            Ok(path) => (fs::canonicalize(path).map_err(|e| e.to_string())?, true),
            Err(_) => (requested.to_owned(), false),
        };
        if executable.to_str().is_none() {
            return Err("resolved host executable path must be valid UTF-8".into());
        }
        hosts.push(ResolvedHost {
            name,
            executable,
            available,
        });
    }
    Ok(hosts)
}

fn unavailable(host: &ResolvedHost) -> String {
    format!(
        "{} CLI is unavailable: {}; install it or select --host",
        host.name,
        host.executable.display()
    )
}

type Result<T> = std::result::Result<T, String>;

fn json_bytes(value: &impl Serialize) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).expect("bundled serializable values");
    bytes.push(b'\n');
    bytes
}

fn mcp_config(binary: &Path) -> Vec<u8> {
    json_bytes(&json!({
        "mcpServers": {"due": {"type": "stdio", "command": binary, "args": ["mcp"]}}
    }))
}

type PackageFile = (&'static str, Vec<u8>);

fn assets() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    std::iter::once((
        "plugin/due/README.md",
        include_bytes!("../../../plugin/due/README.md").as_slice(),
    ))
    .chain(due_skills::files().map(|file| (file.package_path, file.content().as_bytes())))
}
const CLAUDE_MANIFEST: &str = "plugin/due/.claude-plugin/plugin.json";
const CODEX_MARKET: &str = ".agents/plugins/marketplace.json";
const CLAUDE_MARKET: &str = ".claude-plugin/marketplace.json";

fn manifests(portable: &Value, mcp: bool, version: &str) -> [PackageFile; 4] {
    let mut native = json!({
        "name": portable["name"], "version": version,
        "description": portable["description"], "author": portable["author"],
        "license": "MIT OR Apache-2.0"
    });
    if mcp {
        native["mcpServers"] = json!("./.mcp.json");
    }
    let mut codex = native.clone();
    codex["skills"] = json!("./skills/");
    codex["interface"] = portable["extensions"]["com.openai"]["interface"].clone();
    [
        (CLAUDE_MANIFEST, json_bytes(&native)),
        (CODEX_MANIFEST, json_bytes(&codex)),
        (
            CODEX_MARKET,
            json_bytes(&json!({
                "name":MARKETPLACE,"interface":{"displayName":"Due local"},
                "plugins":[{"name":"due","source":{"source":"local","path":"./plugin/due"},
                    "policy":{"installation":"AVAILABLE","authentication":"ON_INSTALL"},
                    "category":"Developer Tools"}]
            })),
        ),
        (
            CLAUDE_MARKET,
            json_bytes(&json!({
                "name":MARKETPLACE,"owner":{"name":"Josh Rotenberg"},
                "description":"The Due plugin embedded in the local Due executable",
                "plugins":[{"name":"due","source":"./plugin/due","version":version,
                    "description":portable["description"]}]
            })),
        ),
    ]
}

fn package_version<'a>(
    base: &str,
    codex_hook: Option<&Value>,
    files: impl Iterator<Item = &'a PackageFile>,
) -> String {
    let mut hash = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    };
    // MCP and Claude hook commands are already among the hashed package files.
    // The managed Codex hook is stored outside the package.
    if let Some(entry) = codex_hook {
        field(b"Codex SessionStart");
        field(&json_bytes(entry));
    }
    let mut files: Vec<_> = files.collect();
    files.sort_unstable_by_key(|(name, _)| *name);
    for (name, bytes) in files {
        field(name.as_bytes());
        field(bytes);
    }
    let digest = hash.finalize();
    let short = u64::from_be_bytes(digest[..8].try_into().expect("eight digest bytes"));
    let separator = if base.contains('+') { '.' } else { '+' };
    format!("{base}{separator}due.{short:016x}")
}

fn claude_hooks(binary: &Path) -> Vec<u8> {
    json_bytes(&json!({"hooks": {"SessionStart": [session_start(binary, "claude")]}}))
}

#[derive(Default)]
struct PackageInputs {
    mcp: Option<PathBuf>,
    claude_hook: Option<Vec<u8>>,
    codex_hook: Option<Value>,
}

impl PackageInputs {
    fn current(bundle: BundleOptions, binary: &Path, codex_hook: bool) -> Self {
        Self {
            mcp: bundle.mcp.then(|| binary.to_owned()),
            claude_hook: bundle.claude_hook.then(|| claude_hooks(binary)),
            codex_hook: codex_hook.then(|| session_start(binary, "codex")),
        }
    }

    fn warning(&self, cli_version: &str, metadata: Option<&Metadata>) -> Option<String> {
        let versions = [
            Some(cli_version),
            metadata.map(|m| m.cli_version.as_str()),
            metadata.and_then(|m| m.claude_hook_version.as_deref()),
            metadata.and_then(|m| m.codex_hook.as_ref()?.cli_version.as_deref()),
        ];
        let warn = |path: &Path| binary_warning(path, &versions);
        let hook_warning = |group: &Value| {
            let command = group.pointer("/hooks/0/command")?.as_str()?;
            warn(Path::new(shlex::split(command)?.first()?))
        };
        self.mcp
            .as_deref()
            .and_then(warn)
            .or_else(|| self.codex_hook.as_ref().and_then(hook_warning))
            .or_else(|| {
                let hooks: Value = serde_json::from_slice(self.claude_hook.as_ref()?).ok()?;
                hook_warning(hooks.pointer("/hooks/SessionStart/0")?)
            })
    }

    fn package(self) -> (String, Vec<PackageFile>) {
        let portable: Value = serde_json::from_str(MANIFEST).expect("bundled manifest");
        let base = portable["version"].as_str().expect("bundled version");
        let mut files: Vec<_> = assets()
            .map(|(name, bytes)| (name, bytes.to_vec()))
            .collect();
        let mcp = self.mcp.is_some();
        if let Some(binary) = self.mcp {
            files.push((MCP_CONFIG, mcp_config(&binary)));
        }
        if let Some(bytes) = self.claude_hook {
            files.push((CLAUDE_HOOKS, bytes));
        }
        // Hash the generated manifests with their base version to avoid hashing the digest itself.
        let version = package_version(
            base,
            self.codex_hook.as_ref(),
            files.iter().chain(&manifests(&portable, mcp, base)),
        );
        files.extend(manifests(&portable, mcp, &version));
        (version, files)
    }
}

fn binary_warning(binary: &Path, versions: &[Option<&str>]) -> Option<String> {
    let dirs: Vec<_> = binary.parent()?.iter().collect();
    let versioned = binary.starts_with("/nix/store")
        || dirs.iter().filter_map(|dir| dir.to_str()).any(|dir| {
            versions.iter().flatten().any(|&version| {
                dir == version
                    || dir
                        .strip_suffix(version)
                        .and_then(|prefix| prefix.strip_suffix('-'))
                        .is_some_and(|name| !name.is_empty())
            })
        })
        || dirs.windows(3).any(|parts| {
            parts[0] == "Cellar"
                && parts[2].to_str().is_some_and(|version| {
                    version.starts_with(|c: char| c.is_ascii_digit())
                        || version.starts_with("HEAD-")
                })
        });
    versioned.then(|| format!(
        "Recorded Due executable path {} looks versioned. The registration will break when that version is removed. Rerun `due plugin install` with the same options after upgrading to fix it. Run Due through a stable symlink where the platform preserves its path.",
        binary.display()
    ))
}

fn package_paths(root: &Path, options: BundleOptions) -> impl Iterator<Item = PathBuf> + '_ {
    assets()
        .map(|(name, _)| name)
        .chain([CLAUDE_MANIFEST, CODEX_MANIFEST, CODEX_MARKET, CLAUDE_MARKET])
        .chain(options.files())
        .map(|name| root.join(name))
        .chain([root.join(MARKER)])
}

// Earlier installations also owned the portable manifest at the plugin root.
fn managed_paths(root: &Path, options: BundleOptions) -> impl Iterator<Item = PathBuf> + '_ {
    package_paths(root, options)
        .chain(due_skills::disabled_paths().map(|path| root.join(path)))
        .chain([root.join(LEGACY_MANIFEST)])
}

fn absolute(path: &Path) -> Result<PathBuf> {
    let joined = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err("install directory escapes the filesystem root".into());
                }
            }
            _ => normalized.push(part.as_os_str()),
        }
    }
    if normalized.parent().is_none() || normalized.to_str().is_none() {
        return Err("install directory must be a non-root UTF-8 path".into());
    }
    Ok(normalized)
}

fn codex_file(name: &str) -> Result<PathBuf> {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
        .ok_or_else(|| "cannot resolve Codex home; set CODEX_HOME".to_owned())?;
    // Resolve directory aliases while preserving the final component for hook ownership checks.
    let file = absolute(&home.join(name))?;
    Ok(resolved(file.parent().expect("validated absolute path")).join(name))
}

fn directory(install_dir: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = install_dir {
        return absolute(path);
    }
    if let Some(path) = std::env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("XDG_DATA_HOME must be absolute; use --install-dir instead".into());
        }
        return absolute(&path.join("due"));
    }
    std::env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| "HOME is unset; use --install-dir".to_owned())
        .and_then(|home| absolute(&PathBuf::from(home).join(".local/share/due")))
}

/// CLI version recorded by the last `install` into the default install directory.
///
/// Returns `None` when nothing is installed or the marker cannot be read.
pub fn installed_cli_version() -> Option<String> {
    cli_version_in(&directory(None).ok()?)
}

fn cli_version_in(root: &Path) -> Option<String> {
    read_metadata(root)
        .ok()
        .map(|metadata| metadata.cli_version)
}

fn regular(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !info.is_file() || info.file_type().is_symlink() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    Ok(())
}

fn validate_tree(root: &Path, locked: bool) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(info) if !info.is_dir() || info.file_type().is_symlink() => {
            return Err(format!(
                "install directory must be a real directory: {}",
                root.display()
            ));
        }
        _ => {}
    }
    let marker = root.join(MARKER);
    let mut entries = fs::read_dir(root).map_err(|e| e.to_string())?;
    if entries.next().is_none() {
        return Ok(None);
    }
    // A newly created root contains only our lock before its first marker write.
    if locked
        && !marker.try_exists().map_err(|e| e.to_string())?
        && fs::read_dir(root)
            .map_err(|e| e.to_string())?
            .all(|entry| entry.is_ok_and(|e| e.file_name() == LOCK))
    {
        return Ok(None);
    }
    let metadata = read_metadata(root)?;
    let allowed: Vec<_> = managed_paths(root, metadata.bundle)
        .chain([root.join(LOCK)])
        .collect();
    validate_entries(root, &allowed)?;
    Ok(Some(metadata))
}

fn missing_bundle_files(root: &Path, metadata: &Metadata) -> bool {
    package_paths(root, metadata.bundle).any(|path| !path.is_file())
}

/// Reads the marker of a nonempty managed directory, refusing anything else.
fn read_metadata(root: &Path) -> Result<Metadata> {
    let marker = root.join(MARKER);
    regular(&marker).map_err(|_| {
        format!(
            "refusing unmanaged install directory {}; choose an empty directory",
            root.display()
        )
    })?;
    let mut bytes = Vec::new();
    fs::File::open(&marker)
        .map_err(|e| e.to_string())?
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let metadata: Metadata =
        serde_json::from_slice(&bytes).map_err(|_| "invalid Due install metadata".to_owned())?;
    if bytes.len() > 16 * 1024
        || !matches!(metadata.format_version, 1 | 2)
        || metadata.managed_by != "due"
    {
        return Err("unrecognized Due install metadata".into());
    }
    Ok(metadata)
}

fn write_metadata(root: &Path, metadata: &mut Metadata) -> Result<()> {
    metadata.format_version =
        if metadata.codex_hook.is_some() || metadata.bundle.files().next().is_some() {
            2
        } else {
            1
        };
    atomic_write(&root.join(MARKER), &json_bytes(metadata))
}

fn obsolete_files(root: &Path, old: BundleOptions, new: BundleOptions) -> Vec<PathBuf> {
    old.files()
        .filter(|name| !new.files().any(|keep| keep == *name))
        .chain(due_skills::disabled_paths())
        .chain([LEGACY_MANIFEST])
        .map(|name| root.join(name))
        .filter(|path| path.exists())
        .collect()
}

fn validate_entries(dir: &Path, files: &[PathBuf]) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_symlink() {
            return Err(format!(
                "refusing symlink in managed package: {}",
                path.display()
            ));
        }
        if kind.is_dir() && files.iter().any(|f| f.starts_with(&path)) {
            validate_entries(&path, files)?;
        } else if !kind.is_file() || !files.contains(&path) {
            return Err(format!(
                "refusing unexpected package entry: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

fn plan(args: &InstallOptions) -> Result<Plan> {
    let root = directory(args.install_dir.as_deref())?;
    let current_binary = args.due_binary.clone();
    if current_binary.to_str().is_none() {
        return Err("current executable path must be valid UTF-8".into());
    }
    if (args.mcp || args.hook) && !current_binary.is_absolute() {
        return Err("current executable path must be absolute for plugin options".into());
    }
    let mut plan = Plan {
        ready: true,
        install_dir: root.clone(),
        binary_warning: None,
        binary: Some(current_binary),
        files: Vec::new(),
        files_removed: Vec::new(),
        marker_update: None,
        codex_hooks: None,
        codex_hook_unmanaged: None,
        commands: Vec::new(),
        issues: Vec::new(),
    };
    match validate_tree(&root, false) {
        Ok(metadata) => {
            let bundle = args.bundle(&root, metadata.as_ref());
            let hook = args.codex_hook(&root, metadata.as_ref());
            if let (Ok(bundle), Ok(hook)) = (&bundle, &hook) {
                match args.package_inputs(&root, *bundle, metadata.as_ref(), hook.as_ref()) {
                    Ok(inputs) => {
                        plan.binary_warning = inputs.warning(&args.cli_version, metadata.as_ref())
                    }
                    Err(error) => plan.issues.push(error),
                }
            }
            match bundle {
                Ok(bundle) => {
                    let claude_hooks = root.join(CLAUDE_HOOKS);
                    plan.files = package_paths(&root, bundle)
                        .filter(|path| args.host != Host::Codex || path != &claude_hooks)
                        .collect();
                    if let Some(metadata) = &metadata {
                        plan.files_removed = obsolete_files(&root, metadata.bundle, bundle);
                    }
                }
                Err(error) => plan.issues.push(error),
            }
            match hook {
                Ok(Some(hook)) => {
                    plan.codex_hooks = hook.change;
                    plan.codex_hook_unmanaged = hook.unmanaged;
                }
                Ok(None) => {}
                Err(error) => plan.issues.push(error),
            }
        }
        Err(error) => plan.issues.push(error),
    }
    let selection = Selection {
        host: args.host,
        install_dir: args.install_dir.as_deref(),
        claude_bin: args.claude_bin.as_deref(),
        codex_bin: args.codex_bin.as_deref(),
    };
    for host in resolve_hosts(&selection)? {
        if !host.available {
            plan.issues.push(unavailable(&host));
        }
        let claude = host.name == "claude";
        let root_text = root.to_str().expect("validated UTF-8");
        let mut add = vec!["plugin", "marketplace", "add", root_text, "--json"];
        let mut install = vec![
            "plugin",
            if claude { "install" } else { "add" },
            PLUGIN_ID,
            "--json",
        ];
        if claude {
            add.extend(["--scope", "user"]);
            install.extend(["--scope", "user"]);
        }
        let mut steps = vec![
            (
                Action::InspectMarketplace,
                vec!["plugin", "marketplace", "list", "--json"],
            ),
            (Action::AddMarketplace, add),
        ];
        if claude {
            steps.push((Action::InspectPlugins, vec!["plugin", "list", "--json"]));
        }
        steps.push((Action::Install, install));
        if claude {
            steps.push((
                Action::Update,
                vec!["plugin", "update", PLUGIN_ID, "--scope", "user", "--json"],
            ));
        }
        for (action, args) in steps {
            plan.commands.push(host.command(action, &args));
        }
    }
    plan.ready = plan.issues.is_empty();
    Ok(plan)
}

struct InstallLock(PathBuf);
impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().expect("package path has parent");
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn acquire_lock(root: &Path) -> Result<InstallLock> {
    let lock_path = root.join(LOCK);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|e| {
            format!(
                "cannot acquire install lock {}: {e}; an active or interrupted plugin command may own it",
                lock_path.display()
            )
        })?;
    Ok(InstallLock(lock_path))
}

fn materialize(
    plan: &Plan,
    args: &InstallOptions,
    written: &mut Vec<PathBuf>,
    removed: &mut Vec<PathBuf>,
) -> Result<(InstallLock, Metadata, Option<HookPlan>)> {
    validate_tree(&plan.install_dir, false)?;
    fs::create_dir_all(&plan.install_dir).map_err(|e| e.to_string())?;
    let lock = acquire_lock(&plan.install_dir)?;
    let previous = validate_tree(&plan.install_dir, true)?;
    let bundle = args.bundle(&plan.install_dir, previous.as_ref())?;
    let hook = args.codex_hook(&plan.install_dir, previous.as_ref())?;
    let inputs =
        args.package_inputs(&plan.install_dir, bundle, previous.as_ref(), hook.as_ref())?;
    let mut metadata = previous.unwrap_or_else(|| Metadata {
        format_version: 1,
        managed_by: "due".into(),
        cli_version: args.cli_version.clone(),
        claude_hook_version: None,
        hosts: Some(Vec::new()),
        bundle: BundleOptions::default(),
        codex_hook: None,
    });
    for path in obsolete_files(&plan.install_dir, metadata.bundle, bundle) {
        fs::remove_file(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        removed.push(path);
    }
    // A smaller build can replace a package installed with recall or pilot.
    for entry in due_skills::disabled_paths().filter_map(|p| p.strip_suffix("/SKILL.md")) {
        let dir = plan.install_dir.join(entry);
        match fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", dir.display())),
        }
    }
    // Remove the optional subdirectory even if an earlier attempt removed its file.
    if metadata.bundle.claude_hook && !bundle.claude_hook {
        let dir = plan.install_dir.join("plugin/due/hooks");
        match fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", dir.display())),
        }
    }
    let (_, files) = inputs.package();
    metadata.claude_hook_version = bundle.claude_hook.then(|| {
        if args.host == Host::Codex {
            metadata
                .claude_hook_version
                .take()
                .unwrap_or_else(|| metadata.cli_version.clone())
        } else {
            args.cli_version.clone()
        }
    });
    // Preserve the writing version from older markers before replacing cli_version.
    if let Some(record) = &mut metadata.codex_hook {
        record
            .cli_version
            .get_or_insert_with(|| metadata.cli_version.clone());
    }
    metadata.bundle = bundle;
    metadata.cli_version.clone_from(&args.cli_version);
    write_metadata(&plan.install_dir, &mut metadata)?;
    written.push(plan.install_dir.join(MARKER));
    for (name, bytes) in files {
        if args.host == Host::Codex && name == CLAUDE_HOOKS {
            continue;
        }
        validate_tree(&plan.install_dir, true)?;
        let path = plan.install_dir.join(name);
        atomic_write(&path, &bytes)?;
        written.push(path);
    }
    Ok((lock, metadata, hook))
}

async fn bounded_output(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    bytes: &mut Vec<u8>,
) -> io::Result<()> {
    let mut chunk = [0; 8192];
    loop {
        let capacity = (MAX_OUTPUT as usize + 1 - bytes.len()).min(chunk.len());
        let count = reader.read(&mut chunk[..capacity]).await?;
        if count == 0 {
            return Ok(());
        }
        bytes.extend_from_slice(&chunk[..count]);
        if bytes.len() as u64 > MAX_OUTPUT {
            return Err(io::Error::other("host output exceeded 64 KiB"));
        }
    }
}

/// Collects output still buffered after a kill. A process outside the owned
/// group can hold a pipe open, so EOF is not guaranteed and `grace` bounds the
/// wait; bytes read before it expires are kept.
async fn drain_killed_output(
    stdout: impl tokio::io::AsyncRead + Unpin,
    stdout_bytes: &mut Vec<u8>,
    stderr: impl tokio::io::AsyncRead + Unpin,
    stderr_bytes: &mut Vec<u8>,
    grace: Duration,
) {
    let _ = tokio::time::timeout(grace, async {
        tokio::join!(
            bounded_output(stdout, stdout_bytes),
            bounded_output(stderr, stderr_bytes)
        )
    })
    .await;
}

async fn run_host(
    command: &HostCommand,
    limit: Duration,
    cancel: impl std::future::Future<Output = ()>,
) -> Step {
    let mut result = Step {
        command: command.clone(),
        success: false,
        cancelled: false,
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        error: None,
    };
    let mut process = tokio::process::Command::new(&command.executable);
    process
        .args(&command.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    process.process_group(0);
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            result.error = Some(error.to_string());
            return result;
        }
    };
    // The attempt below only borrows the readers, so losing the select cannot discard the pipes.
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let attempt = tokio::select! {
        biased;
        _ = cancel => None,
        attempt = tokio::time::timeout(limit, async {
            tokio::try_join!(bounded_output(&mut stdout, &mut stdout_bytes), bounded_output(&mut stderr, &mut stderr_bytes))?;
            child.wait().await
        }) => Some(attempt),
    };
    match attempt {
        Some(Ok(Ok(status))) => {
            result.success = status.success();
            result.exit_code = status.code();
            if !result.success {
                result.error = Some("native plugin command failed".into());
            }
        }
        failure => {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                // Signal only the process group created for this setup command.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), child.kill()).await;
            drain_killed_output(
                stdout,
                &mut stdout_bytes,
                stderr,
                &mut stderr_bytes,
                KILLED_OUTPUT_GRACE,
            )
            .await;
            result.error = Some(match failure {
                Some(Err(_)) => {
                    format!("native plugin command exceeded {} seconds", limit.as_secs())
                }
                Some(Ok(Err(error))) => error.to_string(),
                None => {
                    result.cancelled = true;
                    "native plugin command interrupted; partial effects remain".into()
                }
                _ => unreachable!(),
            });
        }
    }
    result.stdout_truncated = stdout_bytes.len() as u64 > MAX_OUTPUT;
    result.stderr_truncated = stderr_bytes.len() as u64 > MAX_OUTPUT;
    result.stdout =
        String::from_utf8_lossy(&stdout_bytes[..stdout_bytes.len().min(MAX_OUTPUT as usize)])
            .into_owned();
    result.stderr =
        String::from_utf8_lossy(&stderr_bytes[..stderr_bytes.len().min(MAX_OUTPUT as usize)])
            .into_owned();
    result
}

/// The `due-local` marketplace as one host lists it.
struct Registration {
    /// Local root the host recorded for the marketplace.
    path: PathBuf,
    /// Whether that root is the managed directory.
    managed: bool,
}

/// Resolves a path through its nearest existing ancestor, so a location that
/// has been deleted still compares equal to the same location spelled through a symlink.
fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut current = path;
    loop {
        if let Ok(real) = fs::canonicalize(current) {
            return rest.iter().rev().fold(real, |base, part| base.join(part));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                current = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

// Apply inspects only native CLI JSON; dry-run never starts even these read-only commands.
fn registration(step: &Step, root: &Path) -> Result<Option<Registration>> {
    let value: Value = serde_json::from_str(&step.stdout)
        .map_err(|_| "native marketplace listing was not JSON".to_owned())?;
    let claude = step.command.host == "claude";
    let entries = if claude {
        value.as_array()
    } else {
        value.get("marketplaces").and_then(Value::as_array)
    }
    .ok_or_else(|| "unsupported native marketplace listing format".to_owned())?;
    let entries: Vec<_> = entries
        .iter()
        .filter(|v| v["name"] == MARKETPLACE)
        .collect();
    if entries.is_empty() {
        return Ok(None);
    }
    if entries.len() != 1 {
        return Err(
            "multiple due-local marketplaces; resolve the host registration with its plugin commands first"
                .into(),
        );
    }
    let entry = entries[0];
    let path = entry[if claude { "path" } else { "root" }]
        .as_str()
        .ok_or_else(|| "due-local marketplace has no local root".to_owned())?;
    if claude && entry["source"] != "directory" {
        return Err("due-local already names a different marketplace source".into());
    }
    Ok(Some(Registration {
        path: PathBuf::from(path),
        managed: resolved(Path::new(path)) == resolved(root),
    }))
}

/// Whether the managed marketplace is registered, refusing one at another location.
fn registered(step: &Step, root: &Path) -> Result<bool> {
    match registration(step, root)? {
        None => Ok(false),
        Some(found) if found.managed => Ok(true),
        Some(found) => Err(format!(
            "due-local is registered at another location ({}); pass it as --install-dir or remove that native marketplace first",
            found.path.display()
        )),
    }
}

/// The delegate plugin as one host lists it.
struct Installed {
    version: Option<String>,
    enabled: Option<bool>,
}

fn installed(step: &Step) -> Result<Option<Installed>> {
    let value: Value = serde_json::from_str(&step.stdout)
        .map_err(|_| "native plugin listing was not JSON".to_owned())?;
    let entry = if step.command.host == "claude" {
        value
            .as_array()
            .ok_or_else(|| "unsupported native plugin listing format".to_owned())?
            .iter()
            .find(|entry| entry["id"] == PLUGIN_ID && entry["scope"] == "user")
    } else {
        value
            .get("installed")
            .and_then(Value::as_array)
            .ok_or_else(|| "unsupported native plugin listing format".to_owned())?
            .iter()
            .find(|entry| entry["pluginId"] == PLUGIN_ID && entry["installed"] != false)
    };
    Ok(entry.map(|entry| Installed {
        version: entry["version"].as_str().map(str::to_owned),
        enabled: entry["enabled"].as_bool(),
    }))
}

/// Arguments for the read-only plugin listing of one host.
fn list_plugins(host: &ResolvedHost) -> Vec<&'static str> {
    if host.name == "claude" {
        vec!["plugin", "list", "--json"]
    } else {
        vec!["plugin", "list", "--marketplace", MARKETPLACE, "--json"]
    }
}

impl Report {
    /// Build a setup receipt for an error encountered before planning.
    pub fn not_ready(cli_version: &str, error: Option<String>) -> Self {
        Self {
            schema_version: 1,
            cli_version: cli_version.into(),
            status: "not_ready",
            plan: None,
            files_written: Vec::new(),
            files_removed: Vec::new(),
            completed_steps: Vec::new(),
            skipped_steps: Vec::new(),
            failed_step: None,
            error,
        }
    }
}

/// Preview or install the managed plugin and return the versioned setup report.
///
/// The cancellation factory is called after successful planning and before
/// writes. A dry run never calls it. When cancellation resolves, the installer
/// settles the active host command before returning.
pub async fn install<F>(
    args: &InstallOptions,
    cancellation: impl FnOnce() -> io::Result<F>,
) -> Report
where
    F: Future<Output = ()>,
{
    let mut report = Report::not_ready(&args.cli_version, None);
    report.plan = match plan(args) {
        Ok(plan) => Some(plan),
        Err(error) => {
            report.error = Some(error);
            return report;
        }
    };
    let plan = report.plan.as_ref().expect("prepared plan");
    if !plan.ready {
        return report;
    }
    if args.dry_run {
        report.status = "planned";
        return report;
    }
    let cancel = match cancellation() {
        Ok(cancel) => cancel,
        Err(error) => {
            report.error = Some(format!("register setup cancellation: {error}"));
            return report;
        }
    };
    tokio::pin!(cancel);
    let (_lock, mut metadata, mut hook) = match materialize(
        plan,
        args,
        &mut report.files_written,
        &mut report.files_removed,
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            report.status = "partial_install";
            report.error = Some(error);
            return report;
        }
    };
    let mut marketplace_present = false;
    let mut plugin_present = false;
    for (index, command) in plan.commands.iter().enumerate() {
        if (command.action == Action::AddMarketplace && marketplace_present)
            || (command.host == "claude" && command.action == Action::Install && plugin_present)
            || (command.action == Action::Update && !plugin_present)
        {
            report.skipped_steps.push(command.clone());
        } else {
            let mut step = run_host(command, HOST_TIMEOUT, cancel.as_mut()).await;
            if step.success {
                let observation = match command.action {
                    Action::InspectMarketplace => registered(&step, &plan.install_dir)
                        .map(|present| marketplace_present = present),
                    Action::InspectPlugins => {
                        installed(&step).map(|found| plugin_present = found.is_some())
                    }
                    _ => Ok(()),
                };
                if let Err(error) = observation {
                    step.success = false;
                    step.error = Some(error);
                }
            }
            if !step.success {
                report.status = if step.cancelled {
                    "cancelled"
                } else {
                    "partial_install"
                };
                report.error = Some("Package files and earlier successful host steps remain applied. Inspect the failed step before re-running the install.".into());
                report.failed_step = Some(step);
                return report;
            }
            report.completed_steps.push(step);
        }
        // Past the last command of a host, its registration is complete.
        let last = index + 1 == plan.commands.len();
        if !last && plan.commands[index + 1].host == command.host {
            continue;
        }
        marketplace_present = false;
        plugin_present = false;
        let users_changed = match &mut metadata.hosts {
            Some(known) if !known.contains(&command.host) => {
                known.push(command.host.clone());
                true
            }
            // Metadata without host tracking becomes known once both hosts are installed.
            None if last && args.host == Host::Both => {
                metadata.hosts = Some(vec!["claude".into(), "codex".into()]);
                true
            }
            _ => false,
        };
        let result = if command.host == "codex" {
            record_codex_setup(
                &plan.install_dir,
                &mut metadata,
                hook.take().expect("Codex hook preflight"),
                users_changed,
            )
            .map(|change| {
                if let Some(change) = change {
                    if change.action == "delete" {
                        report.files_removed.push(change.path);
                    } else {
                        report.files_written.push(change.path);
                    }
                }
            })
        } else if users_changed {
            write_metadata(&plan.install_dir, &mut metadata)
        } else {
            Ok(())
        };
        if let Err(error) = result {
            report.status = "partial_install";
            report.error = Some(format!("finish {} setup: {error}", command.host));
            return report;
        }
    }
    report.status = "installed";
    report
}

fn record_codex_setup(
    root: &Path,
    metadata: &mut Metadata,
    mut hook: HookPlan,
    users_changed: bool,
) -> Result<Option<HookChange>> {
    hook.apply()?;
    if users_changed || metadata.codex_hook != hook.record {
        let previous = std::mem::replace(&mut metadata.codex_hook, hook.record.take());
        let version = metadata.format_version;
        if let Err(error) = write_metadata(root, metadata) {
            metadata.codex_hook = previous;
            metadata.format_version = version;
            return Err(match hook.restore() {
                Ok(()) => error,
                Err(restore) => format!("{error}; could not restore hooks.json: {restore}"),
            });
        }
    }
    Ok(hook.change)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn cli_version_is_read_from_the_marker() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(super::cli_version_in(temp.path()), None);
        let mut metadata = super::Metadata {
            format_version: 1,
            managed_by: "due".into(),
            cli_version: "9.9.9".into(),
            claude_hook_version: None,
            hosts: None,
            bundle: super::BundleOptions::default(),
            codex_hook: None,
        };
        super::write_metadata(temp.path(), &mut metadata).unwrap();
        assert_eq!(super::cli_version_in(temp.path()).as_deref(), Some("9.9.9"));
    }

    use super::*;

    fn shell(script: &str, extra: &[&str]) -> HostCommand {
        HostCommand {
            action: Action::Install,
            host: "synthetic".into(),
            executable: "/bin/sh".into(),
            args: [vec!["-c", script, "setup-fixture"], extra.to_vec()]
                .concat()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }

    #[test]
    fn codex_hook_refuses_changes_made_after_planning() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("package");
        let path = temp.path().join("hooks.json");
        fs::write(&path, b"{}").unwrap();
        let desired = session_start(Path::new("/example/bin/due"), "codex");
        let mut plan = HookPlan::prepare_at(&root, None, Some(desired), path.clone()).unwrap();
        let edited = br#"{"elsewhere":true}"#;
        fs::write(&path, edited).unwrap();
        let error = plan.apply().unwrap_err();
        assert!(error.contains("changed during plugin setup"), "{error}");
        assert_eq!(fs::read(path).unwrap(), edited);
    }

    #[test]
    fn codex_hook_restores_the_owned_file_if_marker_write_fails() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("package");
        let path = temp.path().join("hooks.json");
        let entry = session_start(Path::new("/example/bin/due"), "codex");
        let added = HookPlan::prepare_at(&root, None, Some(entry), path.clone()).unwrap();
        let mut metadata = Metadata {
            format_version: 1,
            managed_by: "due".into(),
            cli_version: "test".into(),
            claude_hook_version: None,
            hosts: Some(vec!["codex".into()]),
            bundle: BundleOptions::default(),
            codex_hook: None,
        };
        record_codex_setup(&root, &mut metadata, added, false).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::read(&path).unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        let marker = root.join(MARKER);
        let saved = temp.path().join("saved-marker");

        for desired in [None, Some(session_start(Path::new("/new/due"), "codex"))] {
            let edit =
                HookPlan::prepare_at(&root, metadata.codex_hook.as_ref(), desired, path.clone())
                    .unwrap();
            // An atomic marker write cannot replace a directory.
            fs::rename(&marker, &saved).unwrap();
            fs::create_dir(&marker).unwrap();
            let Err(error) = record_codex_setup(&root, &mut metadata, edit, false) else {
                panic!("the marker directory should prevent the write");
            };
            assert!(!error.contains("could not restore"), "{error}");
            fs::remove_dir(&marker).unwrap();
            fs::rename(&saved, &marker).unwrap();
            metadata = read_metadata(&root).unwrap();
            assert_eq!(fs::read(&path).unwrap(), before);
            let restored = fs::metadata(&path).unwrap();
            assert_eq!(restored.ino(), inode);
            assert_eq!(restored.permissions().mode() & 0o777, 0o640);
        }

        let removal =
            HookPlan::prepare_at(&root, metadata.codex_hook.as_ref(), None, path.clone()).unwrap();
        record_codex_setup(&root, &mut metadata, removal, false).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn package_version_tracks_each_file_and_the_executable_path() {
        let binary = Path::new("/bin/due");
        let portable: Value = serde_json::from_str(MANIFEST).unwrap();
        let base = portable["version"].as_str().unwrap();
        let full = BundleOptions {
            mcp: true,
            claude_hook: true,
        };
        let (version, mut inputs) = PackageInputs::current(full, binary, true).package();
        let codex_hook = session_start(binary, "codex");
        for (name, bytes) in manifests(&portable, true, base) {
            inputs.iter_mut().find(|(path, _)| *path == name).unwrap().1 = bytes;
        }
        assert_eq!(
            version,
            package_version(base, Some(&codex_hook), inputs.iter().rev())
        );
        for index in 0..inputs.len() {
            inputs[index].1[0] ^= 1;
            assert_ne!(
                version,
                package_version(base, Some(&codex_hook), inputs.iter()),
                "{}",
                inputs[index].0
            );
            inputs[index].1[0] ^= 1;
        }
        let other = Path::new("/opt/bin/due");
        for (mcp, claude_hook, codex_hook) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let options = BundleOptions { mcp, claude_hook };
            let version = |path| {
                PackageInputs::current(options, path, codex_hook)
                    .package()
                    .0
            };
            assert_eq!(
                version(binary) != version(other),
                mcp || claude_hook || codex_hook
            );
        }
    }

    #[test]
    fn versioned_executable_warnings_match_directory_components() {
        let versions = [Some("0.2.1"), Some("0.1.9")];
        for path in [
            "/opt/homebrew/Cellar/due/1.2.3_1/bin/due",
            "/tools/0.2.1/bin/due",
            "/tools/my-due-0.2.1/bin/due",
            "/tools/0.1.9/bin/due",
            "/tools/due-0.1.9/bin/due",
            "/nix/store/hash-due/bin/due",
        ] {
            let warning = binary_warning(Path::new(path), &versions).unwrap();
            assert!(warning.contains(path) && warning.contains("due plugin install"));
        }
        for path in [
            "/usr/local/bin/due",
            "/home/user/.cargo/bin/due",
            "/tools/my0.2.1/bin/due",
            "/tools/0.2.10/bin/due",
            "/tools/Cellar/due/bin/due",
            "/cargo/.cargo/registry/src/bin/due",
            "/nix/storefront/bin/due",
            "/tools/due-0.2.1-backup/bin/due",
        ] {
            assert!(
                binary_warning(Path::new(path), &versions).is_none(),
                "{path}"
            );
        }
    }

    /// Source assets other than the input manifest ship byte for byte.
    #[test]
    fn package_copies_source_assets_and_replaces_the_portable_manifest() {
        fn walk(dir: &Path, root: &Path, found: &mut Vec<(String, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, found);
                } else {
                    let relative = path.strip_prefix(root).unwrap();
                    let name = relative
                        .components()
                        .map(|part| part.as_os_str().to_str().unwrap())
                        .collect::<Vec<_>>()
                        .join("/");
                    found.push((format!("plugin/due/{name}"), fs::read(&path).unwrap()));
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/due");
        let mut source = Vec::new();
        walk(&root, &root, &mut source);
        source.retain(|(path, _)| {
            path != LEGACY_MANIFEST
                && !due_skills::disabled_paths().any(|disabled| disabled == path)
        });
        source.sort();
        // The native manifests are generated from `plugin.json` at install time.
        let generated = [
            "plugin/due/.claude-plugin/plugin.json",
            "plugin/due/.codex-plugin/plugin.json",
        ];
        let mut packaged: Vec<(String, Vec<u8>)> = PackageInputs::default()
            .package()
            .1
            .into_iter()
            .filter(|(path, _)| path.starts_with("plugin/due/") && !generated.contains(path))
            .map(|(path, bytes)| (path.to_owned(), bytes))
            .collect();
        packaged.sort();
        let names = |files: &[(String, Vec<u8>)]| -> Vec<String> {
            files.iter().map(|(path, _)| path.clone()).collect()
        };
        assert_eq!(names(&source), names(&packaged));
        assert!(
            source == packaged,
            "a packaged file differs from its source"
        );
    }

    /// A registration recorded through a symlink still names the managed
    /// directory, including after that directory has been deleted.
    #[test]
    fn locations_compare_through_symlinks_before_and_after_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let listing = |path: &Path| Step {
            command: HostCommand {
                action: Action::InspectMarketplace,
                host: "codex".into(),
                executable: "codex".into(),
                args: Vec::new(),
            },
            success: true,
            cancelled: false,
            exit_code: Some(0),
            stdout: json!({"marketplaces": [{"name": MARKETPLACE, "root": path}]}).to_string(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            error: None,
        };
        let managed = real.join("due");
        fs::create_dir(&managed).unwrap();
        let through_link = link.join("due");
        assert!(registered(&listing(&through_link), &managed).unwrap());
        fs::remove_dir(&managed).unwrap();
        assert!(registered(&listing(&through_link), &managed).unwrap());
        let error = registered(&listing(&real.join("other")), &managed).unwrap_err();
        assert!(error.contains("another location"), "{error}");
        assert!(
            registration(&listing(&through_link), &managed)
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn native_stdout_and_stderr_are_captured_separately_on_failure() {
        let step = run_host(
            &shell("printf 'partial setup'; printf 'denied' >&2; exit 7", &[]),
            Duration::from_secs(2),
            std::future::pending(),
        )
        .await;
        assert!(!step.success);
        assert_eq!(step.exit_code, Some(7));
        assert_eq!(step.stdout, "partial setup");
        assert_eq!(step.stderr, "denied");
    }

    #[tokio::test]
    async fn noisy_host_is_bounded_and_stopped() {
        let step = run_host(
            &shell("exec /usr/bin/yes synthetic", &[]),
            Duration::from_secs(2),
            std::future::pending(),
        )
        .await;
        assert!(!step.success);
        assert!(step.error.unwrap().contains("64 KiB"));
        assert!(step.stdout_truncated);
        assert!(!step.stdout.is_empty());
        assert!(step.stdout.len() <= MAX_OUTPUT as usize);
    }

    #[tokio::test]
    async fn cancellation_captures_output_written_before_any_pipe_read() {
        let temp = tempfile::tempdir().unwrap();
        let ready = temp.path().join("ready");
        let watched = ready.clone();
        let step = run_host(
            &shell(
                "printf 'setup started'; printf 'awaiting native setup' >&2; : > \"$1\"; exec /bin/sleep 30",
                &[ready.to_str().unwrap()],
            ),
            Duration::from_secs(30),
            async move {
                // The ready file follows both markers. Blocking the thread without yielding to
                // the runtime resolves the biased select before its read branch is ever polled.
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while !watched.exists() {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "fixture never wrote its markers"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            },
        )
        .await;
        assert!(!step.success);
        assert!(step.cancelled);
        assert!(step.error.unwrap().contains("interrupted"));
        assert_eq!(step.stdout, "setup started");
        assert_eq!(step.stderr, "awaiting native setup");
        assert!(!step.stdout_truncated);
        assert!(!step.stderr_truncated);
    }

    #[tokio::test]
    async fn killed_output_drain_is_bounded_when_pipes_stay_open() {
        use tokio::io::AsyncWriteExt;
        let (mut stdout_writer, stdout_reader) = tokio::io::duplex(1024);
        let (mut stderr_writer, stderr_reader) = tokio::io::duplex(1024);
        stdout_writer.write_all(b"setup started").await.unwrap();
        stderr_writer.write_all(b"awaiting").await.unwrap();
        let mut stdout_bytes = Vec::new();
        let mut stderr_bytes = Vec::new();
        // The writers stay alive across the drain, so neither reader can see EOF.
        tokio::time::timeout(
            Duration::from_secs(5),
            drain_killed_output(
                stdout_reader,
                &mut stdout_bytes,
                stderr_reader,
                &mut stderr_bytes,
                Duration::from_millis(50),
            ),
        )
        .await
        .expect("drain must not wait for EOF");
        assert_eq!(stdout_bytes, b"setup started");
        assert_eq!(stderr_bytes, b"awaiting");
        drop((stdout_writer, stderr_writer));
    }

    #[tokio::test]
    async fn setup_deadline_kills_only_its_owned_process_group() {
        let temp = tempfile::tempdir().unwrap();
        let pids = temp.path().join("pids");
        let step = run_host(&shell(
            "printf 'setup started'; printf 'awaiting native setup' >&2; printf '%s\\n' \"$$\" > \"$1\"; /bin/sleep 30 & printf '%s\\n' \"$!\" >> \"$1\"; wait",
            &[pids.to_str().unwrap()],
        ), Duration::from_millis(250), std::future::pending()).await;
        assert!(!step.success);
        assert!(step.error.unwrap().contains("exceeded"));
        assert_eq!(step.stdout, "setup started");
        assert_eq!(step.stderr, "awaiting native setup");
        for pid in fs::read_to_string(pids).unwrap().lines() {
            let mut stopped = false;
            for _ in 0..100 {
                let output = std::process::Command::new("/bin/ps")
                    .args(["-o", "stat=", "-p", pid])
                    .output()
                    .unwrap();
                assert!(
                    output.stderr.is_empty()
                        && (output.status.success() || output.status.code() == Some(1)),
                    "process inspection failed: {:?}",
                    output
                );
                let state = String::from_utf8_lossy(&output.stdout);
                if state.trim().is_empty() || state.trim().starts_with('Z') {
                    stopped = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(stopped, "native setup process {pid} still executing");
        }
    }
}
