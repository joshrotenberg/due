//! List local sessions and show the status of one session.

use std::num::NonZeroU8;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::Args;
use due_session::{Holders, Machine, Query, Roots, State, Status, json, sessions, status_of};

use crate::cli::Output;

use super::stop::{Stop, failed, named, stopped, unread};

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Maximum non-pilot sessions.
    #[arg(long_help = "Limit the number of non-pilot sessions listed. Pilots appear first.")]
    #[arg(
        short = 'n',
        value_name = "N",
        default_value_t = 20,
        help_heading = "Selection"
    )]
    count: usize,

    /// Lookback in hours.
    #[arg(long_help = "List sessions written within this many hours, newest first.")]
    #[arg(long, value_name = "HOURS", default_value = "24", value_parser = hours, help_heading = "Selection")]
    hours: Duration,

    /// Current directory only.
    #[arg(long_help = "Include only sessions whose working directory matches the current one.")]
    #[arg(long, help_heading = "Selection")]
    here: bool,

    /// Match any requested state (repeatable).
    #[arg(long, value_name = "STATE", help_heading = "Selection")]
    state: Vec<State>,

    /// Omit this full session ID.
    #[arg(long, value_name = "ID", help_heading = "Selection")]
    exclude: Option<String>,

    /// Prompt preview length (1 to 255).
    #[arg(long, value_name = "N", default_value_t = Query::DEFAULT_PROMPT_CHARS, help_heading = "Output",
        long_help = "Keep this many UTF-16 units of the redacted first prompt line (1 to 255). Append ... when truncated.")]
    prompt_chars: NonZeroU8,

    /// Include transcript paths in JSON.
    #[arg(long, help_heading = "Output")]
    files: bool,

    /// Include sessions of any age.
    #[arg(
        long_help = "Include every session file regardless of age. This conflicts with -n and \
        --hours."
    )]
    #[arg(long, conflicts_with_all = ["count", "hours"], help_heading = "Selection")]
    all: bool,
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Session ID, prefix or file.
    #[arg(long_help = "Use a full native ID, an unambiguous prefix or a path to a session file.")]
    #[arg(value_name = "ID")]
    session: String,
}

fn hours(text: &str) -> Result<Duration, String> {
    text.parse::<f64>()
        .ok()
        .and_then(|hours| Duration::try_from_secs_f64(hours * 3600.0).ok())
        .ok_or_else(|| "a number of hours, zero or more".to_owned())
}

fn rows(args: &ListArgs, roots: &Roots, now: SystemTime) -> Result<Vec<Status>, Stop> {
    let here = if args.here {
        let directory = std::env::current_dir()
            .and_then(|directory| directory.canonicalize())
            .map_err(|error| failed(format!("current directory: {error}")))?;
        Some(directory)
    } else {
        None
    };
    let mut query = Query::new(if args.all { usize::MAX } else { args.count });
    query.within = (!args.all).then_some(args.hours);
    query.here = here;
    query.every_file = args.all;
    query.states.clone_from(&args.state);
    query.exclude.clone_from(&args.exclude);
    query.prompt_chars = args.prompt_chars;
    let holders = Holders::read(roots, &Machine).map_err(|error| failed(error.to_string()))?;
    sessions(roots, &holders, &query, now)
        .map_err(|unread_file| unread(&unread_file.file, &unread_file.error))
}

fn age_text(age: Option<Duration>) -> String {
    match age.map(|age| age.as_secs()) {
        None => "-".to_owned(),
        Some(s) if s < 60 => format!("{s} s"),
        Some(s) if s < 3600 => format!("{} m", s / 60),
        Some(s) if s < 86400 => format!("{} h", s / 3600),
        Some(s) => format!("{} d", s / 86400),
    }
}

/// A cell on one line: a control character in a file's name is not printed.
fn cell(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// The shortest start of an id, eight characters at least, that no other
/// listed id shares. Codex ids begin with the time, so sessions started in
/// the same minute share their first eight characters.
fn short_id(id: Option<&str>, ids: &[&str]) -> String {
    let Some(id) = id else {
        return "-".to_owned();
    };
    let shared = |start: &str| {
        ids.iter()
            .any(|other| *other != id && other.starts_with(start))
    };
    (8..id.len())
        .filter(|end| id.is_char_boundary(*end))
        .map(|end| &id[..end])
        .find(|start| !shared(start))
        .unwrap_or(id)
        .to_owned()
}

fn accepts_text(status: &Status) -> String {
    match status.accepts {
        Ok(driver) => driver.name().to_owned(),
        Err(refusal) => format!("no: {}", refusal.name()),
    }
}

fn table(rows: &[Status]) -> String {
    const HEADER: [&str; 9] = [
        "STATE",
        "WHERE",
        "CLI",
        "ID",
        "OPEN IN",
        "ASK",
        "FROM",
        "AGE",
        "LAST PROMPT",
    ];
    let ids: Vec<&str> = rows.iter().filter_map(|row| row.id.as_deref()).collect();
    let cells: Vec<[String; 9]> = std::iter::once(HEADER.map(str::to_owned))
        .chain(rows.iter().map(|row| {
            let directory = row
                .cwd
                .as_deref()
                .and_then(|cwd| cwd.rsplit('/').find(|part| !part.is_empty()));
            [
                // For a person the state has a space: "cut off", "at rest".
                row.state.name().replace('-', " "),
                cell(directory.unwrap_or("?")),
                row.provider.map_or("?".to_owned(), |p| p.to_string()),
                cell(&short_id(row.id.as_deref(), &ids)),
                row.holder_kind().unwrap_or("-").to_owned(),
                accepts_text(row),
                row.origin.name().to_owned(),
                age_text(row.age),
                cell(row.last_prompt.as_deref().unwrap_or("")),
            ]
        }))
        .collect();
    let mut widths = [0; 9];
    for row in &cells {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut text = String::new();
    for row in &cells {
        let line: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        text.push_str(line.join("  ").trim_end());
        text.push('\n');
    }
    text
}

pub fn list(args: &ListArgs, output: Output) -> ExitCode {
    print_rows(
        "list",
        rows(args, &Roots::from_env(), SystemTime::now()),
        output,
        args.files,
    )
}

pub fn show(args: &ShowArgs, output: Output) -> ExitCode {
    let roots = Roots::from_env();
    let rows = named(&roots, &args.session).and_then(|file| {
        let holders = Holders::read(&roots, &Machine).map_err(|error| failed(error.to_string()))?;
        status_of(&file, &holders, SystemTime::now())
            .map(|status| vec![status])
            .map_err(|error| unread(&file, &error))
    });
    print_rows("show", rows, output, true)
}

fn print_rows(
    command: &str,
    rows: Result<Vec<Status>, Stop>,
    output: Output,
    files: bool,
) -> ExitCode {
    match rows {
        Ok(rows) => {
            if output == Output::Json {
                println!("{}", json::list_status(&rows, files));
            } else {
                print!("{}", table(&rows));
            }
            ExitCode::SUCCESS
        }
        Err(stop) => stopped(command, &stop, output),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_are_a_number_zero_or_more() {
        assert_eq!(hours("24"), Ok(Duration::from_secs(86400)));
        assert_eq!(hours("0.5"), Ok(Duration::from_secs(1800)));
        assert!(hours("-1").is_err());
        assert!(hours("soon").is_err());
        assert!(hours("NaN").is_err());
    }

    #[test]
    fn an_age_is_printed_in_its_largest_whole_unit() {
        assert_eq!(age_text(None), "-");
        assert_eq!(age_text(Some(Duration::from_secs(59))), "59 s");
        assert_eq!(age_text(Some(Duration::from_secs(60))), "1 m");
        assert_eq!(age_text(Some(Duration::from_secs(7199))), "1 h");
        assert_eq!(age_text(Some(Duration::from_secs(3 * 86400))), "3 d");
    }

    #[test]
    fn an_id_is_cut_to_the_shortest_start_no_other_row_has() {
        let ids = [
            "01a22497-bb5c-75e3-848e-ac796bcf919b",
            "01a22497-08ef-7fe2-90db-a865a9d19863",
            "f9a6880b-48aa-4aa3-a81b-f6e7f07c8fb1",
        ];
        assert_eq!(short_id(Some(ids[0]), &ids), "01a22497-b");
        assert_eq!(short_id(Some(ids[1]), &ids), "01a22497-0");
        assert_eq!(short_id(Some(ids[2]), &ids), "f9a6880b");
        assert_eq!(short_id(Some("short"), &ids), "short");
        assert_eq!(short_id(None, &ids), "-");
    }

    #[test]
    fn a_control_character_is_not_printed_in_a_cell() {
        assert_eq!(cell("a\nb\tc"), "a?b?c");
    }
}
