//! Remove the managed plugin from the selected hosts and delete its package.

use std::{
    fs,
    future::Future,
    io,
    path::{Path, PathBuf},
};

use serde::Serialize;

use super::{
    Action, HOST_TIMEOUT, Host, HostCommand, InstallLock, MARKER, MARKETPLACE, Metadata, PLUGIN_ID,
    Plan, Result, Selection, Step, acquire_lock, directory, installed, list_plugins,
    missing_bundle_files, package, read_metadata, registered, resolve_hosts, run_host, unavailable,
    validate_tree, write_metadata,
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
    /// Diagnostic, if this host was not fully uninstalled.
    pub error: Option<String>,
}

impl HostRemoval {
    fn done(&self) -> bool {
        [self.plugin, self.marketplace]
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

fn plan(args: &UninstallOptions) -> Result<(Plan, Package)> {
    let root = directory(args.install_dir.as_deref())?;
    let mut plan = Plan {
        ready: true,
        install_dir: root.clone(),
        binary: None,
        files: Vec::new(),
        commands: Vec::new(),
        issues: Vec::new(),
    };
    let mut found = Package {
        metadata: None,
        exists: fs::symlink_metadata(&root).is_ok(),
    };
    match validate_tree(&root, false) {
        Err(error) => plan.issues.push(error),
        Ok(()) if root.join(MARKER).exists() => {
            found.metadata = Some(read_metadata(&root)?);
            plan.files = package()
                .iter()
                .map(|(name, _)| root.join(name))
                .chain([root.join(MARKER)])
                .filter(|path| path.exists())
                .collect();
        }
        Ok(()) => {}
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
            (Action::InspectPlugins, list_plugins(&host)),
            (Action::Uninstall, uninstall),
            (Action::RemoveMarketplace, remove),
        ] {
            plan.commands.push(host.command(action, &args));
        }
    }
    plan.ready = plan.issues.is_empty();
    Ok((plan, found))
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
    validate_tree(root, lock.is_some())?;
    let files: Vec<PathBuf> = package()
        .iter()
        .map(|(name, _)| root.join(name))
        .chain([root.join(MARKER)])
        .collect();
    for path in &files {
        match fs::remove_file(path) {
            Ok(()) => removed.push(path.clone()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    drop(lock);
    let mut directories: Vec<&Path> = files
        .iter()
        .flat_map(|path| path.ancestors().skip(1))
        .filter(|dir| dir.starts_with(root))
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
    let (plan, found) = match plan(args) {
        Ok(planned) => planned,
        Err(error) => {
            report.error = Some(error);
            return report;
        }
    };
    let root = plan.install_dir.clone();
    report.update_available = found.metadata.is_some() && missing_bundle_files(&root);
    let ready = plan.ready;
    let commands = plan.commands.clone();
    report.plan = Some(plan);
    let mut names: Vec<&str> = Vec::new();
    for command in &commands {
        if names.last() != Some(&command.host.as_str()) {
            names.push(&command.host);
        }
    }
    if !ready {
        return report;
    }
    if args.dry_run {
        report.status = "planned";
        report.hosts = names
            .iter()
            .map(|name| HostRemoval {
                host: (*name).into(),
                plugin: "planned",
                marketplace: "planned",
                error: None,
            })
            .collect();
        report.directory = Some(if !found.exists {
            DirectoryOutcome {
                path: root,
                status: "absent",
                reason: None,
            }
        } else {
            let reason = keep_reason(args.host, &found, &names);
            if reason.is_some() {
                // A kept directory loses no files, so the preview lists none.
                report.plan.as_mut().expect("prepared plan").files.clear();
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
    let mut cancelled = false;
    for name in &names {
        let mut result = HostRemoval {
            host: (*name).into(),
            plugin: "not_attempted",
            marketplace: "not_attempted",
            error: None,
        };
        let mut marketplace_present = false;
        let mut plugin_present = false;
        for command in commands.iter().filter(|c| c.host == *name) {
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
        report.hosts.push(result);
    }
    let done: Vec<&str> = report
        .hosts
        .iter()
        .filter(|host| host.done())
        .map(|host| host.host.as_str())
        .collect();
    let complete = done.len() == names.len();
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
    if let Some(metadata) = &found.metadata {
        let users = remaining(metadata, &done);
        if users != metadata.hosts
            && let Err(error) = write_metadata(&root, &metadata.cli_version, &users)
        {
            report.error = Some(format!("record host removal: {error}"));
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
        report.error = Some("Earlier successful host steps remain applied. Inspect the failed steps before re-running the uninstall; host policy and credentials were not changed by Due.".into());
    }
    report.directory = Some(directory);
    report
}
