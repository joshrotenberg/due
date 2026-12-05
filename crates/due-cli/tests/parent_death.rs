#![cfg(target_os = "linux")]

mod support;

use std::{
    fs, io,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(20);

struct Children {
    due: Child,
    pid_file: PathBuf,
}

impl Drop for Children {
    fn drop(&mut self) {
        let _ = self.due.kill();
        let _ = self.due.wait();
        // Claim the filename if startup timed out. A late fixture then fails
        // its link and exits before it can become a sleeper.
        if fs::File::create_new(&self.pid_file).is_err()
            && let Some(pid) = self.provider_pid()
        {
            // The fixture writes its own positive PID and execs sleep in place.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

impl Children {
    fn start(root: &Path, configure: impl FnOnce(&mut Command, &Path)) -> Self {
        let binary = root.join("fake-provider");
        fs::write(
            &binary,
            r#"#!/bin/sh
if [ "${1:-}" = --version ]; then
    printf 'codex-cli 0.172.0\n'
    exit 0
fi
case " $* " in
    *" mcp list --json "*) printf '[]\n'; exit 0 ;;
esac
echo "$$" > "$DUE_TEST_DIR/starting" &&
    ln "$DUE_TEST_DIR/starting" "$DUE_TEST_DIR/pid" &&
    exec sleep 600
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();

        let mut command = support::due_command();
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("TMPDIR", root)
            .env("DUE_TEST_DIR", root)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        configure(&mut command, &binary);
        Self {
            due: command.spawn().unwrap(),
            pid_file: root.join("pid"),
        }
    }

    fn provider_pid(&self) -> Option<libc::pid_t> {
        fs::read_to_string(&self.pid_file)
            .ok()?
            .trim()
            .parse()
            .ok()
            .filter(|pid| *pid > 0)
    }

    fn assert_provider_dies(mut self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let pid = loop {
            if let Some(pid) = self.provider_pid()
                && fs::read_to_string(format!("/proc/{pid}/comm"))
                    .is_ok_and(|name| name == "sleep\n")
            {
                break pid;
            }
            assert_eq!(self.due.try_wait().unwrap(), None, "Due exited at startup");
            assert!(
                Instant::now() < deadline,
                "fake provider never became a sleeper"
            );
            thread::sleep(POLL);
        };

        self.due.kill().unwrap();
        assert_eq!(self.due.wait().unwrap().signal(), Some(libc::SIGKILL));

        let deadline = Instant::now() + Duration::from_secs(10);
        while !stopped(pid) {
            assert!(
                Instant::now() < deadline,
                "provider {pid} survived SIGKILL of Due"
            );
            thread::sleep(POLL);
        }
        // Disarm cleanup as soon as the provider is gone.
        fs::remove_file(&self.pid_file).unwrap();
    }
}

fn stopped(pid: libc::pid_t) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        // The parenthesized command name may contain spaces and parentheses.
        Ok(stat) => stat.rsplit_once(") ").unwrap().1.starts_with('Z'),
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => panic!("reading process state for provider {pid}: {error}"),
    }
}

#[test]
fn run_providers_die_with_due() {
    // A traced run streams the provider's output, a separate spawn path.
    for (provider, traced) in [
        ("claude", false),
        ("claude", true),
        ("codex", false),
        ("codex", true),
    ] {
        let root = tempfile::tempdir().unwrap();
        Children::start(root.path(), |cmd, binary| {
            cmd.args([
                "run",
                "--provider",
                provider,
                "--prompt",
                "test",
                "--binary",
            ])
            .arg(binary);
            if traced {
                cmd.arg("--trace=json").stderr(Stdio::null());
            }
        })
        .assert_provider_dies();
    }
}

#[cfg(feature = "mcp-stdio")]
#[test]
fn resident_workers_die_with_mcp() {
    for provider in ["claude", "codex"] {
        resident_worker_dies_with_mcp(provider);
    }
}

#[cfg(feature = "mcp-stdio")]
fn resident_worker_dies_with_mcp(provider: &str) {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let binary_env = match provider {
        "claude" => "DUE_MCP_CLAUDE_BINARY",
        _ => "DUE_MCP_CODEX_BINARY",
    };
    let mut children = Children::start(root.path(), |cmd, binary| {
        cmd.arg("mcp").env(binary_env, binary).stdin(Stdio::piped());
    });
    // MCP processes the handshake frames in order. Keep stdin open so EOF
    // cannot trigger cooperative shutdown before the test kills the server.
    let input = children.due.stdin.as_mut().unwrap();
    for frame in [
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                       "clientInfo": {"name": "test", "version": "1"}}
        }),
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "spawn", "arguments": {"provider": provider, "prompt": "test"}}
        }),
    ] {
        writeln!(input, "{frame}").unwrap();
    }
    children.assert_provider_dies();
}
