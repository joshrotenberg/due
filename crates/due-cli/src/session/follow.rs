//! `due session follow`: the turns of a session from its file, as they are
//! written, or a replay of what the file holds. It reads the file only.
//!
//! Events go to stderr and answers to stdout. With `--output json`, live
//! events are JSON lines on stdout.

use std::process::{Command, ExitCode};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use due_session::{Counts, Event, Follow, Item, NoSession, Roots, SessionFile, find, replay};
use serde_json::{Value, json};

use crate::cli::Output;

use super::stop::{Stop, failed, is_path, named, stopped, unread};

#[derive(Debug, Args)]
pub struct FollowArgs {
    /// Session ID, prefix or file.
    #[arg(long_help = "Supply one session for live following. With --replay, supply one or more.")]
    #[arg(value_name = "ID|FILE", required = true)]
    sessions: Vec<String>,

    /// Stop after the next answer.
    #[arg(
        long_help = "Wait for the next turn to end and print its answer. An interrupted turn \
        exits 1."
    )]
    #[arg(long, conflicts_with = "replay", help_heading = "Following and replay")]
    once: bool,

    /// Summarize entire session files.
    #[arg(long_help = "Read each file from the start and print one summary line per file.")]
    #[arg(long, help_heading = "Following and replay")]
    replay: bool,

    /// Include events in a replay.
    #[arg(long_help = "Print every event alongside the summaries. Requires --replay.")]
    #[arg(
        short = 'v',
        requires = "replay",
        help_heading = "Following and replay"
    )]
    verbose: bool,

    /// Start at a saved byte offset.
    #[arg(
        long_help = "Report everything after this byte position. Before sending a prompt, \
        measure the session file size and pass it here."
    )]
    #[arg(long, value_name = "BYTES", help_heading = "Following and replay")]
    from: Option<u64>,

    /// Seconds before reporting silence.
    #[arg(
        long_help = "Report silence after this many seconds without events during an open turn. \
        Repeat the notice at the same interval."
    )]
    #[arg(long, value_name = "SECS", default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..), help_heading = "Following and replay")]
    quiet_after: u64,
}

/// How far local time is from UTC now, in seconds, as `date` says. Times
/// are shown with this one offset, so an event from the other side of a
/// change of clocks shows an hour off.
pub fn local_offset() -> i64 {
    let text = Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default();
    let (sign, digits) = match text.split_at_checked(1) {
        Some(("-", digits)) => (-1, digits),
        Some(("+", digits)) => (1, digits),
        _ => return 0,
    };
    match (
        digits.get(..2).and_then(|h| h.parse::<i64>().ok()),
        digits.get(2..4).and_then(|m| m.parse::<i64>().ok()),
    ) {
        (Some(hours), Some(minutes)) => sign * (hours * 3600 + minutes * 60),
        _ => 0,
    }
}

fn hms(at: Option<i64>, offset: i64) -> String {
    match at {
        Some(at) => {
            let seconds = (at.div_euclid(1000) + offset).rem_euclid(86400);
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds % 3600 / 60,
                seconds % 60
            )
        }
        None => "--:--:--".to_owned(),
    }
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

const UNKNOWN_EVENT_LINE: &str = "[--:--:-- unknown event]";

fn unknown_event_object() -> Value {
    json!({"event": "unknown", "at": null})
}

fn unknown_event_exit() -> ExitCode {
    eprintln!(
        "due session follow: the session produced an event this version of Due does not know"
    );
    ExitCode::from(1)
}

fn known_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Prompt { .. }
            | Event::Started { .. }
            | Event::Tool { .. }
            | Event::ToolResult { .. }
            | Event::Note { .. }
            | Event::Ended { .. }
            | Event::Interrupted { .. }
    )
}

/// The line the script prints for an event. A note has none: `follow`
/// reports turns, and `last` has the notes.
pub(crate) fn line(event: &Event, offset: i64, now: Option<SystemTime>) -> Option<String> {
    Some(match event {
        Event::Prompt {
            at, head, during, ..
        } => format!(
            "[{} prompt{}] {head}",
            hms(*at, offset),
            during.map_or(String::new(), |n| format!(" during turn {n}"))
        ),
        Event::Started { n, at, .. } => format!("[{} turn {n} started]", hms(*at, offset)),
        Event::Tool { name, at, .. } => format!("[{} tool {name}]", hms(*at, offset)),
        Event::Interrupted { n, reason, at, .. } => {
            format!("[{} turn {n} interrupted: {reason}]", hms(*at, offset))
        }
        Event::Ended {
            n,
            reason,
            at,
            took_s,
            seen,
            ..
        } => {
            let took = took_s.map_or(String::new(), |took| {
                format!(", took {}s", took.round() as i64)
            });
            let seen = match (seen.or(now), at) {
                (Some(seen), Some(at)) => format!(
                    ", seen {:.2}s after it was written",
                    (millis(seen) - at) as f64 / 1000.0
                ),
                _ => String::new(),
            };
            format!(
                "[{} turn {n} ended: {reason}{took}{seen}]",
                hms(*at, offset)
            )
        }
        Event::Note { .. } | Event::ToolResult { .. } => return None,
        _ => UNKNOWN_EVENT_LINE.to_owned(),
    })
}

/// A time on a record as ISO 8601 in UTC.
fn iso(at: Option<i64>) -> Option<String> {
    at.map(|at| due_session::json::iso(UNIX_EPOCH + Duration::from_millis(at.max(0) as u64)))
}

fn object(event: &Event) -> Option<Value> {
    Some(match event {
        Event::Prompt {
            at, head, during, ..
        } => {
            json!({"event": "prompt", "at": iso(*at), "head": head, "during": during})
        }
        Event::Started { n, at, .. } => json!({"event": "started", "turn": n, "at": iso(*at)}),
        Event::Tool { name, at, .. } => json!({"event": "tool", "name": name, "at": iso(*at)}),
        Event::Interrupted {
            n,
            reason,
            at,
            took_s,
        } => json!({
            "event": "interrupted", "turn": n, "reason": reason, "at": iso(*at), "took_s": took_s,
        }),
        Event::Ended {
            n,
            reason,
            text,
            at,
            took_s,
            ..
        } => json!({
            "event": "ended", "turn": n, "reason": reason, "at": iso(*at), "took_s": took_s,
            // An end with no answer has an empty one here.
            "text": text.as_deref().unwrap_or(""),
        }),
        Event::Note { .. } | Event::ToolResult { .. } => return None,
        _ => unknown_event_object(),
    })
}

/// The summary line of a replay, as the script prints it.
fn summary(file: &SessionFile, counts: &Counts) -> String {
    format!(
        "{}\t{}\tturns={} ended={} interrupted={} open={} stray={} steers={} pending={}",
        file.path.file_name().unwrap_or_default().to_string_lossy(),
        file.provider,
        counts.turns,
        counts.ended,
        counts.interrupted,
        u8::from(counts.open),
        counts.stray,
        counts.steers,
        u8::from(counts.pending),
    )
}

fn replay_all(args: &FollowArgs, roots: &Roots, output: Output) -> Result<(), Stop> {
    let offset = local_offset();
    for name in &args.sessions {
        let file = named(roots, name)?;
        let (events, counts) = replay(&file, args.from).map_err(|error| unread(&file, &error))?;
        let visible = events
            .iter()
            .filter(|event| args.verbose || !known_event(event));
        if output == Output::Json {
            let mut result = json!({
                "outcome": "ok",
                "session_id": file.id,
                "provider": file.provider.name(),
                "file": file.path.to_string_lossy(),
                "turns": counts.turns,
                "ended": counts.ended,
                "interrupted": counts.interrupted,
                "open": counts.open,
                "stray": counts.stray,
                "steers": counts.steers,
                "pending": counts.pending,
            });
            let visible: Vec<_> = visible.filter_map(object).collect();
            if args.verbose || !visible.is_empty() {
                result["events"] = Value::Array(visible);
            }
            println!("{result}");
        } else {
            for shown in visible.filter_map(|event| line(event, offset, None)) {
                eprintln!("{shown}");
            }
            println!("{}", summary(&file, &counts));
        }
    }
    Ok(())
}

/// The file to follow. If it has yet to appear, wait for it.
fn target(roots: &Roots, name: &str) -> Result<SessionFile, Stop> {
    let mut waited = false;
    loop {
        let found = if is_path(name) {
            let file = SessionFile::from_path(name)
                .ok_or_else(|| failed(format!("{name} is not a session file")))?;
            file.path.is_file().then_some(file)
        } else {
            match find(roots, name) {
                Ok(file) => Some(file),
                Err(NoSession { matches, .. }) if matches.is_empty() => None,
                Err(several) => return Err(Stop::Refused(several)),
            }
        };
        if let Some(file) = found {
            return Ok(file);
        }
        if !waited {
            eprintln!("[waiting for {name}]");
            waited = true;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn live(args: &FollowArgs, roots: &Roots, output: Output) -> Result<ExitCode, Stop> {
    let [name] = args.sessions.as_slice() else {
        eprintln!("due session follow: one session at a time");
        return Ok(ExitCode::from(2));
    };
    let id_like = name.len() >= 4 && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if !is_path(name) && !id_like {
        eprintln!("due session follow: not a file or a session id: {name}");
        return Ok(ExitCode::from(2));
    }
    let file = target(roots, name)?;
    let quiet = Duration::from_secs(args.quiet_after);
    let mut follow =
        Follow::open(&file, args.from, quiet).map_err(|error| unread(&file, &error))?;
    let offset = local_offset();
    let counts = follow.counts();
    eprintln!(
        "[following {}, {}, {} turns so far{}]",
        file.path.file_name().unwrap_or_default().to_string_lossy(),
        file.provider,
        counts.turns,
        if counts.open { ", one open" } else { "" }
    );
    // With --once and --from, an end counts only after a prompt or a start
    // past the position: a turn that was already open there is not the
    // answer. A start counts because some Codex prompts make no event.
    let mut armed = !(args.once && args.from.is_some());
    loop {
        let item = follow
            .next(Duration::from_secs(1))
            .map_err(|error| unread(&file, &error))?;
        match item {
            Some(Item::Quiet { idle, turn }) => {
                eprintln!(
                    "[quiet for {}s, turn {turn} still open]",
                    idle.as_secs_f64().round() as i64
                );
            }
            Some(Item::Event(event)) => {
                if matches!(event, Event::Prompt { .. } | Event::Started { .. }) {
                    armed = true;
                }
                if output == Output::Json {
                    if let Some(shown) = object(&event) {
                        println!("{shown}");
                    }
                } else if let Some(shown) = line(&event, offset, None) {
                    eprintln!("{shown}");
                    if let Event::Ended {
                        text: Some(text), ..
                    } = &event
                        && armed
                        && !text.is_empty()
                    {
                        println!("{text}");
                    }
                }
                if args.once {
                    match event {
                        Event::Ended { .. } if armed => return Ok(ExitCode::SUCCESS),
                        Event::Interrupted { .. } if armed => return Ok(ExitCode::from(1)),
                        _ if known_event(&event) => {}
                        _ => return Ok(unknown_event_exit()),
                    }
                }
            }
            Some(_) => {
                if output == Output::Json {
                    println!("{}", unknown_event_object());
                } else {
                    eprintln!("{UNKNOWN_EVENT_LINE}");
                }
                if args.once {
                    return Ok(unknown_event_exit());
                }
            }
            None => {}
        }
    }
}

pub fn run(args: &FollowArgs, output: Output) -> ExitCode {
    let roots = Roots::from_env();
    let result = if args.replay {
        replay_all(args, &roots, output).map(|()| ExitCode::SUCCESS)
    } else {
        live(args, &roots, output)
    };
    result.unwrap_or_else(|stop| stopped("follow", &stop, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../due-session/tests/support/follow_events.rs"
    ));

    const AT: Option<i64> = Some(1_795_826_186_631); // 2026-11-28T00:36:26.631Z

    #[test]
    fn a_time_is_shown_as_a_clock_in_the_local_offset() {
        assert_eq!(hms(AT, 0), "00:36:26");
        assert_eq!(hms(AT, -8 * 3600), "16:36:26");
        assert_eq!(hms(AT, 5 * 3600 + 1800), "06:06:26");
        assert_eq!(hms(None, 0), "--:--:--");
    }

    #[test]
    fn events_print_as_the_script_prints_them() {
        let shown = |event: &Event, now| line(event, 0, now).expect("a line");
        let prompt = Event::Prompt {
            at: AT,
            head: "Fix it.".to_owned(),
            during: Some(2),
            text: "Fix it.".to_owned(),
            tag: None,
            entrypoint: None,
        };
        assert_eq!(
            shown(&prompt, None),
            "[00:36:26 prompt during turn 2] Fix it."
        );
        let started = Event::Started {
            n: 3,
            at: AT,
            trigger: None,
        };
        assert_eq!(shown(&started, None), "[00:36:26 turn 3 started]");
        let tool = Event::Tool {
            id: None,
            name: "Bash".to_owned(),
            at: None,
            input: None,
        };
        assert_eq!(shown(&tool, None), "[--:--:-- tool Bash]");
        let interrupted = Event::Interrupted {
            n: 3,
            reason: "interrupted".to_owned(),
            at: AT,
            took_s: Some(1.0),
        };
        assert_eq!(
            shown(&interrupted, None),
            "[00:36:26 turn 3 interrupted: interrupted]"
        );
        let ended = Event::Ended {
            n: 3,
            reason: "end_turn".to_owned(),
            text: Some("Done.".to_owned()),
            at: AT,
            took_s: Some(12.5),
            seen: None,
        };
        assert_eq!(
            shown(&ended, None),
            "[00:36:26 turn 3 ended: end_turn, took 13s]"
        );
        let seen = UNIX_EPOCH + Duration::from_millis(1_795_826_186_881);
        assert_eq!(
            shown(&ended, Some(seen)),
            "[00:36:26 turn 3 ended: end_turn, took 13s, seen 0.25s after it was written]"
        );
        // A note is not a turn's business.
        let note = Event::Note {
            at: AT,
            text: "Looking.".to_owned(),
        };
        assert_eq!(line(&note, 0, None), None);
    }

    #[test]
    fn every_current_event_has_an_explicit_formatting_policy() {
        fn check(event: Event) {
            assert!(known_event(&event), "{event:?}");
            let text = line(&event, 0, None);
            let json = object(&event);
            if matches!(event, Event::Note { .. } | Event::ToolResult { .. }) {
                assert_eq!(text, None);
                assert_eq!(json, None);
            } else {
                assert_ne!(text.as_deref().expect("event line"), UNKNOWN_EVENT_LINE);
                assert_ne!(json.expect("event object")["event"], "unknown");
            }
        }

        macro_rules! check_samples {
            ($($variant:ident { $($fields:tt)* }),+ $(,)?) => {
                $(check(Event::$variant { $($fields)* });)+
            };
        }
        follow_event_samples!(check_samples);
    }

    #[test]
    fn the_summary_is_the_scripts_line() {
        let file = SessionFile::from_path("/c/projects/-w/aaaa.jsonl").expect("a session file");
        let mut counts = Counts::default();
        counts.turns = 3;
        counts.ended = 2;
        counts.interrupted = 1;
        counts.steers = 4;
        counts.pending = true;
        assert_eq!(
            summary(&file, &counts),
            "aaaa.jsonl\tclaude\tturns=3 ended=2 interrupted=1 open=0 stray=0 steers=4 pending=1"
        );
    }
}
