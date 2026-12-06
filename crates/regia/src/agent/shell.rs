//! A plain POSIX shell as an agent: one command per turn.
//!
//! Each prompt is a shell command. [`Shell`] types it as one line that
//! prints a start marker, runs the command with `eval` and prints a done
//! marker with the exit status. Both markers carry an id made for the
//! turn. The command itself is typed in octal escapes, so its echo never
//! matches a marker.

use std::collections::VecDeque;
use std::time::Instant;

use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream, StreamExt};

use super::{
    Agent, AgentError, Draft, End, Event, Launch, LaunchCtx, Launched, Mark, Outcome, Status,
    TurnSource,
};
use crate::pane::{Capture, Keys, Pane, Screen};
use crate::server::new_token;

const START: &str = "regia-start";
const DONE: &str = "regia-done";
/// Bytes typed as they are inside the escaped command. Everything else,
/// spaces included, is typed as an octal escape.
const PLAIN: &[u8] = b"-_./,:=+@";

/// A POSIX shell, `/bin/sh` unless told otherwise.
#[derive(Debug, Clone)]
pub struct Shell {
    program: String,
    args: Vec<String>,
    prompt: String,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            program: "/bin/sh".into(),
            args: Vec::new(),
            prompt: "regia$ ".into(),
        }
    }
}

impl Shell {
    pub fn new() -> Self {
        Self::default()
    }

    /// Run this shell instead of `/bin/sh`. It must accept POSIX syntax
    /// and take its prompt from `PS1`.
    pub fn program(mut self, program: impl Into<String>, args: Vec<String>) -> Self {
        self.program = program.into();
        self.args = args;
        self
    }

    /// The prompt to set in `PS1`. Screens are read by finding it, so it
    /// should not be something commands print.
    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = prompt.into();
        self
    }

    /// The text typed at the prompt, when the cursor is in the input
    /// area. Input that wraps fills each row to the last column.
    fn input_area(&self, screen: &Screen) -> Option<String> {
        let prompt = self.prompt.trim_end();
        let row = usize::from(screen.cursor.1);
        let width = usize::from(screen.size.0);
        let lines = screen.lines.get(..=row)?;
        for start in (0..lines.len()).rev() {
            let line = &lines[start];
            if let Some(typed) = line.strip_prefix(prompt) {
                let mut text = typed.strip_prefix(' ').unwrap_or(typed).to_owned();
                for wrapped in &lines[start + 1..] {
                    text.push_str(wrapped);
                }
                return Some(text);
            }
            // Only a row filled to the last column wraps onto the next.
            if start == 0 || lines[start - 1].chars().count() < width {
                return None;
            }
        }
        None
    }
}

impl Agent for Shell {
    fn name(&self) -> &str {
        "shell"
    }

    fn launch(&self, ctx: &LaunchCtx) -> Result<Launch, AgentError> {
        if ctx.resume.is_some() {
            return Err(AgentError::Unsupported {
                agent: self.name().into(),
                what: "resume a session".into(),
            });
        }
        let mut launch = Launch::new(self.program.clone());
        launch.args = self.args.clone();
        launch.env.insert("PS1".into(), self.prompt.clone());
        Ok(launch)
    }

    fn classify(&self, screen: &Screen) -> Status {
        if screen.lines.iter().all(|line| line.trim().is_empty()) {
            return Status::Starting;
        }
        match self.input_area(screen) {
            Some(typed) if typed.trim().is_empty() => Status::Ready,
            Some(typed) => Status::Drafting(typed),
            None => Status::Busy,
        }
    }

    fn draft(&self, screen: &Screen, typed: &str) -> Draft {
        let Some(shown) = self.input_area(screen) else {
            return Draft::Other;
        };
        let squeeze = |s: &str| s.split_whitespace().collect::<String>();
        let (shown, typed) = (squeeze(&shown), squeeze(typed));
        if shown.is_empty() {
            Draft::Absent
        } else if shown == typed {
            Draft::Exact
        } else if typed.starts_with(&shown) {
            Draft::Partial
        } else {
            Draft::Other
        }
    }

    fn input(&self, prompt: &str, mark: &Mark) -> String {
        command_line(prompt, mark.as_str())
    }

    /// Ctrl-C. It stops the program in the foreground, and the shell
    /// then goes on with the rest of the command, as it would for a
    /// person. The turn ends with that command's status. If the shell
    /// itself takes the signal, it drops the rest of the line and prints
    /// no done marker; the session then sees the prompt and ends the turn
    /// as interrupted.
    fn interrupt(&self) -> Keys {
        Keys::from(["C-c"])
    }

    fn clear(&self) -> Keys {
        Keys::from(["C-u"])
    }

    fn quit(&self) -> Option<Keys> {
        Some(Keys::from(["C-u", "C-d"]))
    }

    fn turns(&self, launched: &Launched) -> Box<dyn TurnSource> {
        Box::new(ShellTurns {
            pane: launched.pane.clone(),
            pending: None,
        })
    }
}

/// Turns found by their marker lines in the pane's output.
struct ShellTurns {
    pane: Pane,
    pending: Option<Pending>,
}

struct Pending {
    mark: Mark,
    output: BoxStream<'static, Vec<u8>>,
    since: Instant,
}

impl TurnSource for ShellTurns {
    fn mark(&mut self, _prompt: &str) -> BoxFuture<'_, Result<Mark, AgentError>> {
        Box::pin(async move {
            let output = self.pane.output().await?;
            let mark = Mark::new(&new_token()?[..16]);
            self.pending = Some(Pending {
                mark: mark.clone(),
                output,
                since: Instant::now(),
            });
            Ok(mark)
        })
    }

    fn events(&mut self, mark: &Mark) -> BoxStream<'static, Result<Event, AgentError>> {
        match self.pending.take() {
            Some(pending) if pending.mark == *mark => {
                let parser = Markers::new(pending.mark.as_str());
                markers(parser, Vec::new(), pending.output, pending.since).boxed()
            }
            other => {
                self.pending = other;
                reattach(self.pane.clone(), mark.clone()).boxed()
            }
        }
    }
}

/// Lines of scrollback searched for a turn's markers when reattaching.
const HISTORY: u32 = 5000;

/// Read a turn this source did not mark, such as one submitted before a
/// restart. The markers are looked for in the scrollback first and then
/// in new output. Output written while reattaching can show up twice in
/// the text, and `took` counts from the reattach.
fn reattach(pane: Pane, mark: Mark) -> impl futures_util::Stream<Item = Result<Event, AgentError>> {
    let id = mark.as_str().to_owned();
    stream::once(async move {
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AgentError::UnknownMark(id));
        }
        // Subscribe before capturing, so nothing falls between the two.
        let output = pane.output().await?;
        let screen = pane
            .capture(Capture::visible().history(HISTORY).join())
            .await?;
        let since = Instant::now();
        let mut parser = Markers::resumed(&id);
        let mut events = Vec::new();
        for line in scrollback_lines(&screen) {
            events.extend(parser.feed(format!("{}\n", line.trim_end()).as_bytes(), since));
        }
        Ok(markers(parser, events, output, since))
    })
    .map(|result| match result {
        Ok(events) => events.boxed(),
        Err(error) => stream::once(async move { Err(error) }).boxed(),
    })
    .flatten()
}

/// The complete lines of a joined capture: without trailing blank rows,
/// and without the line the cursor is on unless the cursor is at its
/// start, since the program is still writing it.
fn scrollback_lines(screen: &Screen) -> &[String] {
    let end = screen
        .lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(0, |i| i + 1);
    let lines = &screen.lines[..end];
    let cursor_row_blank = screen
        .lines
        .get(
            screen
                .lines
                .len()
                .saturating_sub(usize::from(screen.size.1))
                + usize::from(screen.cursor.1),
        )
        .is_none_or(|line| line.trim().is_empty());
    if cursor_row_blank || lines.is_empty() {
        lines
    } else {
        &lines[..lines.len() - 1]
    }
}

/// Events already found, then events found in new output.
fn markers(
    parser: Markers,
    found: Vec<Event>,
    output: BoxStream<'static, Vec<u8>>,
    since: Instant,
) -> impl futures_util::Stream<Item = Result<Event, AgentError>> {
    let over = parser.state == State::Over;
    stream::unfold(
        ((!over).then_some(output), parser, VecDeque::from(found)),
        move |(mut output, mut parser, mut queue)| async move {
            loop {
                if let Some(event) = queue.pop_front() {
                    return Some((Ok(event), (output, parser, queue)));
                }
                let source = output.as_mut()?;
                match source.next().await {
                    Some(bytes) => {
                        queue.extend(parser.feed(&bytes, since));
                        if parser.state == State::Over {
                            output = None;
                        }
                    }
                    None => {
                        output = None;
                        queue.extend(parser.lost(since));
                    }
                }
            }
        },
    )
}

/// The line typed for a command: start marker, the command run by
/// `eval`, then the done marker with the command's exit status.
pub(crate) fn command_line(command: &str, id: &str) -> String {
    format!(
        "printf '{START} %s\\n' {id}; eval \"$(printf '{}')\"; printf '\\n{DONE} %s %d\\n' {id} \"$?\"",
        escape(command)
    )
}

/// `text` as a `printf` format that prints it back, with every byte
/// outside a small plain set written as a three-digit octal escape.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || PLAIN.contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("\\{byte:03o}"));
        }
    }
    out
}

/// Finds one turn's marker lines in a byte stream.
#[derive(Debug)]
struct Markers {
    start: String,
    done: String,
    buffer: Vec<u8>,
    state: State,
    lines: Vec<String>,
    /// An empty line held back, since the done marker starts with one.
    blank: bool,
    /// Accept a done marker without its start marker, which may have
    /// scrolled out of the history.
    resumed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Before,
    Inside,
    Over,
}

impl Markers {
    fn new(id: &str) -> Self {
        Self {
            start: format!("{START} {id}"),
            done: format!("{DONE} {id} "),
            buffer: Vec::new(),
            state: State::Before,
            lines: Vec::new(),
            blank: false,
            resumed: false,
        }
    }

    fn resumed(id: &str) -> Self {
        Self {
            resumed: true,
            ..Self::new(id)
        }
    }

    fn done_code(&self, line: &str) -> Option<i32> {
        line.strip_prefix(&self.done)
            .and_then(|rest| rest.parse::<i32>().ok())
    }

    fn feed(&mut self, bytes: &[u8], since: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        if self.state == State::Over {
            return events;
        }
        self.buffer.extend_from_slice(bytes);
        while let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
            let raw: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = plain(&String::from_utf8_lossy(&raw[..end]));
            self.line(line, since, &mut events);
            if self.state == State::Over {
                self.buffer.clear();
                break;
            }
        }
        events
    }

    fn line(&mut self, line: String, since: Instant, events: &mut Vec<Event>) {
        match self.state {
            State::Before => {
                if line == self.start {
                    self.state = State::Inside;
                    events.push(Event::Accepted { prompt: None });
                    events.push(Event::Started);
                } else if let Some(code) = self.done_code(&line).filter(|_| self.resumed) {
                    self.state = State::Over;
                    events.push(self.end(End::Ended, Some(code), since));
                }
            }
            State::Inside => {
                if let Some(code) = self.done_code(&line) {
                    self.state = State::Over;
                    events.push(self.end(End::Ended, Some(code), since));
                    return;
                }
                if std::mem::take(&mut self.blank) {
                    self.push(String::new(), events);
                }
                if line.is_empty() {
                    self.blank = true;
                } else {
                    self.push(line, events);
                }
            }
            State::Over => {}
        }
    }

    fn push(&mut self, line: String, events: &mut Vec<Event>) {
        events.push(Event::Text(line.clone()));
        self.lines.push(line);
    }

    fn lost(&mut self, since: Instant) -> Vec<Event> {
        if self.state == State::Over {
            return Vec::new();
        }
        self.state = State::Over;
        vec![self.end(End::Lost, None, since)]
    }

    fn end(&mut self, end: End, code: Option<i32>, since: Instant) -> Event {
        Event::Ended(Outcome {
            end,
            text: std::mem::take(&mut self.lines).join("\n"),
            took: since.elapsed(),
            session_id: None,
            code,
        })
    }
}

/// A line of terminal output without escape sequences, carriage returns
/// or other control characters except tabs.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters up to a final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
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
                // Character set selection takes one more character.
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                _ => {}
            },
            '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(lines: &[&str], cursor: (u16, u16), width: u16) -> Screen {
        Screen {
            lines: lines.iter().map(|s| (*s).to_owned()).collect(),
            cursor,
            size: (width, lines.len() as u16),
        }
    }

    fn feed_all(parser: &mut Markers, chunks: &[&[u8]]) -> Vec<Event> {
        let since = Instant::now();
        chunks
            .iter()
            .flat_map(|chunk| parser.feed(chunk, since))
            .collect()
    }

    fn texts(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    fn outcome(events: &[Event]) -> &Outcome {
        match events.last() {
            Some(Event::Ended(outcome)) => outcome,
            other => panic!("no end: {other:?}"),
        }
    }

    #[test]
    fn escaped_commands_print_back_exactly() {
        for command in [
            "echo hi",
            "echo 'it''s' \"$HOME\" `x` %s %d \\n \\\\",
            "printf '%s\\n' a\nb\tc",
            "héllo ✓ 日本",
            "",
        ] {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf '{}'", escape(command)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), command);
        }
    }

    #[test]
    fn the_typed_line_never_contains_a_marker() {
        let line = command_line("echo regia-done abc 0; echo regia-start abc", "abc");
        assert!(!line.contains('\n'));
        assert!(!line.contains("regia-start abc"));
        assert!(!line.contains("regia-done abc "));
    }

    #[test]
    fn markers_split_output_into_one_turn() {
        let mut parser = Markers::new("abc");
        let events = feed_all(
            &mut parser,
            &[
                b"\x1b[?2004lregia$ printf 'regia-start %s\\n' abc; eval ...\r\n",
                b"regia-st",
                b"art abc\r\nhi\r\n\x1b[1mbold\x1b[0m\r",
                b"\nit's\r\n\r\nregia-done abc 1\r\n\x1b[?2004hregia$ ",
            ],
        );
        assert_eq!(events[0], Event::Accepted { prompt: None });
        assert_eq!(events[1], Event::Started);
        assert_eq!(texts(&events), ["hi", "bold", "it's"]);
        let outcome = outcome(&events);
        assert_eq!(outcome.end, End::Ended);
        assert_eq!(outcome.code, Some(1));
        assert_eq!(outcome.text, "hi\nbold\nit's");
        assert!(
            parser
                .feed(b"regia-done abc 0\n", Instant::now())
                .is_empty()
        );
    }

    #[test]
    fn output_without_a_final_newline_and_blank_lines_are_kept() {
        let mut parser = Markers::new("x");
        let events = feed_all(
            &mut parser,
            &[b"regia-start x\nno newline\nregia-done x 0\n"],
        );
        assert_eq!(outcome(&events).text, "no newline");

        let mut parser = Markers::new("x");
        let events = feed_all(
            &mut parser,
            &[b"regia-start x\na\n\nb\n\n\n\nregia-done x 0\n"],
        );
        assert_eq!(outcome(&events).text, "a\n\nb\n\n");

        let mut parser = Markers::new("x");
        let events = feed_all(&mut parser, &[b"regia-start x\n\nregia-done x 0\n"]);
        assert_eq!(outcome(&events).text, "");
    }

    #[test]
    fn other_ids_and_echoes_do_not_match() {
        let mut parser = Markers::new("abc");
        let events = feed_all(
            &mut parser,
            &[b"regia-start abcd\nregia-start %s\\n' abc\nregia-start abc\nregia-done abd 0\nregia-done abc x\nregia-done abc 7\n"],
        );
        assert_eq!(texts(&events), ["regia-done abd 0", "regia-done abc x"]);
        assert_eq!(outcome(&events).code, Some(7));
    }

    #[test]
    fn a_stream_that_ends_early_is_lost() {
        let mut parser = Markers::new("x");
        let mut events = feed_all(&mut parser, &[b"regia-start x\npartial\n"]);
        events.extend(parser.lost(Instant::now()));
        let outcome = outcome(&events);
        assert_eq!(outcome.end, End::Lost);
        assert_eq!(outcome.text, "partial");
        assert_eq!(outcome.code, None);
    }

    #[test]
    fn escape_sequences_are_removed() {
        assert_eq!(
            plain("\x1b]0;title\x07a\x1b[31mb\x1b(Bc\x1b]8;;\x1b\\d\te\x08"),
            "abcd\te"
        );
    }

    #[test]
    fn screens_are_classified_by_the_prompt_at_the_cursor() {
        let shell = Shell::new();
        assert_eq!(
            shell.classify(&screen(&["", ""], (0, 0), 20)),
            Status::Starting
        );
        assert_eq!(
            shell.classify(&screen(&["regia$ ls", "a  b", "regia$", ""], (7, 2), 20)),
            Status::Ready
        );
        assert_eq!(
            shell.classify(&screen(&["regia$ echo hi", ""], (14, 0), 20)),
            Status::Drafting("echo hi".into())
        );
        assert_eq!(
            shell.classify(&screen(&["regia$ sleep 9", "", ""], (0, 1), 20)),
            Status::Busy
        );
        // Input wrapped over three rows of ten columns.
        assert_eq!(
            shell.classify(&screen(&["regia$ ech", "o 12345678", "9", ""], (1, 2), 10)),
            Status::Drafting("echo 123456789".into())
        );
        // A short row above the cursor ends the search.
        assert_eq!(
            shell.classify(&screen(&["regia$ x", "output", ""], (6, 1), 10)),
            Status::Busy
        );
    }

    #[test]
    fn drafts_are_compared_without_whitespace() {
        let shell = Shell::new();
        let typed = "echo 123456789";
        let at = |lines: &[&str], cursor| shell.draft(&screen(lines, cursor, 10), typed);
        assert_eq!(at(&["regia$", ""], (7, 0)), Draft::Absent);
        assert_eq!(at(&["regia$ ech", "o 12345678", "9"], (1, 2)), Draft::Exact);
        assert_eq!(at(&["regia$ ech", "o 1", ""], (3, 1)), Draft::Partial);
        assert_eq!(at(&["regia$ ls", ""], (9, 0)), Draft::Other);
        assert_eq!(at(&["running", ""], (0, 1)), Draft::Other);
    }

    #[test]
    fn a_shell_cannot_resume() {
        let shell = Shell::new();
        assert!(shell.launch(&LaunchCtx::new("/")).is_ok());
        assert!(matches!(
            shell.launch(&LaunchCtx::new("/").resume("x")),
            Err(AgentError::Unsupported { .. })
        ));
        let launch = shell.launch(&LaunchCtx::new("/")).unwrap();
        assert_eq!(launch.env.get("PS1").map(String::as_str), Some("regia$ "));
    }
}
