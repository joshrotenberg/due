use std::{fmt::Write, io::IsTerminal, process::ExitCode};

use due_recall::index::Match;
use due_recall::sessions::{Ctx, SearchResult, SessionRow};

pub(super) struct Printer<'a> {
    ctx: &'a Ctx,
    color: bool,
}

pub(super) fn print<H>(
    results: &SearchResult<H>,
    ctx: &Ctx,
    hit: impl Fn(&H, &Printer<'_>),
) -> ExitCode {
    let printer = Printer {
        ctx,
        color: std::io::stdout().is_terminal()
            && std::env::var_os("TERM").is_some_and(|term| term != "dumb")
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
    };
    println!("{} matching sessions", results.sessions_matched);
    let hidden = &results.hidden;
    println!(
        "Coverage: exhaustive={}. Hidden: active={}, automated={}, subagents={}, excluded={}, unavailable={}, unrecognized={}",
        results.exhaustive,
        hidden.active,
        hidden.automated,
        hidden.subagents,
        hidden.excluded,
        hidden.unavailable,
        hidden.unrecognized,
    );
    for h in &results.hits {
        hit(h, &printer);
    }
    if let Some(note) = &results.note {
        println!("{}", printer.label(note));
    }
    if let Some(offset) = results.next_offset {
        println!("Continue with --offset {offset}");
    }
    ExitCode::SUCCESS
}

impl Printer<'_> {
    fn label(&self, text: &str) -> String {
        let mut output = String::new();
        push_plain(
            &mut output,
            &due_recall::output::source(text, &self.ctx.limits),
        );
        output
    }

    pub(super) fn session(&self, row: &SessionRow, count: usize) {
        println!(
            "{} {} ({count} matches)",
            row.provider,
            self.label(&row.session_id)
        );
    }

    pub(super) fn record(&self, m: &Match, turn: Option<usize>) {
        let turn = turn.map(|n| format!(" turn {n}")).unwrap_or_default();
        println!(
            "  #{}{turn} {}  {}",
            m.index,
            self.label(&m.kind),
            highlighted(m, self.color)
        );
    }
}

// Render terminal controls from historical data as visible text. Apply styles only
// after slicing the original UTF-8 excerpt, since escaping can change its length.
fn push_plain(out: &mut String, text: &str) {
    for ch in text.chars() {
        if ch.is_control() {
            write!(out, "{}", ch.escape_debug()).expect("writing to a String");
        } else {
            out.push(ch);
        }
    }
}

fn highlighted(m: &Match, color: bool) -> String {
    let mut out = String::new();
    let mut last = 0;
    if color {
        for range in &m.match_offsets {
            push_plain(&mut out, &m.excerpt[last..range.start]);
            out.push_str("\x1b[1m");
            push_plain(&mut out, &m.excerpt[range.clone()]);
            out.push_str("\x1b[0m");
            last = range.end;
        }
    }
    push_plain(&mut out, &m.excerpt[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_byte_ranges_and_escapes_terminal_controls() {
        let m = Match {
            index: 0,
            kind: "user".into(),
            name: None,
            excerpt: "🐈[café]\x1b".into(),
            match_offsets: std::iter::once(5..10).collect(),
        };
        assert_eq!(highlighted(&m, true), "🐈[\x1b[1mcafé\x1b[0m]\\u{1b}");
        assert_eq!(highlighted(&m, false), "🐈[café]\\u{1b}");
    }
}
