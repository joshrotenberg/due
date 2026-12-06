//! One prompt and the agent's work on it.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream, StreamExt};
use tokio::sync::{oneshot, watch};

use crate::agent::{AgentError, End, Event, Mark, Outcome};
use crate::session::SessionError;

/// A submitted prompt. Clones share the same turn. Dropping a turn does
/// not stop it: the agent keeps working and the events keep being read.
#[derive(Clone)]
pub struct Turn {
    shared: Arc<Shared>,
}

struct Shared {
    turn_ref: TurnRef,
    log: watch::Receiver<Log>,
    stop: StdMutex<Option<oneshot::Sender<()>>>,
    cancel: Option<Arc<dyn Cancel>>,
}

#[derive(Debug, Default)]
struct Log {
    events: Vec<Event>,
    error: Option<String>,
    done: bool,
}

/// What [`Turn::cancel`] calls: the session that owns the turn.
pub(crate) trait Cancel: Send + Sync {
    fn cancel(&self, turn: Turn) -> BoxFuture<'static, Result<Outcome, SessionError>>;
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum TurnError {
    /// The turn source failed while reading the turn.
    #[error("reading the turn failed: {0}")]
    Failed(String),
    /// The events stopped before the turn ended, for example because the
    /// session went away.
    #[error("the events stopped before the turn ended")]
    Unfinished,
}

/// A turn by name: its session and its mark. It outlives the process:
/// write it down with `to_string`, parse it back, and pass it to
/// [`Session::turn`](crate::Session::turn).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TurnRef {
    session: String,
    mark: Mark,
}

impl TurnRef {
    pub fn new(session: impl Into<String>, mark: Mark) -> Self {
        Self {
            session: session.into(),
            mark,
        }
    }

    /// The tmux session name.
    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn mark(&self) -> &Mark {
        &self.mark
    }
}

/// `session/mark`. Session names cannot hold a `/`.
impl fmt::Display for TurnRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.session, self.mark.as_str())
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error("{0:?} is not a turn reference: expected session/mark")]
pub struct ParseTurnRefError(String);

impl FromStr for TurnRef {
    type Err = ParseTurnRefError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.split_once('/') {
            Some((session, mark)) if !session.is_empty() && !mark.is_empty() => {
                Ok(Self::new(session, Mark::new(mark)))
            }
            _ => Err(ParseTurnRefError(text.to_owned())),
        }
    }
}

impl fmt::Debug for Turn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Turn")
            .field("turn", &self.shared.turn_ref.to_string())
            .field("over", &self.is_over())
            .finish()
    }
}

impl Turn {
    /// A turn that has already seen `seen` and reads the rest from
    /// `rest` in a background task.
    pub(crate) fn spawn(
        turn_ref: TurnRef,
        seen: Vec<Event>,
        mut rest: BoxStream<'static, Result<Event, AgentError>>,
        cancel: Option<Arc<dyn Cancel>>,
    ) -> Self {
        let ended = seen.iter().any(|e| matches!(e, Event::Ended(_)));
        let (tx, rx) = watch::channel(Log {
            events: seen,
            error: None,
            done: ended,
        });
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        if !ended {
            let began = Instant::now();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        item = rest.next() => match item {
                            Some(Ok(event)) => {
                                let last = matches!(event, Event::Ended(_));
                                tx.send_modify(|log| log.events.push(event));
                                if last {
                                    break;
                                }
                            }
                            Some(Err(error)) => {
                                tx.send_modify(|log| log.error = Some(error.to_string()));
                                break;
                            }
                            None => break,
                        },
                        Ok(()) = &mut stop_rx => {
                            tx.send_modify(|log| {
                                let outcome = interrupted(&log.events, began);
                                log.events.push(Event::Ended(outcome));
                            });
                            break;
                        }
                    }
                }
                tx.send_modify(|log| log.done = true);
            });
        }
        Self {
            shared: Arc::new(Shared {
                turn_ref,
                log: rx,
                stop: StdMutex::new(Some(stop_tx)),
                cancel,
            }),
        }
    }

    /// This turn by name.
    pub fn turn_ref(&self) -> TurnRef {
        self.shared.turn_ref.clone()
    }

    /// Let go of the turn and keep its name. The turn goes on.
    pub fn detach(self) -> TurnRef {
        self.turn_ref()
    }

    /// Where the turn's events are read from.
    pub fn mark(&self) -> &Mark {
        &self.shared.turn_ref.mark
    }

    /// Every event of the turn, from the first, then new ones as they
    /// come. Each call gets its own stream. It ends after
    /// [`Event::Ended`], or when the events stop.
    pub fn events(&self) -> BoxStream<'static, Event> {
        let rx = self.shared.log.clone();
        stream::unfold((0usize, rx), |(next, mut rx)| async move {
            loop {
                let (event, done) = {
                    let log = rx.borrow_and_update();
                    (log.events.get(next).cloned(), log.done)
                };
                if let Some(event) = event {
                    return Some((event, (next + 1, rx)));
                }
                if done {
                    return None;
                }
                if rx.changed().await.is_err() {
                    // The reader is gone; send whatever it left.
                    let event = rx.borrow().events.get(next).cloned();
                    return event.map(|event| (event, (next + 1, rx)));
                }
            }
        })
        .boxed()
    }

    /// Wait for the turn to end. Takes `&self`, so a timeout around it
    /// leaves the turn with the caller.
    pub async fn wait(&self) -> Result<Outcome, TurnError> {
        let mut rx = self.shared.log.clone();
        loop {
            {
                let log = rx.borrow_and_update();
                if let Some(outcome) = outcome_of(&log.events) {
                    return Ok(outcome);
                }
                if log.done {
                    return Err(match &log.error {
                        Some(error) => TurnError::Failed(error.clone()),
                        None => TurnError::Unfinished,
                    });
                }
            }
            if rx.changed().await.is_err() {
                let log = rx.borrow();
                return outcome_of(&log.events).ok_or(TurnError::Unfinished);
            }
        }
    }

    /// Stop the turn: take the session's lease, press the agent's
    /// interrupt keys and wait until the turn ends or the program stops
    /// working. A turn the agent does not end itself ends as
    /// [`End::Interrupted`]. A turn that is already over returns its
    /// outcome. Bound it with `tokio::time::timeout`.
    pub async fn cancel(&self) -> Result<Outcome, SessionError> {
        if let Some(outcome) = self.outcome() {
            return Ok(outcome);
        }
        match &self.shared.cancel {
            Some(cancel) => cancel.cancel(self.clone()).await,
            None => {
                self.stop();
                Ok(self.wait().await?)
            }
        }
    }

    /// End the turn as interrupted without reading further. Does nothing
    /// once the turn is over.
    pub(crate) fn stop(&self) {
        let sender = self
            .shared
            .stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(sender) = sender {
            let _ = sender.send(());
        }
    }

    pub(crate) fn downgrade(&self) -> WeakTurn {
        WeakTurn(Arc::downgrade(&self.shared))
    }

    /// The outcome, once the turn has ended.
    pub fn outcome(&self) -> Option<Outcome> {
        outcome_of(&self.shared.log.borrow().events)
    }

    /// The turn has ended, or its events have stopped.
    pub fn is_over(&self) -> bool {
        self.shared.log.borrow().done
    }
}

/// A turn that is not kept alive by this handle.
#[derive(Debug, Clone, Default)]
pub(crate) struct WeakTurn(std::sync::Weak<Shared>);

impl WeakTurn {
    pub(crate) fn upgrade(&self) -> Option<Turn> {
        self.0.upgrade().map(|shared| Turn { shared })
    }
}

fn outcome_of(events: &[Event]) -> Option<Outcome> {
    events.iter().rev().find_map(|event| match event {
        Event::Ended(outcome) => Some(outcome.clone()),
        _ => None,
    })
}

/// The outcome of a turn stopped from outside, from the text seen so far.
fn interrupted(events: &[Event], began: Instant) -> Outcome {
    let text: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    Outcome {
        end: End::Interrupted,
        text: text.join("\n"),
        took: began.elapsed(),
        session_id: None,
        code: None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn ended(code: i32) -> Event {
        Event::Ended(Outcome {
            end: End::Ended,
            text: "done".into(),
            took: Duration::ZERO,
            session_id: None,
            code: Some(code),
        })
    }

    fn turn_ref() -> TurnRef {
        TurnRef::new("s", Mark::new("m"))
    }

    #[tokio::test]
    async fn events_replay_from_the_start_for_every_subscriber() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let rest = stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) });
        let turn = Turn::spawn(
            turn_ref(),
            vec![Event::Accepted { prompt: None }],
            rest.boxed(),
            None,
        );
        let early = turn.events();
        tx.send(Ok(Event::Text("a".into()))).unwrap();
        tx.send(Ok(ended(0))).unwrap();
        assert_eq!(turn.wait().await.unwrap().code, Some(0));
        let late: Vec<_> = turn.events().collect().await;
        let early: Vec<_> = early.collect().await;
        assert_eq!(late.len(), 3);
        assert_eq!(early, late);
        assert!(turn.is_over());
        assert_eq!(turn.outcome().unwrap().text, "done");
        assert_eq!(turn.detach(), turn_ref());
    }

    #[tokio::test]
    async fn a_stream_that_stops_early_is_unfinished_or_failed() {
        let turn = Turn::spawn(turn_ref(), Vec::new(), stream::empty().boxed(), None);
        assert_eq!(turn.wait().await, Err(TurnError::Unfinished));

        let failing = stream::once(async { Err(AgentError::UnknownMark("x".into())) });
        let turn = Turn::spawn(turn_ref(), Vec::new(), failing.boxed(), None);
        assert!(matches!(turn.wait().await, Err(TurnError::Failed(_))));
    }

    #[tokio::test]
    async fn a_turn_that_has_ended_needs_no_reader() {
        let turn = Turn::spawn(turn_ref(), vec![ended(2)], stream::pending().boxed(), None);
        assert_eq!(turn.wait().await.unwrap().code, Some(2));
        assert!(turn.is_over());
        // Stopping an ended turn changes nothing.
        assert_eq!(turn.cancel().await.unwrap().code, Some(2));
    }

    #[tokio::test]
    async fn a_stopped_turn_ends_as_interrupted_with_the_text_so_far() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let rest = stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) });
        let turn = Turn::spawn(turn_ref(), Vec::new(), rest.boxed(), None);
        tx.send(Ok(Event::Text("one".into()))).unwrap();
        tx.send(Ok(Event::Text("two".into()))).unwrap();
        let mut events = turn.events();
        events.next().await;
        events.next().await;
        let outcome = turn.cancel().await.unwrap();
        assert_eq!(outcome.end, End::Interrupted);
        assert_eq!(outcome.text, "one\ntwo");
        assert!(turn.is_over());
        drop(tx);
    }

    #[test]
    fn turn_refs_round_trip_as_text() {
        let text = turn_ref().to_string();
        assert_eq!(text, "s/m");
        assert_eq!(text.parse::<TurnRef>().unwrap(), turn_ref());
        assert_eq!(
            "fix-tests/a/b".parse::<TurnRef>().unwrap().mark().as_str(),
            "a/b"
        );
        assert!("nomark".parse::<TurnRef>().is_err());
        assert!("/m".parse::<TurnRef>().is_err());
    }
}
