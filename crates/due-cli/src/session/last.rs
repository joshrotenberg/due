//! `due session last`: the last turns of a session, read from its file. For
//! each turn: who wrote the prompt, the prompt, how the turn ended, and the
//! answer. With `--types`, the last messages of the types named.
//!
//! History is redacted by default. `--no-redact` shows the original text.

use std::process::ExitCode;
use std::time::{Duration, UNIX_EPOCH};

use clap::Args;
use due_session::{From, Kind, Message, PastTurn, Roots, last, messages, redact};
use serde_json::{Value, json};

use crate::cli::Output;

use super::stop::{named, stopped, unread};

#[derive(Debug, Args)]
pub struct LastArgs {
    /// The session: an id, the start of one, or a session file
    #[arg(value_name = "ID")]
    session: String,

    /// How many turns, counted from the end. Default 1, or 10 messages
    /// with --types
    #[arg(short = 'n', value_name = "N", help_heading = "Selection")]
    count: Option<usize>,

    /// Count back from turn K, including that turn
    #[arg(long, value_name = "K", help_heading = "Selection")]
    turn: Option<usize>,

    /// Cut each prompt and answer to this many characters. 0 for no cut.
    /// The full length is always reported
    #[arg(
        long,
        value_name = "C",
        default_value_t = 4000,
        help_heading = "Output"
    )]
    chars: usize,

    /// List the tools a turn used, in order
    #[arg(long, help_heading = "Output")]
    steps: bool,

    /// Count only turns a person or a headless caller started
    #[arg(long, help_heading = "Selection")]
    no_harness: bool,

    /// Messages instead of turns: prompt, answer, note, tool, joined by
    /// commas
    #[arg(long, value_name = "TYPES", value_delimiter = ',', value_parser = kind, help_heading = "Selection")]
    types: Option<Vec<Kind>>,

    /// Show secrets instead of [redacted:<kind>]
    #[arg(long, help_heading = "Output")]
    no_redact: bool,
}

fn kind(name: &str) -> Result<Kind, String> {
    Kind::ALL
        .into_iter()
        .find(|kind| kind.name() == name)
        .ok_or_else(|| "prompt, answer, note or tool".to_owned())
}

/// Redact structured tool arguments after decoding JSON escapes.
fn redact_input(input: &str) -> String {
    match serde_json::from_str::<Value>(input) {
        Ok(mut data) if data.is_object() || data.is_array() => {
            redact::redact_value(&mut data);
            data.to_string()
        }
        _ => redact::redact(input),
    }
}

/// A text as it is shown, and its full length. Lengths and the cut are in
/// UTF-16 units, as the `last` script counts.
fn cut(text: &str, chars: usize) -> (String, usize) {
    let length = text.encode_utf16().count();
    if chars == 0 || length <= chars {
        return (text.to_owned(), length);
    }
    let mut kept = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + c.len_utf16() > chars {
            // The cut falls inside a character of two units: the script
            // shows half of it, as `?`.
            if used < chars {
                kept.push('?');
            }
            break;
        }
        used += c.len_utf16();
        kept.push(c);
    }
    (
        format!("{kept}\n[cut: {} more characters]", length - chars),
        length,
    )
}

/// Bash Bash Read -> ["Bash x2", "Read"]
fn collapse(names: &[String]) -> Vec<String> {
    let mut runs: Vec<(&str, usize)> = Vec::new();
    for name in names {
        match runs.last_mut() {
            Some((last, count)) if *last == name => *count += 1,
            _ => runs.push((name, 1)),
        }
    }
    runs.into_iter()
        .map(|(name, count)| {
            if count == 1 {
                name.to_owned()
            } else {
                format!("{name} x{count}")
            }
        })
        .collect()
}

fn iso(at: Option<i64>) -> Option<String> {
    at.map(|at| super::sessions::iso(UNIX_EPOCH + Duration::from_millis(at.max(0) as u64)))
}

/// `2026-11-28 10:00`, with today's offset from UTC.
fn stamp(at: Option<i64>, offset: i64) -> String {
    match iso(at.map(|at| at + offset * 1000)) {
        Some(text) => format!("{} {}", &text[..10], &text[11..16]),
        None => "?".to_owned(),
    }
}

struct Show<'a> {
    chars: usize,
    /// For text a person or the model wrote.
    redact: &'a dyn Fn(&str) -> String,
    /// For what a tool was called with.
    redact_input: &'a dyn Fn(&str) -> String,
}

impl Show<'_> {
    fn text(&self, text: Option<&str>) -> (String, usize) {
        cut(&(self.redact)(text.unwrap_or("")), self.chars)
    }

    fn turn(&self, turn: &PastTurn, steps: bool) -> Value {
        let (prompt, prompt_chars) = self.text(turn.prompt.as_deref());
        let (answer, answer_chars) = self.text(turn.answer.as_deref());
        let mut object = json!({
            "n": turn.n,
            "from": turn.from.as_ref().map(|from| from.name()),
            "event": turn.event.as_deref().map(self.redact),
            "prompt": turn.prompt.as_ref().map(|_| prompt),
            "prompt_chars": prompt_chars,
            "steers": turn.steers.iter().map(|steer| self.text(Some(steer)).0).collect::<Vec<_>>(),
            "end": turn.end.name(),
            "reason": turn.reason.as_deref().map(self.redact),
            "answer": turn.answer.as_ref().map(|_| answer),
            "answer_chars": answer_chars,
            "started_at": iso(turn.started),
            "ended_at": iso(turn.ended),
            "took_s": turn.took_s.map(|took| took.round() as i64),
            "tools": turn.tools.len(),
            "notes": turn.notes,
        });
        if steps {
            let names: Vec<String> = turn.tools.iter().map(|name| (self.redact)(name)).collect();
            object["tool_names"] = json!(collapse(&names));
        }
        object
    }

    fn message(&self, message: &Message) -> Value {
        let (text, text_chars) = match (message.kind, message.text.as_deref()) {
            (Kind::Tool, Some(input)) => cut(&(self.redact_input)(input), self.chars),
            (_, text) => self.text(text),
        };
        let mut object = json!({
            "turn": message.turn,
            "type": message.kind.name(),
            "written_at": iso(message.at),
            "text": text,
            "text_chars": text_chars,
        });
        if let Some(name) = &message.name {
            object["name"] = json!((self.redact)(name));
        }
        if message.steer {
            object["steer"] = json!(true);
        } else if message.kind == Kind::Prompt {
            object["from"] = json!(message.from.as_ref().map(|from| from.name()));
            object["event"] = json!(message.event.as_deref().map(self.redact));
        }
        object
    }
}

fn text_of<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object[key].as_str().filter(|text| !text.is_empty())
}

fn from_text(object: &Value) -> String {
    match (object["from"].as_str(), object["event"].as_str()) {
        (Some(from), Some(event)) => format!("{from} ({event})"),
        (Some(from), None) => from.to_owned(),
        (None, _) => String::new(),
    }
}

fn at_of(object: &Value, key: &str) -> Option<i64> {
    object[key].as_str().and_then(|text| {
        // What `iso` wrote: fixed places.
        let date = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
        let days = days_from(date(0, 4)?, date(5, 7)?, date(8, 10)?);
        Some(
            ((days * 24 + date(11, 13)?) * 60 + date(14, 16)?) * 60_000
                + date(17, 19)? * 1000
                + date(20, 23)?,
        )
    })
}

fn days_from(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let (era, year_of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

fn print_turn(turn: &Value, offset: i64) {
    let took = turn["took_s"]
        .as_i64()
        .map_or(String::new(), |took| format!(" after {took} s"));
    println!(
        "== turn {}  {}  {}{took}  {} tools, {} notes",
        turn["n"],
        stamp(at_of(turn, "started_at"), offset),
        turn["end"].as_str().unwrap_or("?"),
        turn["tools"],
        turn["notes"],
    );
    if let Some(names) = turn["tool_names"].as_array() {
        let names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
        println!("   {}", names.join(", "));
    }
    let from = from_text(turn);
    println!(
        "-- prompt, from {}:",
        if from.is_empty() { "nobody" } else { &from }
    );
    println!("{}", text_of(turn, "prompt").unwrap_or("(none recorded)"));
    for steer in turn["steers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        println!("-- sent during the turn:");
        println!("{steer}");
    }
    println!("-- answer:");
    let none = match turn["end"].as_str() {
        Some("open") => "(the turn is still open)",
        Some("interrupted") => "(interrupted before an answer)",
        _ => "(none recorded)",
    };
    println!("{}", text_of(turn, "answer").unwrap_or(none));
    println!();
}

fn print_message(message: &Value, offset: i64) {
    let name = message["name"]
        .as_str()
        .map_or(String::new(), |name| format!(" {name}"));
    let steer = if message["steer"] == true {
        ", sent during the turn"
    } else {
        ""
    };
    let from = from_text(message);
    let from = if from.is_empty() {
        String::new()
    } else {
        format!(", from {from}")
    };
    println!(
        "== turn {}  {}  {}{name}{steer}{from}",
        message["turn"],
        stamp(at_of(message, "written_at"), offset),
        message["type"].as_str().unwrap_or("?"),
    );
    println!("{}", text_of(message, "text").unwrap_or("(empty)"));
    println!();
}

pub fn run(args: &LastArgs, output: Output) -> ExitCode {
    let roots = Roots::from_env();
    let file = match named(&roots, &args.session) {
        Ok(file) => file,
        Err(stop) => return stopped("last", &stop, output),
    };
    let all = match last(&file) {
        Ok(turns) => turns,
        Err(error) => return stopped("last", &unread(&file, &error), output),
    };
    let plain = |text: &str| text.to_owned();
    let show = Show {
        chars: args.chars,
        redact: if args.no_redact {
            &plain
        } else {
            &redact::redact
        },
        redact_input: if args.no_redact {
            &plain
        } else {
            &redact_input
        },
    };
    let total = all.len();
    let kept: Vec<PastTurn> = all
        .into_iter()
        .filter(|turn| !args.no_harness || turn.from != Some(From::Harness))
        .filter(|turn| args.turn.is_none_or(|k| turn.n <= k))
        .collect();
    let mut head = json!({
        "outcome": "ok",
        "session_id": file.id,
        "provider": file.provider.name(),
        "file": file.path.to_string_lossy(),
        "turns_total": total,
    });
    let offset = super::follow::local_offset();
    let none = "(no turns: an empty session, or a file from before the CLI recorded turns)";
    match &args.types {
        Some(types) => {
            let wanted: Vec<Message> = messages(&kept)
                .into_iter()
                .filter(|message| types.contains(&message.kind))
                .collect();
            let count = args.count.unwrap_or(10);
            let shown: Vec<Value> = wanted[wanted.len().saturating_sub(count)..]
                .iter()
                .map(|message| show.message(message))
                .collect();
            let mut names: Vec<&str> = types.iter().map(|kind| kind.name()).collect();
            names.sort_unstable();
            names.dedup();
            if output == Output::Json {
                head["types"] = json!(names);
                head["messages_total"] = json!(wanted.len());
                head["messages"] = json!(shown);
                println!("{head}");
            } else {
                println!(
                    "{} {}  {} of {} messages: {}\n",
                    file.provider,
                    file.id,
                    shown.len(),
                    wanted.len(),
                    names.join(", ")
                );
                if total == 0 {
                    println!("{none}");
                }
                for message in &shown {
                    print_message(message, offset);
                }
            }
        }
        None => {
            let count = args.count.unwrap_or(1);
            let shown: Vec<Value> = kept[kept.len().saturating_sub(count)..]
                .iter()
                .map(|turn| show.turn(turn, args.steps))
                .collect();
            if output == Output::Json {
                head["turns"] = json!(shown);
                println!("{head}");
            } else {
                println!(
                    "{} {}  {} of {} turns\n",
                    file.provider,
                    file.id,
                    shown.len(),
                    total
                );
                if total == 0 {
                    println!("{none}");
                }
                for turn in &shown {
                    print_turn(turn, offset);
                }
            }
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_cut_and_its_full_length_kept() {
        assert_eq!(
            cut("abcdef", 4),
            ("abcd\n[cut: 2 more characters]".to_owned(), 6)
        );
        assert_eq!(cut("abcdef", 0), ("abcdef".to_owned(), 6));
        assert_eq!(cut("abc", 4), ("abc".to_owned(), 3));
        // A crab is two units.
        assert_eq!(cut("a\u{1f980}b", 0).1, 4);
        // A cut inside it shows half of it.
        assert_eq!(
            cut("a\u{1f980}b", 2),
            ("a?\n[cut: 2 more characters]".to_owned(), 4)
        );
    }

    #[test]
    fn tools_in_a_row_are_counted() {
        let names: Vec<String> = ["Bash", "Bash", "Read", "Bash"].map(str::to_owned).to_vec();
        assert_eq!(collapse(&names), ["Bash x2", "Read", "Bash"]);
        assert_eq!(collapse(&[]), Vec::<String>::new());
    }

    #[test]
    fn a_stamp_is_a_date_and_a_minute_in_the_local_offset() {
        let at = Some(1_795_826_186_631); // 2026-11-28T00:36:26.631Z
        assert_eq!(stamp(at, 0), "2026-11-28 00:36");
        assert_eq!(stamp(at, -8 * 3600), "2026-11-27 16:36");
        assert_eq!(stamp(None, 0), "?");
        let written = json!({"started_at": "2026-11-28T00:36:26.631Z"});
        assert_eq!(at_of(&written, "started_at"), at);
    }

    #[test]
    fn types_are_the_four_names() {
        assert_eq!(kind("note"), Ok(Kind::Note));
        assert!(kind("thinking").is_err());
    }
}
