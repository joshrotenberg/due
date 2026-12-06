//! A turn's events from the transcript file the agent writes.
//!
//! Claude Code and Codex record each session in a JSON Lines file. A mark
//! is the file's length before the prompt is submitted; the turn's events
//! are what the file gains after it. [`follow`] reads them with
//! [`due_session::Follow`] on a thread of its own, so it needs no runtime.

use std::io;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use due_session::{Item, SessionFile};
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use regia::agent::{AgentError, End, Event, Mark, Outcome};
use tokio::sync::mpsc;

/// How long the follower waits for the file between checks on its reader.
const LOOK: Duration = Duration::from_millis(200);

/// A mark at byte `offset` of the transcript.
pub fn offset_mark(offset: u64) -> Mark {
    Mark::new(offset.to_string())
}

/// The byte offset a mark from [`offset_mark`] holds.
pub fn parse_offset(mark: &Mark) -> Result<u64, AgentError> {
    mark.as_str()
        .parse()
        .map_err(|_| AgentError::UnknownMark(mark.as_str().to_owned()))
}

/// The length of the file at `path`, or 0 when there is none yet.
pub fn length(path: Option<&Path>) -> io::Result<u64> {
    match path.map(|path| path.metadata()) {
        Some(Ok(meta)) => Ok(meta.len()),
        Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Some(Err(error)) => Err(error),
        None => Ok(0),
    }
}

/// The events of the turn that starts after byte `from` of the transcript
/// `locate` finds. `locate` is asked again until it finds the file, which
/// may not exist before the first prompt. The stream ends after
/// [`Event::Ended`], on an error, or when it is dropped.
///
/// Events map as follows: a prompt to [`Event::Accepted`] (a prompt sent
/// into an open turn is left out), a start to [`Event::Started`], text the
/// model writes between tool calls and its answer to [`Event::Text`], a
/// tool call to [`Event::Tool`] with an empty id, and an end or an
/// interruption to [`Event::Ended`]. The outcome of an ended turn holds
/// its answer; that of an interrupted turn holds the text written before
/// it stopped.
pub fn follow<F>(locate: F, from: u64) -> BoxStream<'static, Result<Event, AgentError>>
where
    F: FnMut() -> io::Result<Option<SessionFile>> + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel();
    let spawned = thread::Builder::new()
        .name("regia-transcript".into())
        .spawn(move || run(locate, from, &tx));
    if let Err(error) = spawned {
        return stream::iter([Err(AgentError::Io(error))]).boxed();
    }
    stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
    .boxed()
}

type Sender = mpsc::UnboundedSender<Result<Event, AgentError>>;

fn run<F>(mut locate: F, from: u64, tx: &Sender)
where
    F: FnMut() -> io::Result<Option<SessionFile>>,
{
    let began = Instant::now();
    let file = loop {
        if tx.is_closed() {
            return;
        }
        match locate() {
            Ok(Some(file)) => break file,
            Ok(None) => thread::sleep(LOOK),
            Err(error) => {
                let _ = tx.send(Err(error.into()));
                return;
            }
        }
    };
    let mut follow = match due_session::Follow::open(&file, Some(from), Duration::ZERO) {
        Ok(follow) => follow,
        Err(error) => {
            let _ = tx.send(Err(error.into()));
            return;
        }
    };
    let mut turn = Turn {
        began,
        session_id: file.id.clone(),
        notes: Vec::new(),
    };
    loop {
        if tx.is_closed() {
            return;
        }
        match follow.next(LOOK) {
            Ok(Some(Item::Event(event))) => {
                for event in turn.map(event) {
                    let ended = matches!(event, Event::Ended(_));
                    if tx.send(Ok(event)).is_err() || ended {
                        return;
                    }
                }
            }
            Ok(_) => {}
            Err(error) => {
                let _ = tx.send(Err(error.into()));
                return;
            }
        }
    }
}

struct Turn {
    began: Instant,
    session_id: String,
    notes: Vec<String>,
}

impl Turn {
    fn took(&self, took_s: Option<f64>) -> Duration {
        took_s
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map_or_else(|| self.began.elapsed(), Duration::from_secs_f64)
    }

    fn outcome(&self, end: End, text: String, took_s: Option<f64>) -> Outcome {
        Outcome {
            end,
            text,
            took: self.took(took_s),
            session_id: Some(self.session_id.clone()),
            code: None,
        }
    }

    fn map(&mut self, event: due_session::Event) -> Vec<Event> {
        use due_session::Event as E;
        match event {
            E::Prompt {
                text, during: None, ..
            } => vec![Event::Accepted { prompt: Some(text) }],
            E::Started { .. } => vec![Event::Started],
            E::Note { text, .. } => {
                self.notes.push(text.clone());
                vec![Event::Text(text)]
            }
            E::Tool { name, input, .. } => vec![Event::Tool {
                id: String::new(),
                name,
                input: input.unwrap_or_default(),
            }],
            E::Ended { text, took_s, .. } => {
                let text = text.unwrap_or_default();
                let mut events = Vec::new();
                if !text.is_empty() {
                    events.push(Event::Text(text.clone()));
                }
                events.push(Event::Ended(self.outcome(End::Ended, text, took_s)));
                events
            }
            E::Interrupted { took_s, .. } => {
                let text = self.notes.join("\n");
                vec![Event::Ended(self.outcome(End::Interrupted, text, took_s))]
            }
            _ => Vec::new(),
        }
    }
}
