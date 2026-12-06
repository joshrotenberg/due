//! The tmux control-mode protocol, one line at a time.
//!
//! Every command produces a block: `%begin TIME NUMBER FLAGS`, its output
//! lines, then `%end` or `%error` with the same three fields. Flags are 1
//! for a command this client sent and 0 for the command the client was
//! started with. Outside a block, a line starting with `%` is a
//! notification.

/// A notification tmux pushes outside any command's reply.
///
/// Identifiers are tmux's own: `%N` for a pane, `@N` for a window and `$N`
/// for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    /// Bytes a pane wrote.
    Output {
        pane: String,
        data: Vec<u8>,
    },
    /// A pane entered or left a mode such as copy mode.
    PaneModeChanged {
        pane: String,
    },
    /// A format subscribed with `refresh-client -B` changed value. Fields
    /// tmux does not apply to the subscription are `None`.
    SubscriptionChanged {
        name: String,
        session: Option<String>,
        window: Option<String>,
        pane: Option<String>,
        value: String,
    },
    WindowClose {
        window: String,
    },
    SessionsChanged,
    SessionChanged {
        session: String,
        name: String,
    },
    ClientDetached {
        client: String,
    },
    ClientSessionChanged {
        client: String,
        session: String,
        name: String,
    },
    /// tmux paused output for a pane (`pause-after` flow control).
    Pause {
        pane: String,
    },
    Continue {
        pane: String,
    },
    /// The control client is exiting. The reason is tmux's, such as
    /// `server exited`.
    Exit {
        reason: Option<String>,
    },
    /// The subscriber fell behind and missed this many notifications.
    Lagged(u64),
    /// Any other notification, by name without the `%`, and the rest of
    /// the line.
    Other {
        name: String,
        rest: String,
    },
}

/// What one complete line means.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Block {
        /// The client sent this command (flags 1).
        ours: bool,
        result: Result<Vec<String>, Vec<String>>,
    },
    Notification(Notification),
    /// A line outside a block that is not a notification.
    Stray(String),
}

#[derive(Debug, Default)]
pub(crate) struct Parser {
    block: Option<Block>,
}

#[derive(Debug)]
struct Block {
    fields: String,
    ours: bool,
    lines: Vec<String>,
}

impl Parser {
    /// Take one line without its newline. Returns an event when the line
    /// completes one.
    pub fn line(&mut self, line: &str) -> Option<Event> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(block) = &mut self.block {
            // Output can contain text that looks like %end, so the closing
            // line must repeat the opening fields exactly.
            let end = line
                .strip_prefix("%end ")
                .map(|rest| (rest, true))
                .or_else(|| line.strip_prefix("%error ").map(|rest| (rest, false)));
            if let Some((fields, ok)) = end
                && fields == block.fields
            {
                let block = self.block.take().expect("an open block");
                return Some(Event::Block {
                    ours: block.ours,
                    result: if ok {
                        Ok(block.lines)
                    } else {
                        Err(block.lines)
                    },
                });
            }
            block.lines.push(line.to_owned());
            return None;
        }
        if let Some(fields) = line.strip_prefix("%begin ") {
            let ours = fields.split(' ').nth(2) == Some("1");
            self.block = Some(Block {
                fields: fields.to_owned(),
                ours,
                lines: Vec::new(),
            });
            return None;
        }
        match line.strip_prefix('%') {
            Some(rest) => Some(Event::Notification(notification(rest))),
            None => Some(Event::Stray(line.to_owned())),
        }
    }
}

fn notification(line: &str) -> Notification {
    let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
    let mut words = rest.split(' ');
    let mut word = || words.next().unwrap_or_default().to_owned();
    match name {
        "output" => {
            let (pane, data) = rest.split_once(' ').unwrap_or((rest, ""));
            Notification::Output {
                pane: pane.to_owned(),
                data: unescape(data),
            }
        }
        "extended-output" => {
            let (head, data) = rest.split_once(" : ").unwrap_or((rest, ""));
            Notification::Output {
                pane: head.split(' ').next().unwrap_or_default().to_owned(),
                data: unescape(data),
            }
        }
        "pane-mode-changed" => Notification::PaneModeChanged { pane: word() },
        "subscription-changed" => {
            let (head, value) = rest.split_once(" : ").unwrap_or((rest, ""));
            let mut fields = head.split(' ');
            let name = fields.next().unwrap_or_default().to_owned();
            let mut field = || {
                fields
                    .next()
                    .filter(|f| !f.is_empty() && *f != "-")
                    .map(str::to_owned)
            };
            let session = field();
            let window = field();
            let _index = field();
            let pane = field();
            Notification::SubscriptionChanged {
                name,
                session,
                window,
                pane,
                value: value.to_owned(),
            }
        }
        "window-close" | "unlinked-window-close" => Notification::WindowClose { window: word() },
        "sessions-changed" => Notification::SessionsChanged,
        "session-changed" => {
            let session = word();
            Notification::SessionChanged {
                session,
                name: rest
                    .split_once(' ')
                    .map(|(_, n)| n)
                    .unwrap_or("")
                    .to_owned(),
            }
        }
        "client-detached" => Notification::ClientDetached { client: word() },
        "client-session-changed" => {
            let client = word();
            let session = word();
            let name = rest.splitn(3, ' ').nth(2).unwrap_or("").to_owned();
            Notification::ClientSessionChanged {
                client,
                session,
                name,
            }
        }
        "pause" => Notification::Pause { pane: word() },
        "continue" => Notification::Continue { pane: word() },
        "exit" => Notification::Exit {
            reason: (!rest.is_empty()).then(|| rest.to_owned()),
        },
        _ => Notification::Other {
            name: name.to_owned(),
            rest: rest.to_owned(),
        },
    }
}

/// Undo tmux's escaping of pane output: a byte below 0x20 and a backslash
/// arrive as a backslash and three octal digits.
pub(crate) fn unescape(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && let Some(octal) = bytes.get(i + 1..i + 4)
            && octal.iter().all(|b| (b'0'..=b'7').contains(b))
        {
            let value = octal
                .iter()
                .fold(0u16, |acc, b| acc * 8 + u16::from(b - b'0'));
            if let Ok(byte) = u8::try_from(value) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(lines: &[&str]) -> Vec<Event> {
        let mut parser = Parser::default();
        lines.iter().filter_map(|line| parser.line(line)).collect()
    }

    #[test]
    fn blocks_carry_their_lines_and_origin() {
        let events = feed(&[
            "%begin 1796516551 315 0",
            "%end 1796516551 315 0",
            "%begin 1796516551 317 1",
            "hello world",
            "",
            "%end 1796516551 317 1",
        ]);
        assert_eq!(
            events,
            [
                Event::Block {
                    ours: false,
                    result: Ok(vec![])
                },
                Event::Block {
                    ours: true,
                    result: Ok(vec!["hello world".into(), String::new()])
                },
            ]
        );
    }

    #[test]
    fn error_blocks_carry_the_message() {
        let events = feed(&[
            "%begin 1 319 1",
            "parse error: unknown command: bogus-command",
            "%error 1 319 1",
        ]);
        assert_eq!(
            events,
            [Event::Block {
                ours: true,
                result: Err(vec!["parse error: unknown command: bogus-command".into()])
            }]
        );
    }

    #[test]
    fn output_that_looks_like_a_closing_line_stays_output() {
        let events = feed(&[
            "%begin 5 9 1",
            "%end 4 8 1",
            "%error 5 9 0",
            "%output %0 x",
            "%end 5 9 1",
        ]);
        assert_eq!(
            events,
            [Event::Block {
                ours: true,
                result: Ok(vec![
                    "%end 4 8 1".into(),
                    "%error 5 9 0".into(),
                    "%output %0 x".into()
                ])
            }]
        );
    }

    #[test]
    fn carriage_returns_are_trimmed() {
        let events = feed(&["%begin 1 2 1\r", "x\r", "%end 1 2 1\r"]);
        assert_eq!(
            events,
            [Event::Block {
                ours: true,
                result: Ok(vec!["x".into()])
            }]
        );
    }

    #[test]
    fn notifications_are_typed() {
        let events = feed(&[
            r"%output %0 sh-3.2$ echo hi\015\012",
            "%extended-output %3 120 : a\\134b",
            "%pane-mode-changed %2",
            "%subscription-changed dead $0 @0 0 %0 : 0",
            "%subscription-changed title $1 - - - : a : b",
            "%window-close @4",
            "%unlinked-window-close @5",
            "%sessions-changed",
            "%session-changed $0 my session",
            "%client-detached /dev/ttys003",
            "%client-session-changed client-1 $2 work",
            "%pause %1",
            "%continue %1",
            "%exit server exited",
            "%exit",
            "%layout-change @0 abcd",
        ]);
        let notes: Vec<_> = events
            .into_iter()
            .map(|event| match event {
                Event::Notification(n) => n,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            notes,
            [
                Notification::Output {
                    pane: "%0".into(),
                    data: b"sh-3.2$ echo hi\r\n".to_vec()
                },
                Notification::Output {
                    pane: "%3".into(),
                    data: b"a\\b".to_vec()
                },
                Notification::PaneModeChanged { pane: "%2".into() },
                Notification::SubscriptionChanged {
                    name: "dead".into(),
                    session: Some("$0".into()),
                    window: Some("@0".into()),
                    pane: Some("%0".into()),
                    value: "0".into()
                },
                Notification::SubscriptionChanged {
                    name: "title".into(),
                    session: Some("$1".into()),
                    window: None,
                    pane: None,
                    value: "a : b".into()
                },
                Notification::WindowClose {
                    window: "@4".into()
                },
                Notification::WindowClose {
                    window: "@5".into()
                },
                Notification::SessionsChanged,
                Notification::SessionChanged {
                    session: "$0".into(),
                    name: "my session".into()
                },
                Notification::ClientDetached {
                    client: "/dev/ttys003".into()
                },
                Notification::ClientSessionChanged {
                    client: "client-1".into(),
                    session: "$2".into(),
                    name: "work".into()
                },
                Notification::Pause { pane: "%1".into() },
                Notification::Continue { pane: "%1".into() },
                Notification::Exit {
                    reason: Some("server exited".into())
                },
                Notification::Exit { reason: None },
                Notification::Other {
                    name: "layout-change".into(),
                    rest: "@0 abcd".into()
                },
            ]
        );
    }

    #[test]
    fn lines_outside_blocks_without_a_percent_are_stray() {
        assert_eq!(feed(&["hello"]), [Event::Stray("hello".into())]);
    }

    #[test]
    fn unescape_decodes_octal_and_keeps_the_rest() {
        assert_eq!(unescape(r"a\012b\134c"), b"a\nb\\c");
        assert_eq!(unescape(r"\01"), b"\\01");
        assert_eq!(unescape(r"\999"), b"\\999");
        assert_eq!(unescape(r"\777"), b"\\777");
        assert_eq!(unescape("héllo"), "héllo".as_bytes());
    }
}
