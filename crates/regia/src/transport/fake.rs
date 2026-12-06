use std::sync::Mutex;

use futures_util::future::{BoxFuture, FutureExt};
use futures_util::stream::BoxStream;
use tokio::sync::broadcast;

use super::control::subscribe;
use super::{Cmd, Notification, Reply, Transport, TransportError};

type Handler = Box<dyn Fn(&Cmd) -> Result<Reply, TransportError> + Send + Sync>;

/// A transport for tests. A handler answers each command, and the test
/// pushes notifications with [`Fake::notify`].
pub struct Fake {
    handler: Handler,
    log: Mutex<Vec<Cmd>>,
    events: broadcast::Sender<Notification>,
}

impl Fake {
    pub fn new(
        handler: impl Fn(&Cmd) -> Result<Reply, TransportError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Box::new(handler),
            log: Mutex::new(Vec::new()),
            events: broadcast::channel(1024).0,
        }
    }

    /// Deliver a notification to current subscribers.
    pub fn notify(&self, notification: Notification) {
        let _ = self.events.send(notification);
    }

    /// Every command received so far, in order.
    pub fn commands(&self) -> Vec<Cmd> {
        self.log.lock().expect("fake log").clone()
    }
}

impl Default for Fake {
    /// Answers every command with an empty reply.
    fn default() -> Self {
        Self::new(|_| Ok(Reply::default()))
    }
}

impl Transport for Fake {
    fn command(&self, cmd: Cmd) -> BoxFuture<'_, Result<Reply, TransportError>> {
        let result = cmd.encode().and_then(|_| {
            self.log.lock().expect("fake log").push(cmd.clone());
            (self.handler)(&cmd)
        });
        async move { result }.boxed()
    }

    fn notifications(&self) -> BoxStream<'static, Notification> {
        subscribe(&self.events)
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;

    use super::*;

    #[tokio::test]
    async fn answers_logs_and_notifies() {
        let fake = Fake::new(|cmd| match cmd.name() {
            "display-message" => Ok(Reply::new(["%0"])),
            other => Err(TransportError::Tmux {
                command: other.into(),
                message: "unknown command".into(),
            }),
        });
        let mut events = fake.notifications();

        let reply = fake
            .command(Cmd::new("display-message").args(["-p", "#{pane_id}"]))
            .await
            .unwrap();
        assert_eq!(reply.text(), "%0");
        assert!(fake.command(Cmd::new("bogus")).await.is_err());
        assert!(
            fake.command(Cmd::new("send-keys").arg("a\nb"))
                .await
                .is_err()
        );
        assert_eq!(
            fake.commands().iter().map(Cmd::name).collect::<Vec<_>>(),
            ["display-message", "bogus"]
        );

        fake.notify(Notification::SessionsChanged);
        assert_eq!(events.next().await, Some(Notification::SessionsChanged));
    }
}
