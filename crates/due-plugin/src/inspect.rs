//! Report where the managed plugin is installed, without changing anything.

use std::{
    fs,
    future::Future,
    io,
    path::{Path, PathBuf},
};

use serde::Serialize;
use serde_json::Value;

use super::{
    Action, CLAUDE_HOOKS, CODEX_MANIFEST, HOST_TIMEOUT, Host, LEGACY_MANIFEST, MANIFEST,
    MCP_CONFIG, Metadata, PackageInputs, ResolvedHost, Selection, Step, codex_file, directory,
    hooks::{self, HookStatus},
    installed, list_plugins, missing_bundle_files, registration, resolve_hosts, run_host,
    validate_tree,
};

/// Inputs for inspecting the bundled delegate plugin.
pub struct StatusOptions {
    /// Report local package information without starting a host.
    pub dry_run: bool,
    /// Select the hosts to inspect.
    pub host: Host,
    /// Override the managed marketplace directory.
    pub install_dir: Option<PathBuf>,
    /// Override the Claude Code executable.
    pub claude_bin: Option<PathBuf>,
    /// Override the Codex executable.
    pub codex_bin: Option<PathBuf>,
    /// Current Due executable for package comparison and hook inspection.
    pub due_binary: Option<PathBuf>,
    /// Version of the Due executable represented by the report.
    pub cli_version: String,
}

/// The plugin as one host reports it.
#[derive(Serialize)]
pub struct HostStatus {
    /// Selected host name.
    pub host: String,
    /// Host executable that was, or would have been, started.
    pub executable: PathBuf,
    /// `installed`, `not_installed`, `unavailable` when the host CLI was not
    /// found, or `unknown` when the host could not be inspected.
    pub state: &'static str,
    /// Installed plugin version, as the host reports it.
    pub version: Option<String>,
    /// Whether the host has the installed plugin enabled.
    pub enabled: Option<bool>,
    /// `registered` at the managed directory, `elsewhere`, `absent`, or `unknown`.
    pub marketplace: &'static str,
    /// Location the host records for the `due-local` marketplace.
    pub marketplace_path: Option<PathBuf>,
    /// Whether the managed plugin declares the optional MCP server. For Codex,
    /// true means the installed plugin declares a server Codex would load.
    /// When `mcp_config` is `"overrides_plugin"`, Codex uses the
    /// `[mcp_servers.due]` config entry instead. The override does not change this field.
    pub mcp: bool,
    /// Codex config observation when a Due override exists or inspection is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_config: Option<CodexMcpConfig>,
    /// Whether the SessionStart hook is present, or null when it is unknown.
    pub hook: Option<bool>,
    /// Whether a present hook belongs to Due.
    pub hook_managed: Option<bool>,
    /// For a present Codex hook, Due reports installation without inspecting trust.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_trust: Option<&'static str>,
    /// Why the hook could not be inspected.
    pub hook_error: Option<String>,
    /// Diagnostic, if the host could not be inspected.
    pub error: Option<String>,
}

/// Result of checking Codex config.toml for a Due server override.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexMcpConfig {
    /// The user-configured Due server takes precedence.
    OverridesPlugin,
    /// The file could not be located or read.
    Unreadable,
    /// The file contains invalid UTF-8 or TOML.
    Invalid,
}

fn codex_mcp_config() -> Option<CodexMcpConfig> {
    let path = match codex_file("config.toml") {
        Ok(path) => path,
        Err(_) => return Some(CodexMcpConfig::Unreadable),
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(_) => return Some(CodexMcpConfig::Unreadable),
    };
    let Ok(config) = std::str::from_utf8(&bytes) else {
        return Some(CodexMcpConfig::Invalid);
    };
    match config.parse::<toml::Table>() {
        Ok(table) => table
            .get("mcp_servers")
            .and_then(|servers| servers.get("due"))
            .is_some_and(toml::Value::is_table)
            .then_some(CodexMcpConfig::OverridesPlugin),
        Err(_) => Some(CodexMcpConfig::Invalid),
    }
}

fn read_manifest(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn codex_declares_mcp(root: &Path) -> bool {
    !root.join(LEGACY_MANIFEST).exists()
        && read_manifest(&root.join(CODEX_MANIFEST))
            .is_some_and(|manifest| manifest["mcpServers"] == "./.mcp.json")
        && read_manifest(&root.join(MCP_CONFIG)).is_some_and(|config| {
            let server = &config["mcpServers"]["due"];
            server["type"] == "stdio"
                && server["command"]
                    .as_str()
                    .is_some_and(|command| !command.is_empty())
        })
}

/// The managed marketplace directory on disk.
#[derive(Serialize)]
pub struct PackageStatus {
    /// Managed marketplace directory.
    pub install_dir: PathBuf,
    /// `present`, `absent`, or `unmanaged` when the directory is not a valid Due package.
    pub state: &'static str,
    /// Plugin version in the package's manifest.
    pub version: Option<String>,
    /// Version of the Due executable that wrote the package.
    pub cli_version: Option<String>,
    /// Advisory about the installed package's recorded Due executable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_warning: Option<String>,
    /// Whether the installed version differs, files are missing or a legacy manifest remains.
    pub update_available: bool,
    /// Why the directory is not a valid Due package.
    pub error: Option<String>,
}

/// Versioned inspection report.
#[derive(Serialize)]
pub struct StatusReport {
    schema_version: u32,
    cli_version: String,
    /// `reported` when every selected host was inspected or is unavailable,
    /// `planned` when host inspection is skipped, `incomplete` when inspection
    /// failed, `not_ready` or `cancelled`.
    pub status: &'static str,
    /// Base version in the bundled source manifest.
    pub bundled_version: String,
    /// Version this executable would install with the package's current options.
    /// Unknown when the comparison needs an unavailable executable path.
    pub expected_version: Option<String>,
    /// Managed directory, once its path is resolved.
    pub package: Option<PackageStatus>,
    /// Result for each selected host.
    pub hosts: Vec<HostStatus>,
    /// Diagnostic, if available.
    pub error: Option<String>,
}

impl StatusReport {
    /// Build an inspection report for an error encountered before inspection.
    pub fn not_ready(cli_version: &str, error: Option<String>) -> Self {
        Self {
            schema_version: 1,
            cli_version: cli_version.into(),
            status: "not_ready",
            bundled_version:
                serde_json::from_str::<Value>(MANIFEST).expect("bundled manifest")["version"]
                    .as_str()
                    .expect("bundled version")
                    .to_owned(),
            expected_version: None,
            package: None,
            hosts: Vec::new(),
            error,
        }
    }
}

fn installed_inputs(root: &Path, metadata: &Metadata) -> PackageInputs {
    let mcp = metadata
        .bundle
        .mcp
        .then(|| {
            read_manifest(&root.join(MCP_CONFIG))?["mcpServers"]["due"]["command"]
                .as_str()
                .map(PathBuf::from)
        })
        .flatten();
    PackageInputs {
        mcp,
        claude_hook: metadata
            .bundle
            .claude_hook
            .then(|| fs::read(root.join(CLAUDE_HOOKS)).ok())
            .flatten(),
        codex_hook: metadata
            .codex_hook
            .as_ref()
            .map(|record| record.entry.clone()),
    }
}

fn package_status(install_dir: PathBuf, cli_version: &str) -> (PackageStatus, Option<Metadata>) {
    let mut status = PackageStatus {
        install_dir,
        state: "absent",
        version: None,
        cli_version: None,
        binary_warning: None,
        update_available: false,
        error: None,
    };
    let root = &status.install_dir;
    let metadata = match validate_tree(root, false) {
        Ok(Some(metadata)) => {
            status.state = "present";
            status.update_available =
                root.join(LEGACY_MANIFEST).exists() || missing_bundle_files(root, &metadata);
            status.cli_version = Some(metadata.cli_version.clone());
            status.version = read_manifest(&root.join(CODEX_MANIFEST))
                .and_then(|manifest| manifest["version"].as_str().map(str::to_owned));
            status.binary_warning =
                installed_inputs(root, &metadata).warning(cli_version, Some(&metadata));
            Some(metadata)
        }
        Ok(None) => None,
        Err(error) => {
            status.state = "unmanaged";
            status.error = Some(error);
            None
        }
    };
    (status, metadata)
}

fn failure(step: &Step) -> String {
    let detail = step.stderr.trim();
    let error = step
        .error
        .as_deref()
        .unwrap_or("native plugin command failed");
    if detail.is_empty() {
        error.to_owned()
    } else {
        format!("{error}: {detail}")
    }
}

/// Inspect the selected hosts and the managed directory.
///
/// Only the hosts' read-only listing commands are started, and no file is
/// written. The cancellation factory is called once the hosts are resolved.
pub async fn status<F>(
    args: &StatusOptions,
    cancellation: impl FnOnce() -> io::Result<F>,
) -> StatusReport
where
    F: Future<Output = ()>,
{
    let mut report = StatusReport::not_ready(&args.cli_version, None);
    let selection = Selection {
        host: args.host,
        install_dir: args.install_dir.as_deref(),
        claude_bin: args.claude_bin.as_deref(),
        codex_bin: args.codex_bin.as_deref(),
    };
    let prepared = directory(selection.install_dir)
        .and_then(|root| resolve_hosts(&selection).map(|hosts| (root, hosts)));
    let (root, hosts): (PathBuf, Vec<ResolvedHost>) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            report.error = Some(error);
            return report;
        }
    };
    let (mut installed_package, metadata) = package_status(root.clone(), &args.cli_version);
    let binary = args
        .due_binary
        .as_deref()
        .filter(|path| path.to_str().is_some());
    let options = metadata.as_ref().map(|m| m.bundle).unwrap_or_default();
    let codex_hook = metadata.as_ref().is_some_and(|m| m.codex_hook.is_some());
    let inputs = if options.mcp || options.claude_hook || codex_hook {
        binary.map(|binary| PackageInputs::current(options, binary, codex_hook))
    } else {
        Some(PackageInputs::default())
    };
    if let Some(inputs) = inputs {
        let (version, _) = inputs.package();
        installed_package.update_available |=
            metadata.is_some() && installed_package.version.as_ref() != Some(&version);
        report.expected_version = Some(version);
    }
    report.package = Some(installed_package);
    let cancel = if args.dry_run {
        None
    } else {
        match cancellation() {
            Ok(cancel) => Some(cancel),
            Err(error) => {
                report.error = Some(format!("register inspection cancellation: {error}"));
                return report;
            }
        }
    };
    tokio::pin!(cancel);
    report.status = if args.dry_run { "planned" } else { "reported" };
    for host in &hosts {
        let mut result = HostStatus {
            host: host.name.into(),
            executable: host.executable.clone(),
            state: "unknown",
            version: None,
            enabled: None,
            marketplace: "unknown",
            marketplace_path: None,
            mcp: false,
            mcp_config: None,
            hook_trust: None,
            hook: Some(false),
            hook_managed: Some(false),
            hook_error: None,
            error: None,
        };
        if report.status == "cancelled" {
            report.hosts.push(result);
            continue;
        }
        if !host.available {
            result.state = "unavailable";
        }
        let inspect = host.available && !args.dry_run;
        for (action, arguments) in [
            (Action::InspectPlugins, list_plugins(host)),
            (
                Action::InspectMarketplace,
                vec!["plugin", "marketplace", "list", "--json"],
            ),
        ]
        .into_iter()
        .filter(|_| inspect)
        {
            let step = run_host(
                &host.command(action, &arguments),
                HOST_TIMEOUT,
                cancel
                    .as_mut()
                    .as_pin_mut()
                    .expect("inspection cancellation"),
            )
            .await;
            let observation = if !step.success {
                Err(failure(&step))
            } else if action == Action::InspectPlugins {
                installed(&step).map(|found| match found {
                    Some(plugin) => {
                        result.state = "installed";
                        result.version = plugin.version;
                        result.enabled = plugin.enabled;
                    }
                    None => result.state = "not_installed",
                })
            } else {
                registration(&step, &root).map(|found| match found {
                    Some(market) => {
                        result.marketplace = if market.managed {
                            "registered"
                        } else {
                            "elsewhere"
                        };
                        result.marketplace_path = Some(market.path);
                    }
                    None => result.marketplace = "absent",
                })
            };
            if let Err(error) = observation {
                result.error = Some(error);
                report.status = if step.cancelled {
                    "cancelled"
                } else {
                    "incomplete"
                };
                break;
            }
        }
        if let Some(metadata) = &metadata {
            let managed = if args.dry_run {
                metadata
                    .hosts
                    .as_ref()
                    .is_some_and(|hosts| hosts.contains(&result.host))
            } else {
                result.state == "installed" && result.marketplace == "registered"
            };
            result.mcp = managed
                && metadata.bundle.mcp
                && if host.name == "codex" {
                    codex_declares_mcp(&root)
                } else {
                    root.join(MCP_CONFIG).is_file()
                };
            if host.name == "claude" {
                let hook =
                    managed && metadata.bundle.claude_hook && root.join(CLAUDE_HOOKS).is_file();
                result.hook = Some(hook);
                result.hook_managed = Some(hook);
            }
        }
        if host.name == "codex" && report.status != "cancelled" {
            if metadata
                .as_ref()
                .is_some_and(|metadata| metadata.bundle.mcp)
            {
                result.mcp_config = codex_mcp_config();
            }
            let record = metadata
                .as_ref()
                .and_then(|metadata| metadata.codex_hook.as_ref());
            match hooks::inspect(record, binary) {
                Ok(hook) => {
                    let present = !matches!(hook, HookStatus::Absent);
                    result.hook = Some(present);
                    result.hook_trust = present.then_some("not_checked");
                    result.hook_managed = Some(matches!(hook, HookStatus::Managed));
                }
                Err(error) => {
                    result.hook = None;
                    result.hook_managed = None;
                    result.hook_error = Some(error);
                    if !args.dry_run {
                        report.status = "incomplete";
                    }
                }
            }
        }
        report.hosts.push(result);
    }
    report
}
