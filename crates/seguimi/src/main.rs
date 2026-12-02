mod config;
mod findings;
mod follower;
mod hook;
mod mcp;
mod process;
mod state;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Handle one host hook payload from stdin.
    Hook {
        #[arg(long, value_enum)]
        provider: Option<hook::HostProvider>,
    },
    /// Serve the session tools over stdio.
    Mcp,
}

fn guarded() -> bool {
    due_core::worker_depth() > 0 || std::env::var_os("SEGUIMI_REVIEWER").is_some()
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Hook { provider } => {
            if !guarded() {
                hook::run(provider);
            }
            return ExitCode::SUCCESS;
        }
        Command::Mcp if guarded() => return ExitCode::SUCCESS,
        Command::Mcp => serve(),
    };
    if let Err(error) = result {
        eprintln!("seguimi: {error}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn serve() -> Result<()> {
    // Due's native launch thread must stay alive until engine shutdown.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(mcp::serve())
}
