//! `due session last`: the last turns of a session, read from its file. For
//! each turn: who wrote the prompt, the prompt, how the turn ended, and the
//! answer. With `--types`, the last messages of the types named.
//!
//! History is redacted by default. `--no-redact` shows the original text.

use std::process::ExitCode;

use clap::Args;
use due_session::{
    Kind, Roots,
    json::{self, LastOptions, timestamp},
    last,
};
use serde_json::Value;

use crate::cli::Output;

use super::stop::{named, stopped, unread};

#[derive(Debug, Args)]
pub struct LastArgs {
    /// Session ID, prefix or file.
    #[arg(long_help = "Use a full native ID, an unambiguous prefix or a path to a session file.")]
    #[arg(value_name = "ID")]
    session: String,

    /// Number of turns or messages.
    #[arg(
        long_help = "Select how many turns or messages to read, counting back from the end. \
        The default is one turn, or ten messages with --types."
    )]
    #[arg(short = 'n', value_name = "N", help_heading = "Selection")]
    count: Option<usize>,

    /// Start counting back from turn K.
    #[arg(long_help = "Start counting back at turn K, including that turn.")]
    #[arg(long, value_name = "K", help_heading = "Selection")]
    turn: Option<usize>,

    /// Character limit per prompt and answer.
    #[arg(
        long_help = "Limit the number of characters shown for each prompt and answer. Use 0 to \
        show the full text. The full length is always reported."
    )]
    #[arg(
        long,
        value_name = "C",
        default_value_t = 4000,
        help_heading = "Output"
    )]
    chars: usize,

    /// Show tools in execution order.
    #[arg(long_help = "List the tools each turn used, in order.")]
    #[arg(long, help_heading = "Output")]
    steps: bool,

    /// Skip harness-started turns.
    #[arg(long_help = "Count only turns started by a person or a headless caller.")]
    #[arg(long, help_heading = "Selection")]
    no_harness: bool,

    /// Report selected message kinds.
    #[arg(
        long_help = "Report messages of the selected kinds. Use comma-separated prompt, answer, \
        note or tool. For example, `due session last --types prompt,answer 019ac2f4` reads prompts \
        and answers instead of turns."
    )]
    #[arg(long, value_name = "TYPES", value_delimiter = ',', value_parser = kind, help_heading = "Selection")]
    types: Option<Vec<Kind>>,

    /// Show unredacted content.
    #[arg(long_help = "Show secrets in place of [redacted:<kind>].")]
    #[arg(long, help_heading = "Output")]
    no_redact: bool,
}

fn kind(name: &str) -> Result<Kind, String> {
    Kind::ALL
        .into_iter()
        .find(|kind| kind.name() == name)
        .ok_or_else(|| "prompt, answer, note or tool".to_owned())
}

/// `2026-11-28 10:00`, with today's offset from UTC.
fn stamp(at: Option<i64>, offset: i64) -> String {
    match timestamp(at.map(|at| at + offset * 1000)) {
        Some(text) => format!("{} {}", &text[..10], &text[11..16]),
        None => "?".to_owned(),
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
    let mut options = LastOptions::new(args.chars);
    options.count = args.count;
    options.turn = args.turn;
    options.steps = args.steps;
    options.types = args.types.as_deref();
    options.no_harness = args.no_harness;
    options.redact = !args.no_redact;
    let document = json::last(&file, all, &options);
    if output == Output::Json {
        println!("{document}");
    } else {
        print_history(&document);
    }
    ExitCode::SUCCESS
}

fn print_history(document: &Value) {
    let offset = super::follow::local_offset();
    let provider = document["provider"].as_str().expect("provider name");
    let id = document["session_id"].as_str().expect("session id");
    let total = &document["turns_total"];
    let none = "(no turns: an empty session, or a file from before the CLI recorded turns)";
    if let Some(shown) = document["messages"].as_array() {
        let names: Vec<&str> = document["types"]
            .as_array()
            .expect("message types")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        println!(
            "{provider} {id}  {} of {} messages: {}\n",
            shown.len(),
            document["messages_total"],
            names.join(", ")
        );
        if *total == 0 {
            println!("{none}");
        }
        for message in shown {
            print_message(message, offset);
        }
    } else if let Some(shown) = document["turns"].as_array() {
        println!("{provider} {id}  {} of {total} turns\n", shown.len());
        if *total == 0 {
            println!("{none}");
        }
        for turn in shown {
            print_turn(turn, offset);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_is_a_date_and_a_minute_in_the_local_offset() {
        let at = Some(1_795_826_186_631); // 2026-11-28T00:36:26.631Z
        assert_eq!(stamp(at, 0), "2026-11-28 00:36");
        assert_eq!(stamp(at, -8 * 3600), "2026-11-27 16:36");
        assert_eq!(stamp(None, 0), "?");
        let written = serde_json::json!({"started_at": "2026-11-28T00:36:26.631Z"});
        assert_eq!(at_of(&written, "started_at"), at);
    }

    #[test]
    fn types_are_the_four_names() {
        assert_eq!(kind("note"), Ok(Kind::Note));
        assert!(kind("thinking").is_err());
    }
}
