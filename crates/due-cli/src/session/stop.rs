//! Why a command did no work, and how it says so: a refusal exits 3 and a
//! failure 1. With `--output json` one object goes to stdout, otherwise one line
//! goes to stderr.

use std::{io, process::ExitCode};

pub use due_session::SessionError as Stop;
use due_session::{Roots, SessionFile, find};

use crate::cli::Output;

pub fn failed(message: String) -> Stop {
    Stop::Failed {
        message,
        session_id: None,
    }
}

pub fn unread(file: &SessionFile, error: &io::Error) -> Stop {
    Stop::Failed {
        message: format!("{}: {error}", file.path.display()),
        session_id: Some(file.id.clone()),
    }
}

/// Whether an argument names a file. Anything else is an id.
pub fn is_path(name: &str) -> bool {
    name.contains('/') || name.ends_with(".jsonl") || name.ends_with(".zst")
}

/// The session an argument names: a file, a full id, or the start of one.
pub fn named(roots: &Roots, name: &str) -> Result<SessionFile, Stop> {
    if is_path(name) {
        let file = SessionFile::from_path(name)
            .ok_or_else(|| failed(format!("{name} is not a session file")))?;
        if !file.path.is_file() {
            return Err(failed(format!("no such file: {name}")));
        }
        Ok(file)
    } else {
        find(roots, name).map_err(Stop::Refused)
    }
}

pub fn stopped(command: &str, stop: &Stop, output: Output) -> ExitCode {
    let (status, line) = match stop {
        Stop::Refused(none) => (
            3,
            format!("due session {command}: refused (no-session): {none}"),
        ),
        Stop::Failed { message, .. } => (1, format!("due session {command}: {message}")),
        _ => (1, format!("due session {command}: {stop}")),
    };
    if output == Output::Json {
        println!("{}", due_session::json::error(stop));
    } else {
        eprintln!("{line}");
    }
    ExitCode::from(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_names_the_session_when_it_is_known() {
        let file = SessionFile::from_path("/c/projects/-w/aaaa.jsonl").expect("a session file");
        let error = io::Error::new(io::ErrorKind::PermissionDenied, "permission denied");
        assert_eq!(
            unread(&file, &error),
            Stop::Failed {
                message: "/c/projects/-w/aaaa.jsonl: permission denied".to_owned(),
                session_id: Some("aaaa".to_owned()),
            }
        );
    }

    #[test]
    fn a_path_is_told_from_an_id() {
        assert!(is_path("/x/s.jsonl") && is_path("s.jsonl") && is_path("r.jsonl.zst"));
        assert!(!is_path("019ac2f4"));
    }
}
