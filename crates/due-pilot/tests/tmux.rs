#![cfg(unix)]

use std::fs;
use std::io::{self, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use due_pilot::{Driver, Host, Machine, Mode, Output, Provider, Refusal, Roots, Start, State};
use tempfile::TempDir;

struct Tmux {
    temp: TempDir,
    roots: Roots,
    binary: PathBuf,
    stand_in: PathBuf,
    socket: Option<String>,
}

impl Tmux {
    fn new(provider: Provider) -> Option<Self> {
        let Some(binary) = Machine.executable("tmux") else {
            eprintln!("skipping real tmux test: tmux is not installed");
            return None;
        };
        // Keep the directory name short for Unix socket path limits.
        let temp = tempfile::Builder::new().prefix("dp").tempdir().unwrap();
        let roots = Roots::new(
            &temp.path().join("claude"),
            &temp.path().join("codex"),
            &temp.path().join("pilot"),
        );
        let Ok(python) = which::which("python3") else {
            eprintln!("skipping real tmux test: python3 is not installed");
            return None;
        };
        let fixture = temp.path().join("tui.py");
        fs::write(&fixture, include_bytes!("fixtures/tui.py")).unwrap();
        let stand_in = temp.path().join("test-tui");
        fs::write(
            &stand_in,
            format!(
                "#!/bin/sh\nexec {} {} {} \"$@\"\n",
                quote(&python),
                quote(&fixture),
                provider.name()
            ),
        )
        .unwrap();
        fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o700)).unwrap();
        let host = Self {
            temp,
            roots,
            binary,
            stand_in,
            socket: None,
        };
        let version = host.run("tmux", &["-V"], Mode::Capture).unwrap();
        assert!(version.success);
        let version = String::from_utf8(version.stdout).unwrap();
        if !due_pilot::supported_tmux(&version) {
            eprintln!(
                "skipping real tmux test: {} is older than the required tmux 3.7",
                version.trim()
            );
            return None;
        }
        Some(host)
    }

    fn isolate(&self, command: &mut Command) {
        command
            .env("PILOT_STATE_DIR", &self.roots.pilot_state)
            .env("TMUX_TMPDIR", self.temp.path())
            .env(
                "CLAUDE_CONFIG_DIR",
                self.roots.claude_projects.parent().unwrap(),
            )
            .env("CODEX_HOME", self.roots.codex_sessions.parent().unwrap())
            .env("TERM", "xterm-256color")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
    }

    fn prepare(&mut self) {
        // Compute the socket before a start attempt so Drop covers panics
        // and partial starts. The independent TMUX_TMPDIR scopes every call.
        let dir = self.temp.path().canonicalize().unwrap();
        let hash = <sha2::Sha256 as sha2::Digest>::digest(dir.to_str().unwrap().as_bytes());
        let id: String = hash[..4].iter().map(|byte| format!("{byte:02x}")).collect();
        self.socket = Some(format!("pilot-{id}"));
    }

    fn driver(&self) -> Driver<'_> {
        Driver::new(self.roots.clone(), self, self.temp.path()).unwrap()
    }

    fn socket_path(&self) -> PathBuf {
        let output = self
            .server_command(&["display-message", "-p", "#{socket_path}"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let path = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim_end())
            .canonicalize()
            .unwrap();
        assert!(path.starts_with(self.temp.path().canonicalize().unwrap()));
        assert_eq!(path.file_name().unwrap().to_str(), self.socket.as_deref());
        path
    }

    fn server_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .args(["-L", self.socket.as_deref().unwrap()])
            .args(args);
        self.isolate(&mut command);
        command
    }
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}

impl Host for Tmux {
    fn executable(&self, name: &str) -> Option<PathBuf> {
        assert!(matches!(name, "claude" | "codex"));
        Some(self.stand_in.clone())
    }

    fn run(&self, program: &str, args: &[&str], mode: Mode<'_>) -> io::Result<Output> {
        if program == "git" {
            return Ok(Output::default());
        }
        assert_eq!(program, "tmux");
        if args != ["-V"] {
            assert_eq!(args[0], "-L");
            assert_eq!(Some(args[1]), self.socket.as_deref());
        }
        let mut command = Command::new(&self.binary);
        match mode {
            Mode::Start(env) => {
                command.env_clear().envs(env);
            }
            Mode::Capture => {}
            Mode::Control(input) => {
                let mut file = tempfile::tempfile()?;
                file.write_all(input.as_bytes())?;
                file.rewind()?;
                command.stdin(file);
            }
            Mode::Attach => {
                // Give the client a terminal even when the test runner has none.
                command = Command::new("python3");
                command.args([
                    "-c",
                    "import pty, sys; sys.exit(pty.spawn(sys.argv[1:]) != 0)",
                ]);
                command.arg(&self.binary);
            }
            other => panic!("unexpected process mode {other:?}"),
        }
        command.args(args);
        self.isolate(&mut command);
        let output = command.output()?;
        if output.status.success()
            && args.get(2) == Some(&"paste-buffer")
            && self.temp.path().join("take-after-paste").exists()
        {
            fs::write(self.temp.path().join("pasted"), "")?;
            eventually(|| self.driver().list().unwrap()[0].taken);
        }
        Ok(output.into())
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        if self.socket.is_some() {
            let _ = self.server_command(&["kill-server"]).output();
        }
    }
}

fn eventually(mut ready: impl FnMut() -> bool) {
    let began = Instant::now();
    while !ready() {
        assert!(
            began.elapsed() < Duration::from_secs(3),
            "timed out waiting for tmux"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn claude_dialog_refusal_fast_answer_stop_and_resume() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    let pilot = tmux.driver();
    let options = Start::new(Provider::Claude);
    let started = pilot.start(&options).unwrap();
    assert_eq!(pilot.list().unwrap(), std::slice::from_ref(&started));
    assert_eq!(
        pilot.start(&options).unwrap_err().reason(),
        Some(Refusal::OpenElsewhere)
    );
    assert!(pilot.screen().unwrap().at_prompt);

    pilot.key(&["d".into()]).unwrap();
    eventually(|| pilot.screen().unwrap().text.contains("Trust this folder?"));
    assert_eq!(
        pilot.say("do not send").unwrap_err().reason(),
        Some(Refusal::NotAtPrompt)
    );
    assert!(pilot.screen().unwrap().text.contains("Trust this folder?"));
    pilot.key(&["c".into()]).unwrap();
    eventually(|| pilot.screen().unwrap().at_prompt);

    let answer = pilot.say("hello, world\nwith Unicode β").unwrap();
    assert_eq!(
        answer.text.as_deref(),
        Some("Answer: hello, world\nwith Unicode β")
    );
    assert_eq!(pilot.wait(None).unwrap(), answer);
    let id = started.session_id.unwrap();
    let file = pilot.list().unwrap()[0].file.clone().unwrap();
    let socket = tmux.socket_path();
    assert!(socket.exists());
    assert_eq!(
        pilot.stop().unwrap().session_id.as_deref(),
        Some(id.as_str())
    );
    assert!(!socket.exists());
    assert!(file.is_file());
    assert!(pilot.list().unwrap().is_empty());
    assert_eq!(
        pilot.screen().unwrap_err().reason(),
        Some(Refusal::NoSession)
    );
    let first_turn = fs::read_to_string(&file).unwrap();
    assert!(!first_turn.contains("unexpected"));

    let mut resume = options;
    resume.resume = Some(id[..8].to_owned());
    assert_eq!(
        pilot.start(&resume).unwrap().session_id.as_deref(),
        Some(id.as_str())
    );
    assert_eq!(
        pilot.say("resumed").unwrap().text.as_deref(),
        Some("Answer: resumed")
    );
    let transcript = fs::read_to_string(file).unwrap();
    assert!(
        transcript
            .strip_prefix(&first_turn)
            .unwrap()
            .contains("resumed")
    );
    pilot.key(&["x".into()]).unwrap();
    eventually(|| pilot.list().unwrap()[0].state == State::Exited);
    assert_eq!(
        pilot.say("refuse").unwrap_err().reason(),
        Some(Refusal::Exited)
    );
    pilot.stop().unwrap();
}

#[test]
fn taking_the_keyboard_blocks_input_until_detach() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    let pilot = tmux.driver();
    pilot.start(&Start::new(Provider::Claude)).unwrap();
    let before = pilot.screen().unwrap();
    with_client(&tmux, false, false, || {
        eventually(|| pilot.list().unwrap()[0].state == State::Taken);
        assert_eq!(
            pilot.say("held").unwrap_err().reason(),
            Some(Refusal::Taken)
        );
        assert_eq!(
            pilot.key(&["d".into()]).unwrap_err().reason(),
            Some(Refusal::Taken)
        );
        assert_eq!(pilot.screen().unwrap(), before);
        assert!(pilot.list().unwrap()[0].file.is_none());
    });
    assert_eq!(pilot.list().unwrap()[0].state, State::Idle);
    assert_eq!(
        pilot.say("after detach").unwrap().text.as_deref(),
        Some("Answer: after detach")
    );

    pilot.stop().unwrap();
}

fn with_client(tmux: &Tmux, read_only: bool, after_paste: bool, check: impl FnOnce()) {
    thread::scope(|scope| {
        let client = scope.spawn(|| {
            if after_paste {
                eventually(|| tmux.temp.path().join("pasted").exists());
            }
            if read_only {
                tmux.driver().watch()
            } else {
                tmux.driver().take()
            }
        });
        // Release the blocking attach before the scope joins it, even if an assertion fails.
        struct StopOnDrop<'a>(&'a Tmux);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                if thread::panicking() {
                    let _ = self.0.server_command(&["kill-server"]).output();
                }
            }
        }
        let _stop = StopOnDrop(tmux);
        check();
        let detached = tmux
            .server_command(&["detach-client", "-s", "=pilot"])
            .output()
            .unwrap();
        assert!(
            detached.status.success(),
            "{}",
            String::from_utf8_lossy(&detached.stderr)
        );
        client.join().unwrap().unwrap();
    });
}

#[test]
fn codex_discovers_the_rollout_of_a_fast_first_prompt() {
    let Some(mut tmux) = Tmux::new(Provider::Codex) else {
        return;
    };
    tmux.prepare();
    let pilot = tmux.driver();
    assert!(
        pilot
            .start(&Start::new(Provider::Codex))
            .unwrap()
            .session_id
            .is_none()
    );
    assert!(!tmux.roots.codex_sessions.exists());
    let answer = pilot.say("first").unwrap();
    assert_eq!(answer.text.as_deref(), Some("Answer: first"));
    assert_eq!(
        answer.session_id.as_deref(),
        Some("019ac2f4-7b1e-7c53-9a41-0d2f6e8b1c77")
    );
    assert_eq!(pilot.wait(Some(Duration::ZERO)).unwrap(), answer);
    assert_eq!(pilot.stop().unwrap().session_id, answer.session_id);
}

#[test]
fn a_multiline_prompt_needs_bracketed_paste() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    fs::write(tmux.temp.path().join("no-bracket"), "").unwrap();
    let pilot = tmux.driver();
    pilot.start(&Start::new(Provider::Claude)).unwrap();
    let err = pilot.say("one\rtwo").unwrap_err();
    assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
    assert!(err.to_string().contains("bracketed paste"));
    assert!(!tmux.temp.path().join("received-raw-key").exists());
    assert!(pilot.list().unwrap()[0].file.is_none());
}

#[test]
fn a_dialog_appearing_after_paste_holds_enter() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    fs::write(tmux.temp.path().join("dialog-after-paste"), "").unwrap();
    let pilot = tmux.driver();
    pilot.start(&Start::new(Provider::Claude)).unwrap();
    let err = pilot.say("1").unwrap_err();
    assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
    assert!(err.to_string().contains("Enter was not pressed"));
    assert!(
        pilot
            .screen()
            .unwrap()
            .text
            .contains("1. Trust and continue")
    );
    assert!(pilot.list().unwrap()[0].file.is_none());
    pilot.key(&["c".into()]).unwrap();
    eventually(|| pilot.screen().unwrap().text == "› 1");
    pilot.key(&["C-u".into()]).unwrap();
    eventually(|| pilot.screen().unwrap().text.trim_end() == "›");
    fs::remove_file(tmux.temp.path().join("dialog-after-paste")).unwrap();
    assert_eq!(
        pilot.say("new prompt").unwrap().text.as_deref(),
        Some("Answer: new prompt")
    );
}

#[test]
fn takeover_after_paste_reuses_only_the_same_draft() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    fs::write(tmux.temp.path().join("take-after-paste"), "").unwrap();
    let pilot = tmux.driver();
    pilot.start(&Start::new(Provider::Claude)).unwrap();
    let prompt = "fix the failing test after reviewing it";
    with_client(&tmux, false, true, || {
        let err = pilot.say(prompt).unwrap_err();
        assert_eq!(err.reason(), Some(Refusal::Taken));
        assert!(err.to_string().contains("Enter was not pressed"));
        // A person appends one character while the writable client has the keyboard.
        assert!(
            tmux.server_command(&["send-keys", "-t", "%0", "!"])
                .status()
                .unwrap()
                .success()
        );
        eventually(|| pilot.screen().unwrap().text.ends_with('!'));
    });
    let err = pilot.say(prompt).unwrap_err();
    assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
    assert!(err.to_string().contains("prompt Due left"));
    assert_eq!(pilot.screen().unwrap().text, format!("› {prompt}!"));
    assert!(pilot.list().unwrap()[0].file.is_none());
    pilot.key(&["BSpace".into()]).unwrap();
    eventually(|| pilot.screen().unwrap().text == format!("› {prompt}"));
    let err = pilot.say("something else").unwrap_err();
    assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
    assert!(err.to_string().contains(&format!("{prompt:?}")));
    assert_eq!(
        pilot.say(prompt).unwrap().text,
        Some(format!("Answer: {prompt}"))
    );
}

#[test]
fn copy_mode_and_read_only_watcher_allow_say() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    let pilot = tmux.driver();
    pilot.start(&Start::new(Provider::Claude)).unwrap();
    assert!(
        tmux.server_command(&["copy-mode", "-t", "%0"])
            .status()
            .unwrap()
            .success()
    );
    with_client(&tmux, true, false, || {
        eventually(|| pilot.list().unwrap()[0].watching == 1);
        let mode = tmux
            .server_command(&["display-message", "-p", "-t", "%0", "#{pane_in_mode}"])
            .output()
            .unwrap();
        assert_eq!(mode.stdout, b"1\n");

        assert_eq!(
            pilot.say("one\r\ntwo\rthree").unwrap().text.as_deref(),
            Some("Answer: one\ntwo\nthree")
        );
    });
}

#[test]
fn a_turn_started_at_the_keyboard_blocks_say() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    let pilot = tmux.driver();
    pilot.start(&Start::new(Provider::Claude)).unwrap();
    pilot.key(&["o".into()]).unwrap();
    eventually(|| pilot.list().unwrap()[0].state == State::Working);
    assert_eq!(
        pilot.say("second").unwrap_err().reason(),
        Some(Refusal::TurnOpen)
    );
    assert!(!pilot.screen().unwrap().text.contains("second"));
}

#[test]
fn both_state_and_live_server_must_belong_to_due() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    let pilot = tmux.driver();
    let state = pilot
        .start(&Start::new(Provider::Claude))
        .unwrap()
        .state_dir;
    fs::remove_file(state.join("owner")).unwrap();
    for has_owner in [false, true] {
        if has_owner {
            fs::write(state.join("owner"), "due").unwrap();
            assert!(
                tmux.server_command(&["set-option", "-su", "@due-owner"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        for err in [
            pilot.say("test").unwrap_err(),
            pilot.key(&["x".into()]).unwrap_err(),
            pilot.stop().unwrap_err(),
            pilot.take().unwrap_err(),
        ] {
            assert_eq!(err.reason(), Some(Refusal::OpenElsewhere));
            if has_owner {
                assert!(err.to_string().contains("stale"));
            }
        }
        assert!(pilot.screen().unwrap().at_prompt);
        assert_eq!(pilot.list().unwrap()[0].state, State::Idle);
    }
}

#[test]
fn an_executable_lost_at_launch_leaves_no_pilot() {
    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    fs::remove_file(&tmux.stand_in).unwrap();
    let driver = tmux.driver();
    let error = driver.start(&Start::new(Provider::Claude)).unwrap_err();
    assert!(
        matches!(error, due_pilot::Error::NotFound("claude")),
        "{error}"
    );
    assert!(driver.list().unwrap().is_empty());
    assert!(
        !tmux
            .server_command(&["list-sessions"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn idle_hints_word_wrap_and_large_paste_placeholders_accept_prompts() {
    for provider in [Provider::Claude, Provider::Codex] {
        let Some(mut tmux) = Tmux::new(provider) else {
            return;
        };
        tmux.prepare();
        fs::write(tmux.temp.path().join("composer-hints"), "").unwrap();
        fs::write(tmux.temp.path().join("render-paste"), "").unwrap();
        let pilot = tmux.driver();
        pilot.start(&Start::new(provider)).unwrap();
        if provider == Provider::Codex {
            assert!(
                pilot
                    .screen()
                    .unwrap()
                    .text
                    .contains("Ask Codex to do anything")
            );
        }
        // At 132 columns the last word crosses the right margin.
        let wrapped = "abcdef ".repeat(20);
        assert_eq!(wrapped.len(), 140);
        let large = match provider {
            Provider::Claude => ["line"; 15].join("\n"),
            Provider::Codex => "z".repeat(3500),
        };
        let numbered = format!("1. {} {}", "a".repeat(127), "b".repeat(9));
        assert_eq!(numbered.len(), 140);
        for prompt in [&wrapped[..], &numbered, &large, "\nFirst nonblank line"] {
            let answer = pilot.say(prompt).unwrap();
            assert_eq!(answer.text, Some(format!("Answer: {prompt}")));
            if provider == Provider::Claude {
                assert!(pilot.screen().unwrap().text.contains("Explain the changes"));
            }
        }
    }
}

#[test]
fn a_recorded_placeholder_needs_the_same_count_before_enter() {
    for provider in [Provider::Claude, Provider::Codex] {
        let Some(mut tmux) = Tmux::new(provider) else {
            return;
        };
        tmux.prepare();
        for flag in ["take-after-paste", "render-paste"] {
            fs::write(tmux.temp.path().join(flag), "").unwrap();
        }
        let pilot = tmux.driver();
        pilot.start(&Start::new(provider)).unwrap();
        let (draft, edit, changed, original) = match provider {
            Provider::Claude => (["prompt"; 15].join("\n"), "C-j", "+15 lines]", "+14 lines]"),
            Provider::Codex => ("🐳".repeat(3500), "!", "3501 chars]", "3500 chars]"),
        };
        with_client(&tmux, false, true, || {
            assert_eq!(
                pilot.say(&draft).unwrap_err().reason(),
                Some(Refusal::Taken)
            );
            assert!(
                tmux.server_command(&["send-keys", "-t", "%0", edit])
                    .status()
                    .unwrap()
                    .success()
            );
            eventually(|| pilot.screen().unwrap().text.ends_with(changed));
        });
        let err = pilot.say(&draft).unwrap_err();
        assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
        assert!(err.to_string().contains("prompt Due left"));
        assert!(pilot.screen().unwrap().text.ends_with(changed));
        assert!(pilot.list().unwrap()[0].file.is_none());
        pilot.key(&["BSpace".into()]).unwrap();
        eventually(|| pilot.screen().unwrap().text.ends_with(original));
        assert_eq!(
            pilot.say(&draft).unwrap().text,
            Some(format!("Answer: {draft}"))
        );
    }
}

#[test]
fn stop_removes_the_socket_of_a_server_that_is_already_gone() {
    use std::os::unix::net::UnixListener;

    let Some(mut tmux) = Tmux::new(Provider::Claude) else {
        return;
    };
    tmux.prepare();
    let pilot = tmux.driver();
    pilot.start(&Start::new(Provider::Claude)).unwrap();
    let path = tmux.socket_path();
    assert!(
        tmux.server_command(&["kill-server"])
            .status()
            .unwrap()
            .success()
    );
    if !path.exists() {
        // Some tmux versions unlink on exit. Recreate a socket with no listener.
        drop(UnixListener::bind(&path).unwrap());
    }
    assert!(pilot.stop().unwrap().already_gone);
    assert!(!path.exists());
}
