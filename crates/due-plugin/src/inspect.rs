//! Report where the managed plugin is installed, without changing anything.

use std::{fs, future::Future, io, path::PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::{
    Action, HOST_TIMEOUT, Host, MANIFEST, MARKER, ResolvedHost, Selection, Step, directory,
    installed, list_plugins, missing_bundle_files, read_metadata, registration, resolve_hosts,
    run_host, validate_tree,
};

/// Inputs for inspecting the bundled delegate plugin.
pub struct StatusOptions {
    /// Select the hosts to inspect.
    pub host: Host,
    /// Override the managed marketplace directory.
    pub install_dir: Option<PathBuf>,
    /// Override the Claude Code executable.
    pub claude_bin: Option<PathBuf>,
    /// Override the Codex executable.
    pub codex_bin: Option<PathBuf>,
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
    /// `incomplete` when one could not be inspected, `not_ready` or `cancelled`.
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

fn package_status(install_dir: PathBuf) -> PackageStatus {
    let mut status = PackageStatus {
        install_dir,
        state: "absent",
        version: None,
        cli_version: None,
        update_available: false,
        error: None,
    };
    let root = &status.install_dir;
    if let Err(error) = validate_tree(root, false) {
        status.state = "unmanaged";
        status.error = Some(error);
    } else if root.join(MARKER).exists() {
        match read_metadata(root) {
            Ok(metadata) => {
                status.state = "present";
                status.update_available = missing_bundle_files(root);
                status.cli_version = Some(metadata.cli_version);
                status.version = fs::read(root.join("plugin/due/plugin.json"))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .and_then(|manifest| manifest["version"].as_str().map(str::to_owned));
            }
            Err(error) => {
                status.state = "unmanaged";
                status.error = Some(error);
            }
        }
    }
    status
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
    report.package = Some(package_status(root.clone()));
    let cancel = match cancellation() {
        Ok(cancel) => cancel,
        Err(error) => {
            report.error = Some(format!("register inspection cancellation: {error}"));
            return report;
        }
    };
    tokio::pin!(cancel);
    report.status = "reported";
    for host in &hosts {
        let mut result = HostStatus {
            host: host.name.into(),
            executable: host.executable.clone(),
            state: "unknown",
            version: None,
            enabled: None,
            marketplace: "unknown",
            marketplace_path: None,
            error: None,
        };
        if !host.available {
            result.state = "unavailable";
            report.hosts.push(result);
            continue;
        }
        if report.status == "cancelled" {
            report.hosts.push(result);
            continue;
        }
        for (action, arguments) in [
            (Action::InspectPlugins, list_plugins(host)),
            (
                Action::InspectMarketplace,
                vec!["plugin", "marketplace", "list", "--json"],
            ),
        ] {
            let step = run_host(
                &host.command(action, &arguments),
                HOST_TIMEOUT,
                cancel.as_mut(),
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
        report.hosts.push(result);
    }
    report
}
