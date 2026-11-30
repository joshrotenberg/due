//! `due session wait`: return when a session's open turn ends, with its answer.
//! With no open turn it prints the last turn at once.
//!
//! The answer goes to stdout as recorded and the closing lines go to stderr.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Args;
use due_session::{Machine, Roots, TurnEnd, Wait, json};

use crate::cli::Output;

use super::stop::{named, stopped, unread};

#[derive(Debug, Args)]
pub struct WaitArgs {
    /// Session ID, prefix or file.
    #[arg(long_help = "Use a full native ID, an unambiguous prefix or a path to a session file.")]
    #[arg(value_name = "ID")]
    session: String,

    /// Maximum wait duration.
    #[arg(
        long_help = "Give up waiting for the open turn after this duration, such as 30s or 5m. \
        Use 0s to check once without waiting."
    )]
    #[arg(long, value_name = "DURATION", value_parser = parse_timeout, help_heading = "Waiting")]
    timeout: Option<Duration>,
}

pub(crate) fn parse_timeout(text: &str) -> Result<Duration, String> {
    let duration = humantime::parse_duration(text).map_err(|error| error.to_string())?;
    if Instant::now().checked_add(duration).is_none() {
        return Err("duration exceeds this platform's scheduling range".to_owned());
    }
    Ok(duration)
}

pub fn run(args: &WaitArgs, output: Output) -> ExitCode {
    let began = Instant::now();
    let roots = Roots::from_env();
    let file = match named(&roots, &args.session) {
        Ok(file) => file,
        Err(stop) => return stopped("wait", &stop, output),
    };
    let host = Machine;
    let waited = Wait::open(&file, &roots, &host).and_then(|mut wait| {
        loop {
            let left = match args.timeout {
                Some(timeout) => timeout.saturating_sub(began.elapsed()),
                None => Duration::from_secs(60),
            };
            if let Some(done) = wait.poll(left)? {
                return Ok(done);
            }
            if args
                .timeout
                .is_some_and(|timeout| began.elapsed() >= timeout)
            {
                return Ok(wait.give_up());
            }
        }
    });
    let done = match waited {
        Ok(done) => done,
        Err(error) => return stopped("wait", &unread(&file, &error), output),
    };
    let result = json::wait(&file, &done, began.elapsed());
    if output == Output::Json {
        println!("{result}");
    } else {
        if let Some(text) = result["text"].as_str() {
            println!("{text}");
        }
        eprintln!("[session {}]", file.id);
        eprintln!("[end {}]", done.end.name());
        eprintln!("[waited {} s]", result["waited_s"]);
    }
    match done.end {
        TurnEnd::Ended => ExitCode::SUCCESS,
        TurnEnd::Open => ExitCode::from(124),
        _ => ExitCode::from(1),
    }
}
