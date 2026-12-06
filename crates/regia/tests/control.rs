//! The control-mode transport against a real tmux server.
#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use futures_util::StreamExt;
use regia::transport::{Cmd, ControlMode, Notification, Socket, Transport, TransportError};

/// A private tmux server with one idle session. Its socket lives in a
/// temporary directory, and the server is killed on drop.
struct Server {
    socket: Socket,
    _dir: tempfile::TempDir,
}

impl Server {
    fn start() -> Option<Self> {
        let server = Self::unstarted()?;
        let status = tmux(&server.socket)
            .args(["-f", "/dev/null", "new-session", "-d", "-s", "main"])
            .args(["-x", "80", "-y", "24", "sh"])
            .status()
            .expect("tmux runs");
        assert!(status.success(), "tmux new-session failed");
        Some(server)
    }

    /// A socket path with no server behind it, or None without tmux 3.7.
    fn unstarted() -> Option<Self> {
        let version = Command::new("tmux").arg("-V").output().ok()?;
        let version = String::from_utf8_lossy(&version.stdout);
        if !supported(&version) {
            eprintln!("skipping real tmux test: need tmux 3.7 or newer, found {version:?}");
            return None;
        }
        let dir = tempfile::tempdir().expect("a temporary directory");
        Some(Self {
            socket: Socket::Path(dir.path().join("tmux")),
            _dir: dir,
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = tmux(&self.socket).arg("kill-server").status();
    }
}

fn tmux(socket: &Socket) -> Command {
    let mut command = Command::new("tmux");
    command
        .args(socket.args())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    command
}

fn supported(version: &str) -> bool {
    version
        .split_whitespace()
        .nth(1)
        .and_then(|v| {
            let (major, minor) = v.trim_start_matches("next-").split_once('.')?;
            let minor: String = minor.chars().take_while(char::is_ascii_digit).collect();
            Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?))
        })
        .is_some_and(|v| v >= (3, 7))
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

#[tokio::test]
async fn commands_get_replies_in_order() {
    let Some(server) = Server::start() else {
        return;
    };
    let tmux = within(ControlMode::attach(&server.socket, "main"))
        .await
        .unwrap();

    let (a, b, c) = within(async {
        tokio::join!(
            tmux.command(Cmd::new("display-message").args(["-p", "one"])),
            tmux.command(Cmd::new("list-sessions").args(["-F", "#{session_name}"])),
            tmux.command(Cmd::new("display-message").args(["-p", "three"])),
        )
    })
    .await;
    assert_eq!(a.unwrap().text(), "one");
    assert_eq!(b.unwrap().text(), "main");
    assert_eq!(c.unwrap().text(), "three");
}

#[tokio::test]
async fn arguments_reach_tmux_literally() {
    let Some(server) = Server::start() else {
        return;
    };
    let tmux = within(ControlMode::attach(&server.socket, "main"))
        .await
        .unwrap();

    let value = r#"it's "quoted"; #{pane_id} $HOME ~ {braces} back\slash"#;
    within(tmux.command(Cmd::new("set-option").args(["-s", "@regia-test", value])))
        .await
        .unwrap();
    let reply = within(tmux.command(Cmd::new("show-options").args(["-sv", "@regia-test"])))
        .await
        .unwrap();
    assert_eq!(reply.text(), value);
}

#[tokio::test]
async fn errors_name_the_command_and_later_commands_still_work() {
    let Some(server) = Server::start() else {
        return;
    };
    let tmux = within(ControlMode::attach(&server.socket, "main"))
        .await
        .unwrap();

    let error = within(tmux.command(Cmd::new("select-pane").args(["-t", "%999"])))
        .await
        .unwrap_err();
    match error {
        TransportError::Tmux { command, message } => {
            assert_eq!(command, "select-pane");
            assert!(message.contains("%999"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    let reply = within(tmux.command(Cmd::new("display-message").args(["-p", "ok"])))
        .await
        .unwrap();
    assert_eq!(reply.text(), "ok");
}

#[tokio::test]
async fn pane_output_and_subscriptions_arrive_as_notifications() {
    let Some(server) = Server::start() else {
        return;
    };
    let tmux = within(ControlMode::attach(&server.socket, "main"))
        .await
        .unwrap();
    let mut events = tmux.notifications();

    within(tmux.command(Cmd::new("refresh-client").args(["-B", "mode:%*:#{pane_in_mode}"])))
        .await
        .unwrap();
    within(tmux.command(Cmd::new("send-keys").args(["-t", "main", "echo regia-marker", "Enter"])))
        .await
        .unwrap();

    let mut output = Vec::new();
    let mut subscribed = false;
    within(async {
        while let Some(event) = events.next().await {
            match event {
                Notification::Output { data, .. } => output.extend(data),
                Notification::SubscriptionChanged { name, value, .. } if name == "mode" => {
                    assert_eq!(value, "0");
                    subscribed = true;
                }
                _ => {}
            }
            let text = String::from_utf8_lossy(&output);
            if subscribed && text.matches("regia-marker").count() >= 2 {
                break;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn server_exit_closes_the_transport() {
    let Some(server) = Server::start() else {
        return;
    };
    let tmux = within(ControlMode::attach(&server.socket, "main"))
        .await
        .unwrap();
    let mut events = tmux.notifications();

    let _ = tmux.command(Cmd::new("kill-server")).await;
    let mut exit = None;
    within(async {
        while let Some(event) = events.next().await {
            if let Notification::Exit { reason } = event {
                exit = Some(reason);
            }
        }
    })
    .await;
    assert!(exit.is_some(), "no %exit before the stream ended");
    assert!(tmux.is_closed());
    let error = within(tmux.command(Cmd::new("display-message").args(["-p", "x"])))
        .await
        .unwrap_err();
    assert!(matches!(error, TransportError::Closed { .. }), "{error:?}");
}

#[tokio::test]
async fn attaching_to_a_missing_session_fails_with_tmux_reason() {
    let Some(server) = Server::start() else {
        return;
    };
    let Err(error) = within(ControlMode::attach(&server.socket, "absent")).await else {
        panic!("attached to a session that does not exist");
    };
    match error {
        TransportError::Closed {
            reason: Some(reason),
        } => {
            assert!(reason.contains("can't find session"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn attaching_without_a_server_fails_with_tmux_reason() {
    let Some(server) = Server::unstarted() else {
        return;
    };
    let Err(error) = within(ControlMode::attach(&server.socket, "main")).await else {
        panic!("attached to a server that does not exist");
    };
    match error {
        TransportError::Closed {
            reason: Some(reason),
        } => {
            assert!(
                reason.contains("no sessions") || reason.contains("no server"),
                "{reason}"
            );
        }
        other => panic!("{other:?}"),
    }
}
