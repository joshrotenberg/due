//! Report where the managed plugin is installed, without changing anything.

use std::{fs, future::Future, io, path::PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::{
    Action, CLAUDE_HOOKS, HOST_TIMEOUT, Host, MANIFEST, MCP_CONFIG, Metadata, ResolvedHost,
    Selection, Step, directory,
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
    /// Current Due executable, used to recognize a matching user-managed hook.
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
    /// Whether the managed plugin declares the optional MCP server.
    pub mcp: bool,
    /// Whether the SessionStart hook is present, or null when it is unknown.
    pub hook: Option<bool>,
    /// Whether a present hook belongs to Due.
    pub hook_managed: Option<bool>,
    /// Why the hook could not be inspected.
    pub hook_error: Option<String>,
    /// Diagnostic, if the host could not be inspected.
    pub error: Option<String>,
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
    /// Whether the installed package predates files in the current bundle.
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
    /// Plugin version bundled in this executable.
    pub bundled_version: String,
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
        let manifest: Value = serde_json::from_str(MANIFEST).expect("bundled manifest");
        Self {
            schema_version: 1,
            cli_version: cli_version.into(),
            status: "not_ready",
            bundled_version: manifest["version"].as_str().unwrap_or_default().into(),
            package: None,
            hosts: Vec::new(),
            error,
        }
    }
}

fn package_status(install_dir: PathBuf) -> (PackageStatus, Option<Metadata>) {
    let mut status = PackageStatus {
        install_dir,
        state: "absent",
        version: None,
        cli_version: None,
        update_available: false,
        error: None,
    };
    let root = &status.install_dir;
    let metadata = match validate_tree(root, false) {
        Ok(Some(metadata)) => {
            status.state = "present";
            status.update_available = missing_bundle_files(root, &metadata);
            status.cli_version = Some(metadata.cli_version.clone());
            status.version = fs::read(root.join("plugin/due/plugin.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|manifest| manifest["version"].as_str().map(str::to_owned));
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
    let (package, metadata) = package_status(root.clone());
    report.package = Some(package);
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
            result.mcp = managed && metadata.bundle.mcp && root.join(MCP_CONFIG).is_file();
            if host.name == "claude" {
                let hook =
                    managed && metadata.bundle.claude_hook && root.join(CLAUDE_HOOKS).is_file();
                result.hook = Some(hook);
                result.hook_managed = Some(hook);
            }
        }
        if host.name == "codex" && report.status != "cancelled" {
            let record = metadata
                .as_ref()
                .and_then(|metadata| metadata.codex_hook.as_ref());
            let binary = args
                .due_binary
                .as_deref()
                .filter(|path| path.to_str().is_some());
            match hooks::inspect(record, binary) {
                Ok(hook) => {
                    result.hook = Some(!matches!(hook, HookStatus::Absent));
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
