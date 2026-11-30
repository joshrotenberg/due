//! Command-line entry point and presentation for the bundled plugin commands.

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use clap::{Args, Subcommand, ValueEnum};
use due_plugin::{
    CodexMcpConfig, InstallOptions, Plan, Report, StatusOptions, StatusReport, UninstallOptions,
    UninstallReport,
};
use serde::Serialize;

use crate::cli::Output;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Host {
    Both,
    Claude,
    Codex,
}

impl From<Host> for due_plugin::Host {
    fn from(host: Host) -> Self {
        match host {
            Host::Both => Self::Both,
            Host::Claude => Self::Claude,
            Host::Codex => Self::Codex,
        }
    }
}

#[derive(Debug, Args)]
#[command(after_long_help = crate::help::PLUGIN)]
pub struct PluginArgs {
    #[command(subcommand)]
    pub command: PluginCommand,
}

#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// Install or update the bundled plugin in local agent hosts.
    #[command(after_long_help = crate::help::PLUGIN_INSTALL)]
    Install(InstallArgs),
    /// Remove the plugin and delete its package.
    #[command(after_long_help = crate::help::PLUGIN_UNINSTALL)]
    Uninstall(UninstallArgs),
    /// Report where the bundled plugin is installed and at which version.
    #[command(after_long_help = crate::help::PLUGIN_STATUS)]
    Status(StatusArgs),
}

/// Host and path selection shared by the plugin commands.
#[derive(Debug, Args)]
pub struct TargetArgs {
    /// Select local agent hosts.
    #[arg(
        long_help = "Select the hosts to manage. Use both, claude or codex. Select one host if \
        only that host is installed."
    )]
    #[arg(long, value_enum, default_value = "both", hide_possible_values = true)]
    pub host: Host,
    /// Managed package directory.
    #[arg(
        long_help = "Override the managed marketplace directory. Use the same value for install, \
        status and uninstall."
    )]
    #[arg(long, value_name = "DIR")]
    pub install_dir: Option<PathBuf>,
    /// Claude Code executable override.
    #[arg(long_help = "Use this executable for a nonstandard Claude Code installation.")]
    #[arg(long, value_name = "PATH")]
    pub claude_bin: Option<PathBuf>,
    /// Codex executable override.
    #[arg(long_help = "Use this executable for a nonstandard Codex installation.")]
    #[arg(long, value_name = "PATH")]
    pub codex_bin: Option<PathBuf>,
    /// Format.
    #[arg(long_help = "Choose a human-readable summary or one versioned JSON document.")]
    #[arg(long, value_enum, default_value = "text")]
    pub output: Output,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Preview setup offline.
    #[arg(
        long_help = "Resolve hosts and show the planned files and commands without writing files \
        or starting a host."
    )]
    #[arg(long)]
    pub dry_run: bool,
    /// Include the MCP server.
    #[arg(
        long_help = "Include the plugin's stdio MCP server. Requires a build with mcp-stdio. \
        See OPTIONAL INTEGRATIONS below."
    )]
    #[arg(long)]
    pub mcp: bool,
    /// Install SessionStart hooks.
    #[arg(
        long_help = "Install the selected hosts' SessionStart hooks, which give Recall the \
        current session ID. Requires a build with recall."
    )]
    #[arg(long)]
    pub hook: bool,
    #[command(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Args)]
pub struct UninstallArgs {
    /// Preview removal offline.
    #[arg(
        long_help = "Resolve hosts and show planned native commands and removals without changing \
        anything or starting a host."
    )]
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Preview status offline.
    #[arg(
        long_help = "Report local installation records and resolved paths without starting a \
        host."
    )]
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub target: TargetArgs,
}

pub async fn execute(args: PluginArgs) -> ExitCode {
    match args.command {
        PluginCommand::Install(args) => install(args).await,
        PluginCommand::Uninstall(args) => uninstall(args).await,
        PluginCommand::Status(args) => status(args).await,
    }
}

const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Writes one report as JSON or through `text`; a closed pipe is not reported.
fn present<T: Serialize>(
    output: Output,
    report: &T,
    text: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> bool {
    let outcome = (|| -> io::Result<()> {
        let mut out = io::stdout().lock();
        if matches!(output, Output::Json) {
            serde_json::to_writer(&mut out, report)?;
            writeln!(out)?;
        } else {
            text(&mut out)?;
        }
        out.flush()
    })();
    match outcome {
        Ok(()) => true,
        Err(error) => {
            if error.kind() != io::ErrorKind::BrokenPipe {
                let _ = writeln!(io::stderr(), "due: could not write plugin report: {error}");
            }
            false
        }
    }
}

fn exit(written: bool, status: &str, success: &[&str]) -> ExitCode {
    if !written {
        ExitCode::from(1)
    } else if success.contains(&status) {
        ExitCode::SUCCESS
    } else if status == "cancelled" {
        ExitCode::from(130)
    } else {
        ExitCode::from(1)
    }
}

fn write_plan(out: &mut dyn Write, plan: &Plan, removal: bool) -> io::Result<()> {
    writeln!(out, "Marketplace: {}", plan.install_dir.display())?;
    for path in &plan.files {
        let action = if removal { "remove" } else { "write" };
        writeln!(out, "  {action} file: {}", path.display())?;
    }
    for path in &plan.files_removed {
        writeln!(out, "  remove file: {}", path.display())?;
    }
    if let Some(path) = &plan.marker_update {
        writeln!(out, "  update marker: {}", path.display())?;
    }
    if let Some(hook) = &plan.codex_hooks {
        writeln!(
            out,
            "  {} Codex hooks file: {}",
            hook.action,
            hook.path.display()
        )?;
        if let Some(entry) = &hook.remove {
            writeln!(out, "    remove hooks.SessionStart group {entry}")?;
        }
        if let Some(entry) = &hook.add {
            writeln!(out, "    add hooks.SessionStart group {entry}")?;
        }
    }
    if let Some(path) = &plan.codex_hook_unmanaged {
        writeln!(
            out,
            "  matching Codex hook is present and user-managed at {}",
            path.display()
        )?;
    }
    for step in &plan.commands {
        writeln!(
            out,
            "  {:?} (conditional during {}; argv): {:?} {:?}",
            step.action,
            if removal { "removal" } else { "apply" },
            step.executable,
            step.args
        )?;
    }
    if let Some(warning) = &plan.binary_warning {
        writeln!(out, "  warning: {warning}")?;
    }
    for issue in &plan.issues {
        writeln!(out, "  issue: {issue}")?;
    }
    Ok(())
}

async fn install(args: InstallArgs) -> ExitCode {
    let target = args.target;
    let unavailable: Vec<_> = [
        (args.mcp && !cfg!(feature = "mcp-stdio"))
            .then_some("--mcp requires mcp-stdio. This build has no due mcp."),
        (args.hook && !cfg!(feature = "recall"))
            .then_some("--hook requires recall. This build has no due recall."),
    ]
    .into_iter()
    .flatten()
    .collect();
    let report = if !unavailable.is_empty() {
        Report::not_ready(CLI_VERSION, Some(unavailable.join("\n")))
    } else {
        match std::env::current_exe() {
            Ok(due_binary) => {
                let options = InstallOptions {
                    dry_run: args.dry_run,
                    mcp: args.mcp,
                    hook: args.hook,
                    host: target.host.into(),
                    install_dir: target.install_dir,
                    claude_bin: target.claude_bin,
                    codex_bin: target.codex_bin,
                    due_binary,
                    cli_version: CLI_VERSION.into(),
                };
                due_plugin::install(&options, crate::shutdown_signal).await
            }
            Err(error) => Report::not_ready(CLI_VERSION, Some(error.to_string())),
        }
    };
    let written = present(target.output, &report, |out| {
        writeln!(out, "Plugin setup: {}", report.status)?;
        if let Some(plan) = &report.plan {
            write_plan(out, plan, false)?;
        }
        if let Some(error) = &report.error {
            writeln!(out, "{error}")?;
        }
        if let Some(step) = &report.failed_step {
            writeln!(
                out,
                "Failed {} step: {:?}\n{}{}",
                step.command.host, step.error, step.stdout, step.stderr
            )?;
        }
        if matches!(report.status, "installed" | "planned") && !matches!(target.host, Host::Claude)
        {
            if args.mcp {
                writeln!(
                    out,
                    "A [mcp_servers.due] entry in Codex config.toml takes precedence over the plugin server."
                )?;
            }
            if args.hook {
                writeln!(
                    out,
                    "Trust the new or changed hook with /hooks in Codex before it runs."
                )?;
            }
        }
        writeln!(
            out,
            "Matching marketplace registrations are kept; existing Claude user plugins are updated.\nKeep due on PATH. Reload plugins or start a fresh host session after applying setup."
        )
    });
    exit(written, report.status, &["planned", "installed"])
}

async fn uninstall(args: UninstallArgs) -> ExitCode {
    let target = args.target;
    let options = UninstallOptions {
        dry_run: args.dry_run,
        host: target.host.into(),
        install_dir: target.install_dir,
        claude_bin: target.claude_bin,
        codex_bin: target.codex_bin,
        cli_version: CLI_VERSION.into(),
    };
    let report: UninstallReport = due_plugin::uninstall(&options, crate::shutdown_signal).await;
    let written = present(target.output, &report, |out| {
        writeln!(out, "Plugin removal: {}", report.status)?;
        if let Some(plan) = &report.plan {
            write_plan(out, plan, true)?;
        }
        for host in &report.hosts {
            write!(
                out,
                "{}: plugin {}, marketplace {}",
                host.host, host.plugin, host.marketplace
            )?;
            if host.host == "codex" {
                write!(out, ", hook {}", host.hook)?;
            }
            writeln!(out)?;
            if let Some(error) = &host.error {
                writeln!(out, "  {error}")?;
            }
        }
        if let Some(directory) = &report.directory {
            write!(out, "Directory: {}", directory.status)?;
            if let Some(reason) = &directory.reason {
                write!(out, " ({reason})")?;
            }
            writeln!(out)?;
        }
        if report.update_available {
            writeln!(out, "This package predates some of the bundled files.")?;
        }
        if let Some(error) = &report.error {
            writeln!(out, "{error}")?;
        }
        for step in &report.failed_steps {
            writeln!(
                out,
                "Failed {} step: {:?}\n{}{}",
                step.command.host, step.error, step.stdout, step.stderr
            )?;
        }
        writeln!(
            out,
            "The due executable is not removed. Reload plugins or start a fresh host session after removal."
        )
    });
    exit(written, report.status, &["planned", "uninstalled"])
}

async fn status(args: StatusArgs) -> ExitCode {
    let target = args.target;
    let options = StatusOptions {
        dry_run: args.dry_run,
        host: target.host.into(),
        install_dir: target.install_dir,
        claude_bin: target.claude_bin,
        codex_bin: target.codex_bin,
        due_binary: std::env::current_exe().ok(),
        cli_version: CLI_VERSION.into(),
    };
    let report: StatusReport = due_plugin::status(&options, crate::shutdown_signal).await;
    let written = present(target.output, &report, |out| {
        writeln!(
            out,
            "Plugin status: {} (this due bundles plugin {})",
            report.status, report.bundled_version
        )?;
        for host in &report.hosts {
            write!(out, "{}: {}", host.host, host.state.replace('_', " "))?;
            if let Some(version) = &host.version {
                write!(out, " {version}")?;
            }
            match host.enabled {
                Some(true) => write!(out, ", enabled")?,
                Some(false) => write!(out, ", disabled")?,
                None => {}
            }
            if host.state != "unavailable" {
                write!(out, "; marketplace {}", host.marketplace)?;
                if let (Some(path), "elsewhere") = (&host.marketplace_path, host.marketplace) {
                    write!(out, " at {}", path.display())?;
                }
            }
            writeln!(
                out,
                ", MCP {}, hook {}",
                if host.mcp { "installed" } else { "absent" },
                match (host.hook, host.hook_managed) {
                    (Some(true), Some(false)) => "present (user-managed)",
                    (Some(true), _) => "installed",
                    (Some(false), _) => "absent",
                    (None, _) => "unknown",
                }
            )?;
            if let Some(config) = host.mcp_config {
                let detail = match config {
                    CodexMcpConfig::OverridesPlugin => {
                        "[mcp_servers.due] in Codex config.toml takes precedence over the plugin server."
                    }
                    CodexMcpConfig::Invalid => {
                        "Could not parse Codex config.toml to check for an MCP override."
                    }
                    CodexMcpConfig::Unreadable => {
                        "Could not read Codex config.toml to check for an MCP override."
                    }
                };
                writeln!(out, "  {detail}")?;
            }
            if host.hook_trust.is_some() {
                writeln!(
                    out,
                    "  Codex runs this hook only after you trust it with /hooks. Due does not read hook trust."
                )?;
            }
            if let Some(error) = &host.hook_error {
                writeln!(out, "  {error}")?;
            }
            if let Some(error) = &host.error {
                writeln!(out, "  {error}")?;
            }
        }
        if let Some(package) = &report.package {
            write!(
                out,
                "Package: {} at {}",
                package.state,
                package.install_dir.display()
            )?;
            if let Some(version) = &package.version {
                write!(out, ", plugin {version}")?;
            }
            if let Some(version) = &package.cli_version {
                write!(out, ", written by due {version}")?;
            }
            if package.update_available {
                write!(out, ", update available")?;
                if let Some(expected) = &report.expected_version
                    && package.version.as_ref() != Some(expected)
                {
                    write!(out, " (expected {expected})")?;
                }
            }
            writeln!(out)?;
            if let Some(warning) = &package.binary_warning {
                writeln!(out, "  warning: {warning}")?;
            }
            if let Some(error) = &package.error {
                writeln!(out, "  {error}")?;
            }
        }
        if let Some(error) = &report.error {
            writeln!(out, "{error}")?;
        }
        Ok(())
    });
    exit(written, report.status, &["planned", "reported"])
}
