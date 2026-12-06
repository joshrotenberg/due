//! Reading the screen of a TUI coding agent such as Claude Code or Codex.
//!
//! These TUIs share a layout: a conversation, then a composer line that
//! starts with a mark at the left edge (`❯`, `›`, or `»` in some Codex
//! modes), then a footer. An empty composer shows a dim placeholder, so a
//! screen is read with its attributes ([`Capture::ansi`]) to tell the
//! placeholder from typed text.
//!
//! Dialogs are named by [`due_session::dialog`]. The phrases come from
//! captured screens, and a CLI update can change them, so a dialog's kind
//! is a hint and the screen is the fact.

use regia::agent::{Choice, Dialog, Draft, Status};
use regia::pane::{Capture, Keys, Screen};

/// Marks that start a composer line.
pub const MARKS: [char; 3] = ['❯', '›', '»'];

/// How many rows above the composer may hold the busy line. Codex draws it
/// just above the composer, Claude Code in the footer below.
const BUSY_ABOVE: usize = 4;

/// The capture [`View`] expects: the visible screen with attributes.
pub fn capture() -> Capture {
    Capture::visible().ansi()
}

/// A screen read once: its rows as text, and which characters are dim.
#[derive(Debug, Clone)]
pub struct View {
    rows: Vec<Row>,
}

#[derive(Debug, Clone, Default)]
struct Row {
    text: Vec<char>,
    dim: Vec<bool>,
}

impl Row {
    fn plain(&self) -> String {
        self.text.iter().collect()
    }

    /// The characters from `from` on that are not dim.
    fn bright(&self, from: usize) -> String {
        self.text
            .iter()
            .zip(&self.dim)
            .skip(from)
            .filter(|(_, dim)| !**dim)
            .map(|(c, _)| *c)
            .collect()
    }
}

/// Where the composer is and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composer {
    /// The composer's row.
    pub row: usize,
    /// The typed text on the composer row, without the mark or the
    /// placeholder.
    pub text: String,
}

impl View {
    /// Reads a screen captured with or without attributes. Without them,
    /// a placeholder reads as typed text.
    pub fn new(screen: &Screen) -> Self {
        Self {
            rows: screen.lines.iter().map(|line| parse(line)).collect(),
        }
    }

    /// The screen as text, with every composer mark spelled `›` so that
    /// [`due_session`]'s readers, which know `❯` and `›`, find it.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (i, row) in self.rows.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            let mut text = row.plain();
            if let Some(rest) = text.strip_prefix('»') {
                text = format!("›{rest}");
            }
            out.push_str(&text);
        }
        out
    }

    /// The lowest composer line: a row that starts with a mark at the left
    /// edge. A mark further in is a dialog's selection.
    pub fn composer(&self) -> Option<Composer> {
        let (row, line) = self.rows.iter().enumerate().rev().find(|(_, row)| {
            let start = row.text.iter().position(|c| !is_space(*c));
            start.is_some_and(|at| MARKS.contains(&row.text[at]))
        })?;
        if !MARKS.contains(line.text.first()?) {
            return None;
        }
        Some(Composer {
            row,
            text: line.bright(1).trim().to_owned(),
        })
    }

    /// The dialog on screen, if one owns the keys.
    ///
    /// A choice is picked by moving from the selected one with Up or Down
    /// and pressing Enter, which both TUIs take for numbered and
    /// unnumbered choices alike.
    pub fn dialog(&self) -> Option<Dialog> {
        let text = self.text();
        let found = due_session::dialog(&text)?;
        let shown: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let shown = &shown[shown.len().saturating_sub(24)..];
        let selected = shown
            .iter()
            .rev()
            .filter(|line| line.trim_start().starts_with(MARKS))
            .find_map(|line| {
                let label = option_label(line);
                found.options.iter().position(|option| *option == label)
            })
            .unwrap_or(0);
        let keys = |i: usize| -> Keys {
            let step = if i > selected { "Down" } else { "Up" };
            let mut keys = Keys::new();
            for _ in 0..i.abs_diff(selected) {
                keys = keys.key(step);
            }
            keys.key("Enter")
        };
        Some(Dialog {
            kind: found.kind.name().to_owned(),
            text: shown.join("\n"),
            choices: found
                .options
                .into_iter()
                .enumerate()
                .map(|(i, label)| Choice {
                    label,
                    keys: keys(i),
                })
                .collect(),
        })
    }

    /// Whether a busy line ("esc to interrupt") is near the composer.
    pub fn busy(&self, composer: &Composer) -> bool {
        self.rows[composer.row.saturating_sub(BUSY_ABOVE)..]
            .iter()
            .any(|row| row.plain().to_lowercase().contains("esc to interrupt"))
    }

    /// What the program is doing: a dialog, busy, ready or drafting at the
    /// composer, or starting when there is no composer yet.
    pub fn status(&self) -> Status {
        if let Some(dialog) = self.dialog() {
            return Status::Dialog(dialog);
        }
        let Some(composer) = self.composer() else {
            return Status::Starting;
        };
        if self.busy(&composer) {
            Status::Busy
        } else if composer.text.is_empty() {
            Status::Ready
        } else {
            Status::Drafting(composer.text)
        }
    }

    /// How much of `typed` the composer shows. Whitespace is ignored, so
    /// that wrapping and indentation do not matter, and the rows under the
    /// composer row are read as long as they continue the text. A pasted
    /// text the TUI shows as a placeholder (`[Pasted text #1 +3 lines]`,
    /// `[Pasted Content 1200 chars]`) is exact when its size matches.
    pub fn draft(&self, typed: &str) -> Draft {
        let Some(composer) = self.composer() else {
            return Draft::Other;
        };
        if composer.text.is_empty() {
            return Draft::Absent;
        }
        if composer.text.starts_with("[Pasted ") {
            return if placeholder_matches(composer.text.trim_end(), typed) {
                Draft::Exact
            } else {
                Draft::Other
            };
        }
        let whole = squeeze(typed);
        let mut seen = squeeze(&composer.text);
        if !whole.starts_with(&seen) {
            return Draft::Other;
        }
        // Text right under the draft that does not continue it is more
        // than was typed. A blank row, a border or dim hint text ends it.
        let mut extra = false;
        for row in &self.rows[composer.row + 1..] {
            let next = squeeze(&row.bright(0));
            if next.is_empty() || next.chars().all(is_border) {
                break;
            }
            if !whole[seen.len()..].starts_with(&next) {
                extra = true;
                break;
            }
            seen.push_str(&next);
        }
        match (seen == whole, extra) {
            (_, true) => Draft::Other,
            (true, false) => Draft::Exact,
            (false, false) => Draft::Partial,
        }
    }
}

/// The choice in a trust dialog that trusts the folder, such as Claude
/// Code's "Yes, I trust this folder" or Codex's "Trust and continue".
/// `None` for any other dialog.
pub fn trust_choice(dialog: &Dialog) -> Option<&Choice> {
    if dialog.kind != "trust" {
        return None;
    }
    dialog
        .choices
        .iter()
        .find(|choice| choice.label.starts_with("Yes") || choice.label.starts_with("Trust"))
}

/// The label of a choice row, as due-session gives it: without the mark,
/// the number, or the description after two spaces.
fn option_label(line: &str) -> String {
    let text = line.trim_matches(|c| is_space(c) || MARKS.contains(&c) || c == '✔');
    let digits = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let text = match digits.strip_prefix(". ") {
        Some(rest) if digits.len() < text.len() => rest,
        _ => text,
    };
    let text = text.split("  ").next().unwrap_or(text);
    text.trim_end_matches(|c| is_space(c) || c == '✔')
        .to_owned()
}

/// Whether a paste placeholder names the size of `typed`.
fn placeholder_matches(shown: &str, typed: &str) -> bool {
    if let Some(inner) = shown
        .strip_prefix("[Pasted text #")
        .and_then(|s| s.strip_suffix(']'))
    {
        let newlines = typed.bytes().filter(|&b| b == b'\n').count();
        let (index, lines) = match inner.split_once(" +") {
            Some((index, extra)) => (index, extra.strip_suffix(" lines")),
            // A paste with no newline has no line count to show.
            None => (inner, (newlines == 0).then_some("0")),
        };
        return !index.is_empty()
            && index.bytes().all(|b| b.is_ascii_digit())
            && lines == Some(newlines.to_string().as_str());
    }
    shown == format!("[Pasted Content {} chars]", typed.chars().count())
}

fn squeeze(text: &str) -> String {
    text.chars().filter(|c| !is_space(*c)).collect()
}

/// Box-drawing characters, which TUIs draw around the composer.
fn is_border(c: char) -> bool {
    ('\u{2500}'..='\u{257f}').contains(&c)
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{a0}'
}

/// A row's characters and which of them are dim, from a line that may
/// hold escape sequences. Only SGR sequences change what is tracked; every
/// other sequence and control character is dropped.
fn parse(line: &str) -> Row {
    let mut row = Row::default();
    let mut dim = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut params = String::new();
                    let mut last = None;
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            last = Some(c);
                            break;
                        }
                        params.push(c);
                    }
                    if last == Some('m') {
                        dim = sgr_dim(&params, dim);
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                _ => {}
            },
            '\t' => {
                row.text.push(c);
                row.dim.push(dim);
            }
            c if c.is_control() => {}
            c => {
                row.text.push(c);
                row.dim.push(dim);
            }
        }
    }
    row
}

/// Whether text is dim after the SGR sequence with these parameters.
fn sgr_dim(params: &str, mut dim: bool) -> bool {
    let mut codes = params.split([';', ':']);
    while let Some(code) = codes.next() {
        match code {
            "" | "0" | "22" => dim = false,
            "2" => dim = true,
            // An extended color: skip its own numbers, which can be 2.
            "38" | "48" | "58" => match codes.next() {
                Some("5") => {
                    codes.next();
                }
                Some("2") => {
                    codes.next();
                    codes.next();
                    codes.next();
                }
                _ => {}
            },
            _ => {}
        }
    }
    dim
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(lines: &[&str]) -> View {
        View::new(&Screen {
            lines: lines.iter().map(|l| (*l).to_owned()).collect(),
            cursor: (0, 0),
            size: (80, 24),
        })
    }

    #[test]
    fn dim_text_is_tracked_through_colors() {
        let row = parse("\x1b[1m\x1b[38;2;186;130;255m»\x1b[0m \x1b[2mAsk\x1b[0m typed");
        assert_eq!(row.plain(), "» Ask typed");
        assert_eq!(row.bright(1).trim(), "typed");
        // 38;5;2 is a color, not dim.
        assert_eq!(parse("\x1b[38;5;2mgreen\x1b[0m").bright(0), "green");
        assert_eq!(parse("\x1b[2ma\x1b[22mb").bright(0), "b");
    }

    #[test]
    fn the_lowest_mark_at_the_left_edge_is_the_composer() {
        let screen = view(&[
            "› an earlier prompt",
            "• answer",
            "\x1b[1m»\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m",
            "  model · folder",
        ]);
        let composer = screen.composer().unwrap();
        assert_eq!(composer.row, 2);
        assert_eq!(composer.text, "");
        assert_eq!(screen.status(), Status::Ready);
        assert!(screen.text().contains("› Ask Codex"));

        let selection = view(&["Pick one", "  ❯ 1. Yes", "    2. No"]);
        assert_eq!(selection.composer(), None);
    }

    #[test]
    fn the_draft_follows_wrapped_rows() {
        let screen = view(&["❯ the first part of a", "  long prompt", "", "────"]);
        assert_eq!(
            screen.draft("the first part of a long prompt"),
            Draft::Exact
        );
        assert_eq!(
            screen.draft("the first part of a long prompt, and more"),
            Draft::Partial
        );
        assert_eq!(screen.draft("something else"), Draft::Other);
        // More text under the draft than was typed.
        assert_eq!(view(&["❯ one", "  two"]).draft("one"), Draft::Other);
        assert_eq!(
            view(&["❯ \x1b[2mTry this\x1b[0m"]).draft("x"),
            Draft::Absent
        );
        assert_eq!(view(&["no composer"]).draft("x"), Draft::Other);
    }

    #[test]
    fn paste_placeholders_match_by_size() {
        let three = "a\nb\nc\n";
        assert!(placeholder_matches("[Pasted text #1 +3 lines]", three));
        assert!(!placeholder_matches("[Pasted text #1 +2 lines]", three));
        assert!(placeholder_matches("[Pasted text #12]", "one line"));
        assert!(placeholder_matches("[Pasted Content 5 chars]", "héllo"));
        assert!(!placeholder_matches("[Pasted text #x +3 lines]", three));
    }
}
