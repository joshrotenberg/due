mod follow;
mod last;
mod sessions;
mod stop;
mod wait;

use std::process::ExitCode;

use clap::{Args, Subcommand};

use crate::cli::Output;

#[cfg(feature = "pilot")]
pub(crate) use follow::{line as event_line, local_offset};
#[cfg(feature = "pilot")]
pub(crate) use wait::parse_timeout;

#[derive(Debug, Args)]
#[command(after_help = crate::help::SHORT, after_long_help = crate::help::SESSION)]
pub struct SessionArgs {
    /// Human-readable text or JSON
    #[arg(
        long,
        value_enum,
        default_value = "text",
        global = true,
        help_heading = "Output"
    )]
    output: Output,

    #[command(subcommand)]
    command: SessionCommand,
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// List local Claude Code and Codex sessions
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::SESSION)]
    List(sessions::ListArgs),
    /// Show the status of one session
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::SESSION)]
    Show(sessions::ShowArgs),
    /// Print recent turns or messages from a session
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::SESSION)]
    Last(last::LastArgs),
    /// Follow new session events or replay saved events
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::SESSION)]
    Follow(follow::FollowArgs),
    /// Wait for the open turn and print its answer
    #[command(after_help = crate::help::SHORT, after_long_help = crate::help::SESSION)]
    Wait(wait::WaitArgs),
}

pub fn execute(args: &SessionArgs) -> ExitCode {
    match &args.command {
        SessionCommand::List(list) => sessions::list(list, args.output),
        SessionCommand::Show(show) => sessions::show(show, args.output),
        SessionCommand::Last(last) => last::run(last, args.output),
        SessionCommand::Follow(follow) => follow::run(follow, args.output),
        SessionCommand::Wait(wait) => wait::run(wait, args.output),
    }
}
