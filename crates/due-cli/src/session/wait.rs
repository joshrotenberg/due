//! `due session wait`: return when a session's open turn ends, with its answer.
//! With no open turn it prints the last turn at once.
//!
//! The answer goes to stdout as recorded and the closing lines go to stderr.

use std::process::ExitCode;
use std::time::{Duration, Instant, UNIX_EPOCH};

use clap::Args;
use due_session::{Machine, Roots, SessionFile, TurnEnd, Wait, Waited};
use serde_json::{Value, json};

use crate::cli::Output;

use super::stop::{named, stopped, unread};

#[derive(Debug, Args)]
pub struct WaitArgs {
    /// The session: an id, the start of one, or a session file
    #[arg(value_name = "ID")]
    session: String,

    /// Give up after a duration such as 30s or 5m. Use 0s to check once.
    #[arg(long, value_name = "DURATION", value_parser = parse_timeout, help_heading = "Waiting")]
    timeout: Option<Duration>,
}

fn parse_timeout(text: &str) -> Result<Duration, String> {
    let duration = humantime::parse_duration(text).map_err(|error| error.to_string())?;
    if Instant::now().checked_add(duration).is_none() {
        return Err("duration exceeds this platform's scheduling range".to_owned());
    }
    Ok(duration)
}

fn iso(at: Option<i64>) -> Option<String> {
    at.map(|at| super::sessions::iso(UNIX_EPOCH + Duration::from_millis(at.max(0) as u64)))
}

/// To a tenth of a second.
fn tenths(time: Duration) -> f64 {
    (time.as_secs_f64() * 10.0).round() / 10.0
}

fn object(file: &SessionFile, done: &Waited, waited: Duration) -> Value {
    let turn = done.turn.as_ref();
    json!({
        "outcome": "ok",
        "session_id": file.id,
        "provider": file.provider.name(),
        "end": done.end.name(),
        // Only a turn that ended has an answer.
        "text": turn
            .filter(|_| done.end == TurnEnd::Ended)
            .and_then(|turn| turn.answer.as_deref()),
        "from": turn.and_then(|turn| turn.from.as_ref()).map(|from| from.name()),
        "started_at": iso(turn.and_then(|turn| turn.started)),
        "ended_at": iso(turn.and_then(|turn| turn.ended)),
        "took_s": turn.and_then(|turn| turn.took_s).map(|took| took.round() as i64),
        "waited": done.waited,
        "waited_s": tenths(waited),
    })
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
    let result = object(&file, &done, began.elapsed());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_is_reported_to_a_tenth_of_a_second() {
        assert_eq!(tenths(Duration::from_millis(3449)), 3.4);
        assert_eq!(tenths(Duration::from_millis(40)), 0.0);
    }
}
