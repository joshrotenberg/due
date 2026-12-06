//! One prompt and the agent's work on it.

use std::sync::Arc;

use futures_util::stream::{self, BoxStream, Stream, StreamExt};
use tokio::sync::watch;

use crate::agent::{AgentError, Event, Mark, Outcome};

/// A submitted prompt. Clones share the same turn. Dropping a turn does
/// not stop it: the agent keeps working and the events keep being read.
#[derive(Debug, Clone)]
pub struct Turn {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    mark: Mark,
    log: watch::Receiver<Log>,
}

#[derive(Debug, Default)]
struct Log {
    events: Vec<Event>,
    error: Option<String>,
    done: bool,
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

impl Turn {
    /// A turn that has already seen `seen` and reads the rest from
    /// `rest` in a background task.
    pub(crate) fn spawn(
        mark: Mark,
        seen: Vec<Event>,
        mut rest: BoxStream<'static, Result<Event, AgentError>>,
    ) -> Self {
        let ended = seen.iter().any(|e| matches!(e, Event::Ended(_)));
        let (tx, rx) = watch::channel(Log {
            events: seen,
            error: None,
            done: ended,
        });
        if !ended {
            tokio::spawn(async move {
                while let Some(item) = rest.next().await {
                    match item {
                        Ok(event) => {
                            let last = matches!(event, Event::Ended(_));
                            tx.send_modify(|log| log.events.push(event));
                            if last {
                                break;
                            }
                        }
                        Err(error) => {
                            tx.send_modify(|log| log.error = Some(error.to_string()));
                            break;
                        }
                    }
                }
                tx.send_modify(|log| log.done = true);
            });
        }
        Self {
            shared: Arc::new(Shared { mark, log: rx }),
        }
    }

    /// Where the turn's events are read from.
    pub fn mark(&self) -> &Mark {
        &self.shared.mark
    }

    /// Every event of the turn, from the first, then new ones as they
    /// come. Each call gets its own stream. It ends after
    /// [`Event::Ended`], or when the events stop.
    pub fn events(&self) -> impl Stream<Item = Event> + Send + 'static {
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
                    let log = rx.borrow();
                    return log
                        .events
                        .get(next)
                        .cloned()
                        .map(|event| (event, (next + 1, rx.clone())));
                }
            }
        })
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

    /// The outcome, once the turn has ended.
    pub fn outcome(&self) -> Option<Outcome> {
        outcome_of(&self.shared.log.borrow().events)
    }

    /// The turn has ended, or its events have stopped.
    pub fn is_over(&self) -> bool {
        self.shared.log.borrow().done
    }
}

fn outcome_of(events: &[Event]) -> Option<Outcome> {
    events.iter().rev().find_map(|event| match event {
        Event::Ended(outcome) => Some(outcome.clone()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::agent::End;

    fn ended(code: i32) -> Event {
        Event::Ended(Outcome {
            end: End::Ended,
            text: "done".into(),
            took: Duration::ZERO,
            session_id: None,
            code: Some(code),
        })
    }

    #[tokio::test]
    async fn events_replay_from_the_start_for_every_subscriber() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let rest = stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) });
        let turn = Turn::spawn(
            Mark::new("m"),
            vec![Event::Accepted { prompt: None }],
            rest.boxed(),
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
    }

    #[tokio::test]
    async fn a_stream_that_stops_early_is_unfinished_or_failed() {
        let turn = Turn::spawn(Mark::new("m"), Vec::new(), stream::empty().boxed());
        assert_eq!(turn.wait().await, Err(TurnError::Unfinished));

        let failing = stream::once(async { Err(AgentError::UnknownMark("x".into())) });
        let turn = Turn::spawn(Mark::new("m"), Vec::new(), failing.boxed());
        assert!(matches!(turn.wait().await, Err(TurnError::Failed(_))));
    }

    #[tokio::test]
    async fn a_turn_that_has_ended_needs_no_reader() {
        let turn = Turn::spawn(Mark::new("m"), vec![ended(2)], stream::pending().boxed());
        assert_eq!(turn.wait().await.unwrap().code, Some(2));
        assert!(turn.is_over());
    }
}
