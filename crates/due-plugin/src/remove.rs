//! Remove the managed plugin from the selected hosts and delete its package.

use std::{
    fs,
    future::Future,
    io,
    path::{Path, PathBuf},
};

use serde::Serialize;

use super::{
    Action, HOST_TIMEOUT, HookPlan, Host, HostCommand, InstallLock, MARKER, MARKETPLACE, Metadata,
    PLUGIN_ID, Plan, ResolvedHost, Result, Selection, Step, acquire_lock, directory, installed,
    list_plugins, managed_paths, missing_bundle_files, registered, resolve_hosts, run_host,
    unavailable, validate_tree, write_metadata,
};

/// Inputs for removing the bundled delegate plugin.
pub struct UninstallOptions {
    /// Preview the plan without writes or native host commands.
    pub dry_run: bool,
    /// Select the hosts to remove the plugin from.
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

/// What happened to the plugin and marketplace registration in one host.
///
/// Each outcome is `removed`, `absent`, `failed` or `not_attempted`, or
/// `planned` in a dry run, which starts no host command.
#[derive(Serialize)]
pub struct HostRemoval {
    /// Selected host name.
    pub host: String,
    /// Outcome for the installed plugin.
    pub plugin: &'static str,
    /// Outcome for the marketplace registration.
    pub marketplace: &'static str,
    /// Outcome for the managed Codex user hook.
    pub hook: &'static str,
    /// Diagnostic, if this host was not fully uninstalled.
    pub error: Option<String>,
}

impl HostRemoval {
    fn done(&self) -> bool {
        self.error.is_none()
            && [self.plugin, self.marketplace]
                .iter()
                .all(|outcome| matches!(*outcome, "removed" | "absent"))
    }
}

/// What happened to the managed marketplace directory.
#[derive(Serialize)]
pub struct DirectoryOutcome {
    /// Managed marketplace directory.
    pub path: PathBuf,
    /// `removed`, `kept`, `absent` or `failed`; a dry run reports
    /// `would_remove` or `would_keep` instead of `removed` or `kept`.
    pub status: &'static str,
    /// Why the directory was kept or could not be removed.
    pub reason: Option<String>,
}

/// Versioned removal receipt returned for dry runs and applications.
#[derive(Serialize)]
pub struct UninstallReport {
    schema_version: u32,
    cli_version: String,
    /// Outcome used by the CLI and JSON receipt: `planned`, `uninstalled`,
    /// `partial_uninstall`, `not_ready` or `cancelled`.
    pub status: &'static str,
    /// Prepared plan, if one could be built.
    pub plan: Option<Plan>,
    /// Result for each selected host, in execution order.
    pub hosts: Vec<HostRemoval>,
    /// Result for the managed directory, once the plan is ready.
    pub directory: Option<DirectoryOutcome>,
    /// Whether the package being removed predates files in the current bundle.
    pub update_available: bool,
    files_removed: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files_written: Vec<PathBuf>,
    completed_steps: Vec<Step>,
    skipped_steps: Vec<HostCommand>,
    /// Failed native steps, at most one for each host.
    pub failed_steps: Vec<Step>,
    /// Diagnostic, if available.
    pub error: Option<String>,
}

impl UninstallReport {
    /// Build a removal receipt for an error encountered before planning.
    pub fn not_ready(cli_version: &str, error: Option<String>) -> Self {
        Self {
            schema_version: 1,
            cli_version: cli_version.into(),
            status: "not_ready",
            plan: None,
            hosts: Vec::new(),
            directory: None,
            update_available: false,
            files_removed: Vec::new(),
            files_written: Vec::new(),
            completed_steps: Vec::new(),
            skipped_steps: Vec::new(),
            failed_steps: Vec::new(),
            error,
        }
    }
}

/// The managed directory as planning found it.
struct Package {
    /// Metadata of a managed, nonempty directory.
    metadata: Option<Metadata>,
    exists: bool,
}

fn plan(args: &UninstallOptions) -> Result<(Plan, Package, Vec<ResolvedHost>)> {
    let root = directory(args.install_dir.as_deref())?;
    let mut plan = Plan {
        ready: true,
        install_dir: root.clone(),
        binary: None,
        binary_warning: None,
        files: Vec::new(),
        files_removed: Vec::new(),
        marker_update: None,
        codex_hooks: None,
        codex_hook_unmanaged: None,
        commands: Vec::new(),
        issues: Vec::new(),
    };
    let mut found = Package {
        metadata: None,
        exists: fs::symlink_metadata(&root).is_ok(),
    };
    match validate_tree(&root, false) {
        Err(error) => plan.issues.push(error),
        Ok(Some(metadata)) => {
            plan.files = managed_paths(&root, metadata.bundle)
                .filter(|path| path.exists())
                .collect();
            if args.host != Host::Claude {
                match HookPlan::prepare(&root, metadata.codex_hook.as_ref(), None) {
                    Ok(hook) => plan.codex_hooks = hook.change,
                    Err(error) => plan.issues.push(error),
                }
            }
            found.metadata = Some(metadata);
        }
        Ok(None) => {}
    }
    let selection = Selection {
        host: args.host,
        install_dir: args.install_dir.as_deref(),
        claude_bin: args.claude_bin.as_deref(),
        codex_bin: args.codex_bin.as_deref(),
    };
    let hosts = resolve_hosts(&selection)?;
    let hook_only_fallback = found
        .metadata
        .as_ref()
        .is_some_and(|metadata| metadata.codex_hook.is_some())
        && hosts
            .iter()
            .any(|host| host.name == "codex" && !host.available);
    for host in &hosts {
        if !host.available {
            if !hook_only_fallback {
                plan.issues.push(unavailable(host));
            }
            continue;
        }
        let claude = host.name == "claude";
        let mut uninstall = vec![
            "plugin",
            if claude { "uninstall" } else { "remove" },
            PLUGIN_ID,
            "--json",
        ];
        let mut remove = vec!["plugin", "marketplace", "remove", MARKETPLACE, "--json"];
        if claude {
            uninstall.extend(["--scope", "user"]);
            remove.extend(["--scope", "user"]);
        }
        // The marketplace is inspected first, so a `due-local` registered at
        // another location stops this host before anything is removed.
        for (action, args) in [
            (
                Action::InspectMarketplace,
                vec!["plugin", "marketplace", "list", "--json"],
            ),
            (Action::InspectPlugins, list_plugins(host)),
            (Action::Uninstall, uninstall),
            (Action::RemoveMarketplace, remove),
        ] {
            plan.commands.push(host.command(action, &args));
        }
    }
    plan.ready = plan.issues.is_empty();
    Ok((plan, found, hosts))
}

/// Hosts still recorded as using the directory once `done` are uninstalled.
/// `None` means the metadata predates host tracking.
fn remaining(metadata: &Metadata, done: &[&str]) -> Option<Vec<String>> {
    metadata.hosts.as_ref().map(|hosts| {
        hosts
            .iter()
            .filter(|host| !done.contains(&host.as_str()))
            .cloned()
            .collect()
    })
}

/// Why the directory outlives an uninstall of `done`, or `None` to remove it.
fn keep_reason(host: Host, found: &Package, done: &[&str]) -> Option<String> {
    let Some(metadata) = &found.metadata else {
        return Some("it has no Due install metadata".into());
    };
    if host == Host::Both {
        return None;
    }
    if host == Host::Claude && metadata.codex_hook.is_some() {
        return Some("the managed Codex hook still uses its metadata".into());
    }
    match remaining(metadata, done) {
        Some(users) if users.is_empty() => None,
        Some(users) => Some(format!(
            "{} is still recorded as using it",
            users.join(" and ")
        )),
        None => Some(
            "its metadata does not record which hosts use it; uninstall both hosts to remove it"
                .into(),
        ),
    }
}

/// Deletes the managed files, then the directories they leave empty. Nothing
/// outside the package list is deleted, so an unexpected entry stops removal.
fn remove_package(
    root: &Path,
    lock: Option<InstallLock>,
    removed: &mut Vec<PathBuf>,
) -> Result<()> {
    let metadata = validate_tree(root, lock.is_some())?
        .ok_or_else(|| "managed package disappeared during removal".to_owned())?;
    let marker = root.join(MARKER);
    let files: Vec<PathBuf> = managed_paths(root, metadata.bundle)
        .filter(|path| path != &marker)
        .collect();
    for path in &files {
        match fs::remove_file(path) {
            Ok(()) => removed.push(path.clone()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    let mut directories: Vec<&Path> = files
        .iter()
        .flat_map(|path| path.ancestors().skip(1))
        .filter(|dir| *dir != root && dir.starts_with(root))
        .collect();
    // Deepest first, so each directory is empty by the time it is removed.
    directories.sort_by(|a, b| (b.components().count(), b).cmp(&(a.components().count(), a)));
    directories.dedup();
    for dir in directories {
        match fs::remove_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", dir.display())),
        }
    }
    fs::remove_file(&marker).map_err(|error| format!("{}: {error}", marker.display()))?;
    removed.push(marker);
    drop(lock);
    fs::remove_dir(root).map_err(|error| format!("{}: {error}", root.display()))?;
    Ok(())
}

/// Preview or remove the managed plugin and return the versioned removal report.
///
/// Each selected host is inspected, the plugin is uninstalled where it is
/// installed, and the `due-local` marketplace is removed where it is
/// registered at the managed directory. A host that fails does not stop the
/// next one. The managed directory is deleted once every selected host is
/// uninstalled and no other host is recorded as using it.
///
/// The cancellation factory is called after successful planning and before
/// any host command. A dry run never calls it.
pub async fn uninstall<F>(
    args: &UninstallOptions,
    cancellation: impl FnOnce() -> io::Result<F>,
) -> UninstallReport
where
    F: Future<Output = ()>,
{
    let mut report = UninstallReport::not_ready(&args.cli_version, None);
    let (plan, mut found, hosts) = match plan(args) {
        Ok(planned) => planned,
        Err(error) => {
            report.error = Some(error);
            return report;
        }
    };
    let root = plan.install_dir.clone();
    report.update_available = found
        .metadata
        .as_ref()
        .is_some_and(|metadata| missing_bundle_files(&root, metadata));
    let ready = plan.ready;
    let commands = plan.commands.clone();
    report.plan = Some(plan);
    if !ready {
        return report;
    }
    if args.dry_run {
        report.status = "planned";
        report.hosts = hosts
            .iter()
            .map(|host| {
                let native = if host.available {
                    "planned"
                } else {
                    "not_attempted"
                };
                HostRemoval {
                    host: host.name.into(),
                    plugin: native,
                    marketplace: native,
                    hook: if host.name == "codex" {
                        "planned"
                    } else {
                        "not_attempted"
                    },
                    error: (!host.available).then(|| unavailable(host)),
                }
            })
            .collect();
        report.directory = Some(if !found.exists {
            DirectoryOutcome {
                path: root,
                status: "absent",
                reason: None,
            }
        } else {
            let available: Vec<_> = hosts
                .iter()
                .filter(|host| host.available)
                .map(|host| host.name)
                .collect();
            let reason = if available.len() != hosts.len() {
                Some("a selected host CLI is unavailable".into())
            } else {
                keep_reason(args.host, &found, &available)
            };
            if reason.is_some() {
                let plan = report.plan.as_mut().expect("prepared plan");
                plan.files.clear();
                if found.metadata.as_ref().is_some_and(|metadata| {
                    remaining(metadata, &available) != metadata.hosts
                        || (args.host != Host::Claude && metadata.codex_hook.is_some())
                }) {
                    plan.marker_update = Some(root.join(MARKER));
                }
            }
            DirectoryOutcome {
                path: root,
                status: if reason.is_some() {
                    "would_keep"
                } else {
                    "would_remove"
                },
                reason,
            }
        });
        return report;
    }
    let cancel = match cancellation() {
        Ok(cancel) => cancel,
        Err(error) => {
            report.error = Some(format!("register removal cancellation: {error}"));
            return report;
        }
    };
    tokio::pin!(cancel);
    let lock = if found.metadata.is_some() {
        match acquire_lock(&root) {
            Ok(lock) => Some(lock),
            Err(error) => {
                report.error = Some(error);
                return report;
            }
        }
    } else {
        None
    };
    let hook = (|| {
        found.metadata = validate_tree(&root, lock.is_some())?;
        if lock.is_none() && found.metadata.is_some() {
            return Err("managed package appeared during removal; retry the command".into());
        }
        if args.host == Host::Claude {
            return Ok(None);
        }
        let previous = found
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.codex_hook.as_ref());
        HookPlan::prepare(&root, previous, None).map(Some)
    })();
    let mut hook = match hook {
        Ok(hook) => hook,
        Err(error) => {
            report.error = Some(error);
            return report;
        }
    };
    let mut clear_hook_record = false;
    let mut cancelled = false;
    for host in &hosts {
        let mut result = HostRemoval {
            host: host.name.into(),
            plugin: "not_attempted",
            marketplace: "not_attempted",
            hook: "not_attempted",
            error: (!host.available).then(|| unavailable(host)),
        };
        let mut marketplace_present = false;
        let mut plugin_present = false;
        for command in commands.iter().filter(|c| c.host == host.name) {
            if cancelled {
                break;
            }
            match command.action {
                Action::Uninstall if !plugin_present => {
                    result.plugin = "absent";
                    report.skipped_steps.push(command.clone());
                    continue;
                }
                Action::RemoveMarketplace if !marketplace_present => {
                    result.marketplace = "absent";
                    report.skipped_steps.push(command.clone());
                    continue;
                }
                _ => {}
            }
            let mut step = run_host(command, HOST_TIMEOUT, cancel.as_mut()).await;
            if step.success {
                let observation = match command.action {
                    Action::InspectMarketplace => {
                        registered(&step, &root).map(|present| marketplace_present = present)
                    }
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
                match command.action {
                    Action::Uninstall => result.plugin = "failed",
                    Action::RemoveMarketplace => result.marketplace = "failed",
                    _ => {}
                }
                cancelled = step.cancelled;
                result.error = step.error.clone();
                report.failed_steps.push(step);
                break;
            }
            match command.action {
                Action::Uninstall => result.plugin = "removed",
                Action::RemoveMarketplace => result.marketplace = "removed",
                _ => {}
            }
            report.completed_steps.push(step);
        }
        if host.name == "codex" && !cancelled && (result.done() || !host.available) {
            let mut hook = hook.take().expect("Codex hook preflight");
            match hook.apply_for_uninstall() {
                Ok(()) => {
                    clear_hook_record = true;
                    result.hook = if hook.change.is_some() {
                        "removed"
                    } else {
                        "absent"
                    };
                    if let Some(change) = hook.change {
                        if change.action == "delete" {
                            report.files_removed.push(change.path);
                        } else {
                            report.files_written.push(change.path);
                        }
                    }
                }
                Err(error) => {
                    result.hook = "failed";
                    if let Some(native) = &mut result.error {
                        native.push_str(&format!(". {error}"));
                    } else {
                        result.error = Some(error);
                    }
                }
            }
        }
        report.hosts.push(result);
    }
    let done: Vec<&str> = report
        .hosts
        .iter()
        .filter(|host| host.done())
        .map(|host| host.host.as_str())
        .collect();
    let complete = done.len() == hosts.len();
    let mut directory = DirectoryOutcome {
        path: root.clone(),
        status: "kept",
        reason: None,
    };
    if !found.exists {
        directory.status = "absent";
    } else if !complete {
        directory.reason = Some("a selected host was not fully uninstalled".into());
    } else if let Some(reason) = keep_reason(args.host, &found, &done) {
        directory.reason = Some(reason);
    } else {
        match remove_package(&root, lock, &mut report.files_removed) {
            Ok(()) => directory.status = "removed",
            Err(error) => {
                directory.status = "failed";
                directory.reason = Some(error);
            }
        }
        report.status = if directory.status == "removed" {
            "uninstalled"
        } else {
            "partial_uninstall"
        };
        report.directory = Some(directory);
        return report;
    }
    // The directory stays, so its metadata drops the hosts that no longer use it.
    if let Some(metadata) = &mut found.metadata {
        let users = remaining(metadata, &done);
        let hook_removed = clear_hook_record && metadata.codex_hook.take().is_some();
        if users != metadata.hosts || hook_removed {
            metadata.hosts = users;
            match write_metadata(&root, metadata) {
                Ok(()) => report.files_written.push(root.join(MARKER)),
                Err(error) => report.error = Some(format!("record host removal: {error}")),
            }
        }
    }
    report.status = if cancelled {
        "cancelled"
    } else if complete && report.error.is_none() {
        "uninstalled"
    } else {
        "partial_uninstall"
    };
    if report.status == "partial_uninstall" && report.error.is_none() {
        report.error = Some("Earlier successful host steps remain applied. Inspect the failed steps before re-running the uninstall.".into());
    }
    report.directory = Some(directory);
    report
}
