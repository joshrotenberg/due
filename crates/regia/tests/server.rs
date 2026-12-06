//! Server start, open and kill against real tmux.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use regia::server::{CONTROL_SESSION, MIN_TMUX, tmux_version};
use regia::transport::{Cmd, Socket};
use regia::{Server, ServerError};

fn tmux_ready() -> bool {
    let version = Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let ok = tmux_version(&version).is_some_and(|v| v >= MIN_TMUX);
    if !ok {
        eprintln!("skipping real tmux test: need tmux 3.7 or newer, found {version:?}");
    }
    ok
}

/// A socket path and state directory in a temporary directory. Any server
/// left at the socket is killed on drop.
struct Place {
    dir: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn socket(&self) -> Socket {
        Socket::Path(self.dir.path().join("tmux"))
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn builder(&self) -> regia::server::Builder {
        Server::builder("test")
            .socket(self.socket())
            .state_dir(self.state())
    }

    fn tmux(&self) -> Command {
        tmux(&self.socket())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = self.tmux().arg("kill-server").output();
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

fn sessions(mut command: Command) -> Vec<String> {
    let output = command
        .args(["list-sessions", "-F", "#{session_name}"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .expect("timed out")
}

#[tokio::test]
async fn start_open_and_kill() {
    if !tmux_ready() {
        return;
    }
    let place = Place::new();
    let server = within(place.builder().start()).await.unwrap();

    assert_eq!(sessions(place.tmux()), [CONTROL_SESSION]);
    let token = std::fs::read_to_string(place.state().join("token")).unwrap();
    assert_eq!(
        within(server.option("@regia-owner")).await.unwrap(),
        Some(token)
    );
    let remain = within(server.command(Cmd::new("show-options").args(["-gv", "remain-on-exit"])))
        .await
        .unwrap();
    assert_eq!(remain.text(), "on");

    let again = within(place.builder().start()).await.unwrap_err();
    assert!(
        matches!(again, ServerError::AlreadyRunning { .. }),
        "{again:?}"
    );

    let other = within(place.builder().open()).await.unwrap();
    within(other.set_option("@shared", "from other"))
        .await
        .unwrap();
    assert_eq!(
        within(server.option("@shared")).await.unwrap().as_deref(),
        Some("from other")
    );
    assert_eq!(within(server.option("@unset")).await.unwrap(), None);

    within(server.kill()).await.unwrap();
    assert!(sessions(place.tmux()).is_empty());
    assert!(!place.dir.path().join("tmux").exists(), "socket file left");
    assert!(!place.state().exists(), "state directory left");
    assert!(within(other.option("@shared")).await.is_err());

    let reopened = within(place.builder().open()).await.unwrap_err();
    assert!(
        matches!(reopened, ServerError::NotRunning { .. }),
        "{reopened:?}"
    );
}

#[tokio::test]
async fn open_or_start_starts_once() {
    if !tmux_ready() {
        return;
    }
    let place = Place::new();
    let first = within(place.builder().open_or_start()).await.unwrap();
    within(first.set_option("@mark", "1")).await.unwrap();
    let second = within(place.builder().open_or_start()).await.unwrap();
    assert_eq!(
        within(second.option("@mark")).await.unwrap().as_deref(),
        Some("1")
    );
    within(second.kill()).await.unwrap();
}

#[tokio::test]
async fn a_changed_token_makes_the_server_foreign() {
    if !tmux_ready() {
        return;
    }
    let place = Place::new();
    let server = within(place.builder().start()).await.unwrap();
    let token_file = place.state().join("token");
    let token = std::fs::read_to_string(&token_file).unwrap();

    std::fs::write(&token_file, "0".repeat(32)).unwrap();
    let error = within(place.builder().open()).await.unwrap_err();
    assert!(matches!(error, ServerError::Foreign { .. }), "{error:?}");

    // The handle that started it still owns it once the token is back.
    std::fs::write(&token_file, token).unwrap();
    within(server.kill()).await.unwrap();
}

#[tokio::test]
async fn a_server_regia_did_not_start_is_foreign() {
    if !tmux_ready() {
        return;
    }
    let place = Place::new();
    let status = place
        .tmux()
        .args(["-f", "/dev/null", "new-session", "-d", "-s", "theirs", "sh"])
        .status()
        .unwrap();
    assert!(status.success());

    let error = within(place.builder().open()).await.unwrap_err();
    assert!(matches!(error, ServerError::Foreign { .. }), "{error:?}");

    std::fs::create_dir_all(place.state()).unwrap();
    std::fs::write(place.state().join("token"), "f".repeat(32)).unwrap();
    let error = within(place.builder().open()).await.unwrap_err();
    assert!(matches!(error, ServerError::Foreign { .. }), "{error:?}");

    let error = within(place.builder().start()).await.unwrap_err();
    assert!(
        matches!(error, ServerError::AlreadyRunning { .. }),
        "{error:?}"
    );
    assert_eq!(sessions(place.tmux()), ["theirs"]);
}

/// The default socket is a name in tmux's own directory, where tmux can
/// leave the file behind after the server exits.
#[tokio::test]
async fn kill_removes_a_named_socket_file() {
    if !tmux_ready() {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let name = format!("t{}-{}", std::process::id(), line!());
    let socket = Socket::Name(format!("regia-{name}"));

    struct Cleanup(Socket, Option<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = tmux(&self.0).arg("kill-server").output();
            if let Some(path) = &self.1 {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let mut cleanup = Cleanup(socket, None);

    let server = within(Server::builder(&name).state_dir(state.path()).start())
        .await
        .unwrap();
    let path = within(server.command(Cmd::new("display-message").args(["-p", "#{socket_path}"])))
        .await
        .unwrap()
        .text();
    let path = Path::new(&path).to_owned();
    cleanup.1 = Some(path.clone());
    assert!(path.exists());

    within(server.kill()).await.unwrap();
    assert!(!path.exists(), "{} left behind", path.display());
}

#[tokio::test]
async fn invalid_names_are_refused() {
    let error = within(Server::builder("../x").start()).await.unwrap_err();
    assert!(matches!(error, ServerError::InvalidName(_)), "{error:?}");
}
