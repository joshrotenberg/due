use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::future::{BoxFuture, FutureExt};
use futures_util::stream::{self, BoxStream, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::{mpsc, oneshot};

use super::parse::{Event, Parser};
use super::{Cmd, Notification, Reply, Socket, Transport, TransportError};

const EVENT_CAPACITY: usize = 4096;

type ReplySender = oneshot::Sender<Result<Reply, TransportError>>;

/// A long-lived `tmux -C` client.
///
/// Commands are written to the client's stdin in the order
/// [`Transport::command`] is called, and tmux answers them in that order.
/// A background task reads replies and notifications. Dropping the last
/// handle closes stdin, which detaches the client and leaves the server
/// running.
pub struct ControlMode {
    requests: mpsc::UnboundedSender<Request>,
    shared: Arc<Shared>,
}

struct Request {
    line: String,
    command: String,
    reply: ReplySender,
}

struct Shared {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<Waiter>,
    /// Set once the client has closed, with tmux's reason if it gave one.
    closed: Option<Option<String>>,
    /// Taken on close, which ends every notification stream.
    events: Option<broadcast::Sender<Notification>>,
}

struct Waiter {
    command: String,
    reply: ReplySender,
}

impl ControlMode {
    /// Attach a control client to session `session` on the server at
    /// `socket`.
    pub async fn attach(socket: &Socket, session: &str) -> Result<Self, TransportError> {
        let mut command = Command::new("tmux");
        command
            .args(socket.args())
            .args(["-C", "attach-session", "-t"])
            .arg(format!("={session}"))
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        Self::connect(command).await
    }

    /// Start `command`, which must run a tmux control client, and wait
    /// until tmux has answered the command it was started with.
    pub async fn connect(mut command: Command) -> Result<Self, TransportError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                events: Some(broadcast::channel(EVENT_CAPACITY).0),
                ..State::default()
            }),
        });
        let (ready, started) = oneshot::channel();
        tokio::spawn(read(child, stdout, stderr, shared.clone(), ready));
        let (requests, queue) = mpsc::unbounded_channel();
        tokio::spawn(write(stdin, queue, shared.clone()));

        match started.await {
            Ok(()) => Ok(Self { requests, shared }),
            Err(_) => Err(shared.closed_error()),
        }
    }

    /// Whether the client has exited.
    pub fn is_closed(&self) -> bool {
        self.shared.lock().closed.is_some()
    }
}

impl Transport for ControlMode {
    fn command(&self, cmd: Cmd) -> BoxFuture<'_, Result<Reply, TransportError>> {
        // Queue synchronously so that commands run in call order even if
        // the returned futures are polled in another order.
        let queued = cmd.encode().map(|line| {
            let (reply, answer) = oneshot::channel();
            let _ = self.requests.send(Request {
                line,
                command: cmd.name().to_owned(),
                reply,
            });
            answer
        });
        async move {
            queued?
                .await
                .unwrap_or_else(|_| Err(self.shared.closed_error()))
        }
        .boxed()
    }

    fn notifications(&self) -> BoxStream<'static, Notification> {
        match &self.shared.lock().events {
            Some(events) => subscribe(events),
            None => stream::empty().boxed(),
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn closed_error(&self) -> TransportError {
        TransportError::Closed {
            reason: self.lock().closed.clone().flatten(),
        }
    }

    fn reply(&self, result: Result<Vec<String>, Vec<String>>) {
        let Some(waiter) = self.lock().waiting.pop_front() else {
            return;
        };
        let result = match result {
            Ok(lines) => Ok(Reply { lines }),
            Err(lines) => Err(TransportError::Tmux {
                command: waiter.command,
                message: lines.join("\n"),
            }),
        };
        let _ = waiter.reply.send(result);
    }

    fn close(&self, reason: Option<String>) {
        let mut state = self.lock();
        let reason = state.closed.get_or_insert(reason).clone();
        state.events = None;
        for waiter in state.waiting.drain(..) {
            let _ = waiter.reply.send(Err(TransportError::Closed {
                reason: reason.clone(),
            }));
        }
    }
}

async fn write(
    mut stdin: ChildStdin,
    mut queue: mpsc::UnboundedReceiver<Request>,
    shared: Arc<Shared>,
) {
    while let Some(request) = queue.recv().await {
        {
            let mut state = shared.lock();
            if let Some(reason) = &state.closed {
                let _ = request.reply.send(Err(TransportError::Closed {
                    reason: reason.clone(),
                }));
                continue;
            }
            // Register before writing: the reply can arrive before the
            // write call returns.
            state.waiting.push_back(Waiter {
                command: request.command,
                reply: request.reply,
            });
        }
        let mut line = request.line;
        line.push('\n');
        let written = async {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        }
        .await;
        if let Err(error) = written {
            shared.close(Some(format!("writing to tmux failed: {error}")));
            break;
        }
    }
    // Dropping stdin detaches the client.
}

async fn read(
    mut child: Child,
    stdout: ChildStdout,
    stderr: ChildStderr,
    shared: Arc<Shared>,
    ready: oneshot::Sender<()>,
) {
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut text).await;
        text
    });
    let mut ready = Some(ready);
    let mut parser = Parser::default();
    let mut stdout = BufReader::new(stdout);
    let mut buf = Vec::new();
    let mut exit = None;
    let mut startup = None;
    loop {
        buf.clear();
        match stdout.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        match parser.line(&String::from_utf8_lossy(&buf)) {
            // The command the client started with, such as attach-session.
            // If it failed, tmux exits next and its message is the reason.
            Some(Event::Block {
                ours: false,
                result,
            }) => match result {
                Ok(_) => {
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(());
                    }
                }
                Err(lines) if ready.is_some() => startup = Some(lines.join("\n")),
                Err(_) => {}
            },
            Some(Event::Block { ours: true, result }) => shared.reply(result),
            Some(Event::Notification(notification)) => {
                if let Notification::Exit { reason } = &notification {
                    exit = reason.clone();
                }
                if let Some(events) = &shared.lock().events {
                    let _ = events.send(notification);
                }
            }
            Some(Event::Stray(_)) | None => {}
        }
    }
    let _ = child.wait().await;
    let stderr = errors.await.unwrap_or_default();
    let stderr = stderr.trim();
    shared.close(
        startup
            .or(exit)
            .or_else(|| (!stderr.is_empty()).then(|| stderr.to_owned())),
    );
    // A connect still waiting must see the reason, so it wakes only now.
    drop(ready);
}

pub(super) fn subscribe(
    events: &broadcast::Sender<Notification>,
) -> BoxStream<'static, Notification> {
    stream::unfold(events.subscribe(), |mut events| async move {
        match events.recv().await {
            Ok(notification) => Some((notification, events)),
            Err(RecvError::Lagged(missed)) => Some((Notification::Lagged(missed), events)),
            Err(RecvError::Closed) => None,
        }
    })
    .boxed()
}
