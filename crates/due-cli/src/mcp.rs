use std::{
    env,
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
    process::ExitCode,
};

use due_mcp::ProfileCatalog;

use clap::Args;

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Worker directory.
    #[arg(
        long_help = "Use this directory for resident workers and session_list with here enabled. \
        It is also the default and boundary for run. Defaults to the server process \
        working directory."
    )]
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Named worker catalog.
    #[arg(
        long_help = "Require named workers from this version-1 JSON catalog. Profile mode serves \
        neither session_* nor recall_* tools."
    )]
    #[arg(long, value_name = "FILE")]
    profiles: Option<PathBuf>,
}

pub async fn execute(args: McpArgs) -> ExitCode {
    #[cfg(feature = "recall")]
    if args.profiles.is_none() {
        crate::recall::init_tracing(true);
    }
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("due mcp: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: McpArgs) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let cwd = match args.cwd {
        Some(cwd) => cwd,
        None => env::current_dir()?,
    };
    let mut config = due_mcp::Config::new(cwd);
    config.managed_settings = crate::managed_settings_path();
    config.claude_binary = env::var_os("DUE_MCP_CLAUDE_BINARY").map(Into::into);
    config.codex_binary = env::var_os("DUE_MCP_CODEX_BINARY").map(Into::into);
    config.update_notice = update_notice(
        env!("CARGO_PKG_VERSION"),
        due_plugin::installed_cli_version().as_deref(),
    );
    config.profiles = args.profiles.as_deref().map(read_profiles).transpose()?;
    due_mcp::serve_stdio(config, crate::shutdown_signal()?).await
}

/// Notice for a server whose version differs from the one that wrote the installed plugin.
fn update_notice(running: &str, installed: Option<&str>) -> Option<String> {
    let installed = installed.filter(|installed| *installed != running)?;
    Some(format!(
        "Plugin update pending: this server is Due {running} but the installed plugin was written by Due {installed}. \
        Run `due plugin install` with the Due you want, then restart the host so it starts a new server."
    ))
}

fn read_profiles(path: &Path) -> Result<ProfileCatalog, Box<dyn std::error::Error + Send + Sync>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("cannot open profile catalog: {error}"))?;
    if !file.metadata()?.is_file() {
        return Err("profile catalog must be a regular JSON file".into());
    }
    let mut source = Vec::new();
    file.take(ProfileCatalog::MAX_BYTES as u64 + 1)
        .read_to_end(&mut source)
        .map_err(|error| format!("cannot read profile catalog: {error}"))?;
    Ok(ProfileCatalog::from_json(&source)?)
}

#[cfg(test)]
mod tests {
    use super::update_notice;

    #[test]
    fn notice_only_when_versions_differ() {
        assert_eq!(update_notice("0.2.1", None), None);
        assert_eq!(update_notice("0.2.1", Some("0.2.1")), None);
        let notice = update_notice("0.3.0", Some("0.2.1")).expect("notice");
        assert!(notice.contains("0.3.0") && notice.contains("0.2.1"));
    }
}
