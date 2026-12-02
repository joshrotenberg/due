use super::*;
use std::{
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::Path,
    ptr,
};

fn new_session(command: &mut Command, slave: Option<File>) {
    // SAFETY: the child uses only async-signal-safe calls before exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            if let Some(slave) = &slave
                && libc::ioctl(slave.as_raw_fd(), libc::TIOCSCTTY as _, 0) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn attach_terminal(command: &mut Command) -> File {
    let mut master = -1;
    let mut slave = -1;
    // SAFETY: openpty initializes the two descriptors on success. The other
    // arguments are optional and request the default terminal settings.
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ),
            0,
            "{}",
            io::Error::last_os_error()
        );
        let master = File::from_raw_fd(master);
        let slave = File::from_raw_fd(slave);
        for file in [&master, &slave] {
            assert_ne!(
                libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
                -1,
                "{}",
                io::Error::last_os_error()
            );
        }
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        assert_ne!(flags, -1, "{}", io::Error::last_os_error());
        assert_ne!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
            -1,
            "{}",
            io::Error::last_os_error()
        );
        new_session(command, Some(slave));
        master
    }
}

fn run_with_terminal(command: &mut Command) -> Output {
    let terminal = attach_terminal(command);
    finish_with_terminal(command.spawn().unwrap(), terminal).0
}

fn finish_with_terminal(mut child: Child, mut terminal: File) -> (Output, String) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut transcript = Vec::new();
    loop {
        let mut buffer = [0; 1024];
        loop {
            match terminal.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => transcript.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                // Linux reports EIO when the slave closes.
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                Err(error) => panic!("cannot read test terminal: {error}"),
            }
        }
        if child.try_wait().unwrap().is_some() {
            return (
                child.wait_with_output().unwrap(),
                String::from_utf8_lossy(&transcript).into_owned(),
            );
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "editor invocation exceeded the test deadline. terminal={:?} stderr={:?}",
                String::from_utf8_lossy(&transcript),
                String::from_utf8_lossy(&output.stderr),
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn install_editor(fixture: &Fixture, name: &str, body: &str) -> PathBuf {
    let path = fixture.root.path().join("bin").join(name);
    fs::write(
        &path,
        format!(
            "#!/bin/sh\nset -eu\n\
             [ -t 0 ] && [ -t 1 ] && [ -t 2 ] || exit 90\n\
             for path do :; done\n\
             printf '%s' \"$path\" > \"$DUE_TEST_DIR/editor-path\"\n{body}\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}

fn editor_command(fixture: &Fixture, body: &str) -> Command {
    let editor = install_editor(fixture, "fixture-editor", body);
    let mut command = fixture.command("success");
    command
        .args(["--editor", "--output", "json"])
        .env("TMPDIR", fixture.root.path())
        .env("VISUAL", "")
        .env("EDITOR", quoted(&editor));
    command
}

fn edited_path(fixture: &Fixture) -> PathBuf {
    PathBuf::from(String::from_utf8(fixture.capture("editor-path")).unwrap())
}

fn assert_cleaned_up(fixture: &Fixture) {
    let path = edited_path(fixture);
    assert_eq!(path.file_name().unwrap(), "due-prompt.md");
    assert!(!path.parent().unwrap().exists());
}

fn assert_editor_not_started(fixture: &Fixture) {
    assert!(!fixture.root.path().join("capture/editor-path").exists());
    assert!(!fixture.was_spawned());
}

fn assert_saved(fixture: &Fixture, output: &Output) -> PathBuf {
    let path = edited_path(fixture);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("prompt was saved to {}", path.display())),
        "{stderr}"
    );
    assert!(stderr.contains("temporary directory"), "{stderr}");
    assert!(stderr.contains("may be removed by the system"), "{stderr}");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    path
}

#[test]
fn editor_sends_exact_text_to_both_providers_and_prefers_visual() {
    for provider in ["claude", "codex"] {
        let fixture = Fixture::new(provider);
        let visual = install_editor(
            &fixture,
            "visual with spaces",
            r#"[ "$#" -eq 2 ] && [ "$1" = "--fixture-argument" ] && [ ! -s "$path" ] || exit 91
printf '# Heading\nbody\n\n' > "$path""#,
        );
        let mut command = editor_command(&fixture, "exit 92");
        let output = run_with_terminal(
            command
                .args(["--provider", provider])
                .env("VISUAL", format!("{} --fixture-argument", quoted(&visual))),
        );
        result(&output, 0, "succeeded");
        assert_eq!(fixture.capture("stdin"), b"# Heading\nbody\n\n");
        assert_cleaned_up(&fixture);
    }
}

#[test]
fn editor_falls_back_to_vi_when_both_variables_are_empty_or_unset() {
    let fixture = Fixture::new("codex");
    install_editor(&fixture, "vi", r#"printf 'from vi' > "$path""#);
    install_editor(&fixture, "sh", "exit 92");
    let mut command = editor_command(&fixture, "exit 92");
    let output = run_with_terminal(
        command
            .args(["--provider", "codex"])
            .env_remove("EDITOR")
            .env(
                "PATH",
                format!(
                    "{}:/bin:/usr/bin",
                    fixture.root.path().join("bin").display()
                ),
            ),
    );
    result(&output, 0, "succeeded");
    assert_eq!(fixture.capture("stdin"), b"from vi");
    assert_cleaned_up(&fixture);
}

#[test]
fn editor_falls_back_to_editor_when_visual_is_whitespace() {
    let fixture = Fixture::new("codex");
    let output = run_with_terminal(
        editor_command(&fixture, r#"printf 'from EDITOR' > "$path""#)
            .args(["--provider", "codex"])
            .env("VISUAL", " \t\n"),
    );
    result(&output, 0, "succeeded");
    assert_eq!(fixture.capture("stdin"), b"from EDITOR");
    assert_cleaned_up(&fixture);
}

#[test]
fn editor_amends_request_prompts_and_keeps_terminal_output_out_of_result_file() {
    for from_stdin in [false, true] {
        let fixture = Fixture::new("codex");
        let request = json!({"schema_version":1,"provider":"codex","prompt":"# Draft\n"});
        let result_file = fixture.root.path().join("result.json");
        let mut command = editor_command(
            &fixture,
            r#"[ "$(/bin/cat "$path")" = '# Draft' ] || exit 91
printf 'amended\n' >> "$path"
printf 'editor stdout\n'
printf 'editor stderr\n' >&2"#,
        );
        command
            .arg("--request")
            .stdout(File::create(&result_file).unwrap());
        let terminal = attach_terminal(&mut command);
        let mut child = if from_stdin {
            command.arg("-").stdin(Stdio::piped()).spawn().unwrap()
        } else {
            command.arg(fixture.request(&request)).spawn().unwrap()
        };
        if from_stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(request.to_string().as_bytes())
                .unwrap();
        }
        let (mut output, transcript) = finish_with_terminal(child, terminal);
        assert!(output.stdout.is_empty());
        assert!(
            output.stderr.is_empty(),
            "terminal={transcript:?} stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(transcript.contains("editor stdout"), "{transcript}");
        assert!(transcript.contains("editor stderr"), "{transcript}");
        output.stdout = fs::read(result_file).unwrap();
        result(&output, 0, "succeeded");
        assert_eq!(fixture.capture("stdin"), b"# Draft\namended\n");
        assert_cleaned_up(&fixture);
    }
}

#[test]
fn editor_adds_instructions_after_editing_request_prompt() {
    let fixture = Fixture::new("codex");
    let request = fixture.request(&json!({
        "schema_version": 1, "provider": "codex", "prompt": "# Draft\n",
        "instructions": "Private standing instructions"
    }));
    let output = run_with_terminal(
        editor_command(
            &fixture,
            r#"[ "$(/bin/cat "$path")" = '# Draft' ] || exit 91
printf 'amended\n' >> "$path""#,
        )
        .arg("--request")
        .arg(request),
    );
    result(&output, 0, "succeeded");
    assert_eq!(
        fixture.capture("stdin"),
        b"Private standing instructions\n\n# Draft\namended\n"
    );
    assert_cleaned_up(&fixture);
}

#[test]
fn editor_discards_empty_whitespace_and_failed_edits() {
    for (body, message) in [
        (":", "prompt must not be empty"),
        (r#"printf ' \t\n' > "$path""#, "prompt must not be empty"),
        (r#"printf 'discard me' > "$path"; exit 7"#, "exit status: 7"),
        (
            r#"printf 'discard me' > "$path"; kill -TERM "$$""#,
            "signal",
        ),
    ] {
        let fixture = Fixture::new("claude");
        let output =
            run_with_terminal(editor_command(&fixture, body).args(["--provider", "claude"]));
        let stderr = String::from_utf8_lossy(&output.stderr);
        result(&output, 2, "failed");
        assert!(
            stderr.contains(message)
                || (message == "signal" && stderr.contains("exit status: 143")),
            "{stderr}"
        );
        if message != "prompt must not be empty" {
            assert!(stderr.contains("fixture-editor"), "{stderr}");
        }
        assert!(!fixture.was_spawned());
        assert_cleaned_up(&fixture);
    }
}

#[test]
fn editor_rejects_missing_terminal_and_conflicting_prompt_sources() {
    let fixture = Fixture::new("claude");
    let mut command = editor_command(&fixture, "exit 92");
    command.args(["--provider", "claude"]);
    new_session(&mut command, None);
    let output = run(&mut command);
    result(&output, 2, "failed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for text in ["needs a terminal", "-p", "--stdin"] {
        assert!(stderr.contains(text), "{stderr}");
    }
    for args in [&["-p", "conflict"][..], &["--stdin"]] {
        let output = run(editor_command(&fixture, "exit 92")
            .args(["--provider", "claude"])
            .args(args));
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
    }
    assert_editor_not_started(&fixture);
}

#[test]
fn editor_waits_for_request_option_provider_and_resume_validation() {
    let fixture = Fixture::new("claude");
    let codex = fixture.root.path().join("codex");
    let archived = codex.join("archived_sessions");
    fs::create_dir_all(&archived).unwrap();
    let id = "01a22497-bb5c-75e3-848e-ac796bcf919b";
    fs::write(
        archived.join(format!("rollout-2026-11-28T15-57-33-{id}.jsonl")),
        "",
    )
    .unwrap();
    for (args, exit, message) in [
        (
            &["--request", "missing.json"][..],
            2,
            "cannot read --request",
        ),
        (&["--schema", "missing.json"], 2, "cannot read --schema"),
        (&["--cwd", "missing-dir"], 2, "invalid working directory"),
        (&["--resume", id], 2, "belongs to codex"),
        (&["--", "--output-format", "text"], 2, "--output-format"),
        (&["--trace-file", "capture"], 1, "create trace file"),
        (&["--trace-interval", "1s"], 2, "--trace-interval requires"),
    ] {
        let mut command = editor_command(&fixture, "exit 92");
        command
            .args(["--provider", "claude"])
            .env("CODEX_HOME", &codex)
            .env("CLAUDE_CONFIG_DIR", fixture.root.path().join("claude"))
            .args(args);
        new_session(&mut command, None);
        let output = run(&mut command);
        result(&output, exit, "failed");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert_editor_not_started(&fixture);
    }
}

#[test]
fn editor_saves_private_file_on_spawn_failure_and_invalid_prompt() {
    for (missing_at_start, body, exit, message, expected) in [
        (
            true,
            r#"printf 'save these edits\n' > "$path""#,
            127,
            "No such file",
            Some(&b"save these edits\n"[..]),
        ),
        (
            false,
            r#"printf 'save these edits\n' > "$path"; /bin/rm bin/fake-provider"#,
            127,
            "No such file",
            Some(&b"save these edits\n"[..]),
        ),
        (
            false,
            r#"printf '\377' > "$path""#,
            1,
            "valid UTF-8",
            Some(&b"\xff"[..]),
        ),
        (
            false,
            r#"/bin/dd if=/dev/zero bs=1048577 count=1 of="$path" 2>/dev/null"#,
            2,
            "at most 1 MiB",
            None,
        ),
    ] {
        let fixture = Fixture::new("codex");
        if missing_at_start {
            fs::remove_file(fixture.root.path().join("bin/fake-provider")).unwrap();
        }
        let output =
            run_with_terminal(editor_command(&fixture, body).args(["--provider", "codex"]));
        result(&output, exit, "failed");
        assert!(!fixture.was_spawned());
        let path = assert_saved(&fixture, &output);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(message), "{stderr}");
        let bytes = fs::read(&path).unwrap();
        if let Some(expected) = expected {
            assert_eq!(bytes, expected);
        } else {
            assert_eq!(bytes.len(), 1024 * 1024 + 1);
        }
    }
}

#[test]
fn editor_saves_the_file_after_a_provider_failure_and_removes_it_on_success() {
    let fixture = Fixture::new("claude");
    for (mode, exit, status) in [("nonzero", 1, "failed"), ("success", 0, "succeeded")] {
        let output = run_with_terminal(
            editor_command(
                &fixture,
                r#"printf 'task' > "$path.new"
/bin/chmod 644 "$path.new"
/bin/mv "$path.new" "$path""#,
            )
            .args(["--provider", "claude"])
            .env("DUE_TEST_MODE", mode),
        );
        result(&output, exit, status);
        assert!(fixture.was_spawned());
        if exit == 0 {
            assert_cleaned_up(&fixture);
        } else {
            assert_eq!(fs::read(assert_saved(&fixture, &output)).unwrap(), b"task");
        }
    }
}

#[test]
fn editor_runs_in_dry_run_and_the_plan_reports_only_the_prompt_size() {
    let fixture = Fixture::new("claude");
    let output = run_with_terminal(
        editor_command(&fixture, r#"printf 'private prompt\n' > "$path""#).args([
            "--provider",
            "claude",
            "--dry-run",
        ]),
    );
    let plan = result(&output, 0, "planned");
    assert_eq!(plan["invocation"]["stdin_bytes"], b"private prompt\n".len());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private prompt"));
    assert!(!fixture.was_spawned());
    assert_cleaned_up(&fixture);
}

#[test]
fn editor_provider_arguments_match_prompt_flag_and_dry_run() {
    let prompt = "compare the prompt sources\n";
    for provider in ["claude", "codex"] {
        for trace in [&[][..], &["--trace=json"]] {
            let fixture = Fixture::new(provider);
            let output = run(fixture
                .command("success_stderr")
                .args([
                    "--provider",
                    provider,
                    "-p",
                    prompt,
                    "--output",
                    "json",
                    "--cwd",
                    "project",
                ])
                .args(trace));
            result(&output, 0, "succeeded");
            let argv = stable_argv(fixture.argv());
            if trace.is_empty() {
                assert!(
                    std::str::from_utf8(&output.stderr)
                        .unwrap()
                        .contains("fixture progress diagnostic")
                );
            }
            let expected_stderr = output.stderr;
            let body = r#"printf 'compare the prompt sources\n' > "$path"
[ -d project ] && [ -d bin ]"#;
            // A command holds its terminal once attached, so each run gets its own.
            let edit = || {
                let mut command = editor_command(&fixture, body);
                command
                    .args(["--provider", provider, "--cwd", "project"])
                    .args(trace)
                    .env("DUE_TEST_MODE", "success_stderr");
                command
            };
            let output = run_with_terminal(&mut edit());
            result(&output, 0, "succeeded");
            if trace.is_empty() {
                assert_eq!(output.stderr, expected_stderr);
            }
            assert_eq!(fixture.capture("stdin"), prompt.as_bytes());
            assert_eq!(stable_argv(fixture.argv()), argv);
            assert_cleaned_up(&fixture);

            fs::remove_file(fixture.root.path().join("capture/argv")).unwrap();
            let output = run_with_terminal(edit().arg("--dry-run"));
            let plan = result(&output, 0, "planned");
            let planned = serde_json::from_value(plan["invocation"]["args"].clone()).unwrap();
            assert_eq!(stable_argv(planned), argv);
            assert_eq!(plan["invocation"]["stdin_bytes"], prompt.len());
            assert!(!fixture.was_spawned());
            assert_cleaned_up(&fixture);
        }
    }
}

fn json_lines(output: &Output) -> Vec<Value> {
    std::str::from_utf8(&output.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

#[test]
fn editor_trace_stderr_stays_json_on_success_and_failure() {
    for (mode, exit, status) in [("success", 0, "succeeded"), ("nonzero", 1, "failed")] {
        let fixture = Fixture::new("claude");
        let output = run_with_terminal(
            editor_command(
                &fixture,
                r#"printf 'task' > "$path"; printf 'editor message\n' >&2"#,
            )
            .args(["--provider", "claude", "--trace=json"])
            .env("DUE_TEST_MODE", mode),
        );
        result(&output, exit, status);
        let lines = json_lines(&output);
        assert!(lines.iter().any(|line| line["event"] == "run_finished"));
        let saved = lines.iter().find(|line| line["event"] == "prompt_saved");
        if exit == 0 {
            assert!(saved.is_none());
            assert_cleaned_up(&fixture);
        } else {
            let saved = saved.unwrap();
            let path = edited_path(&fixture);
            assert_eq!(saved["path"], path.to_str().unwrap());
            assert_eq!(fs::read(path).unwrap(), b"task");
        }
    }
}

#[test]
fn editor_trace_intake_error_is_json_without_a_terminal() {
    let fixture = Fixture::new("claude");
    let mut command = editor_command(&fixture, "exit 92");
    command.args(["--provider", "claude", "--trace=json"]);
    new_session(&mut command, None);
    let output = run(&mut command);
    result(&output, 2, "failed");
    let lines = json_lines(&output);
    assert!(lines.iter().any(|line| {
        line["event"] == "editor_run_error"
            && line["message"]
                .as_str()
                .unwrap()
                .contains("needs a terminal")
    }));
    assert_editor_not_started(&fixture);
}

#[test]
fn editor_time_is_excluded_from_execution_and_trace() {
    let fixture = Fixture::new("claude");
    let start = Instant::now();
    // The editor outlasts the timeout, and the timeout leaves a loaded
    // machine room to run the provider.
    let output = run_with_terminal(
        editor_command(&fixture, r#"/bin/sleep 6; printf 'task' > "$path""#).args([
            "--provider",
            "claude",
            "--trace=json",
            "--timeout",
            "5s",
        ]),
    );
    let elapsed = start.elapsed().as_millis() as u64;
    let value = result(&output, 0, "succeeded");
    let lines = json_lines(&output);
    let finished = lines
        .iter()
        .find(|line| line["event"] == "run_finished")
        .unwrap();
    assert!(elapsed >= 6000);
    assert!(value["duration_ms"].as_u64().unwrap() < 5000);
    assert!(finished["elapsed_ms"].as_u64().unwrap() < 5000);
    assert_cleaned_up(&fixture);
}

fn wait_for_capture(fixture: &Fixture, child: &mut Child, name: &str) {
    let path = fixture.root.path().join("capture").join(name);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!("Due exited before {name} ({status}): {stderr}");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timed out waiting for {name}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn send_signal(pid: u32, signal: libc::c_int) {
    // SAFETY: pid belongs to a child started by this test.
    assert_eq!(
        unsafe { libc::kill(pid as libc::pid_t, signal) },
        0,
        "{}",
        io::Error::last_os_error()
    );
}

#[test]
fn editor_terminal_ctrl_c_reaches_the_editor_and_due_uses_its_exit_status() {
    let fixture = Fixture::new("claude");
    let mut command = editor_command(
        &fixture,
        r#"printf 'unfinished edit' > "$path"
trap ': > "$DUE_TEST_DIR/editor-interrupted"; exit 7' INT
: > "$DUE_TEST_DIR/editor-ready"
IFS= read -r input"#,
    );
    command.args(["--provider", "claude"]).env(
        "EDITOR",
        format!(
            "exec {}",
            quoted(&fixture.root.path().join("bin/fixture-editor"))
        ),
    );
    let mut terminal = attach_terminal(&mut command);
    let mut child = command.spawn().unwrap();
    let capture = fixture.root.path().join("capture");
    wait_for_capture(&fixture, &mut child, "editor-ready");
    terminal.write_all(b"\x03").unwrap();
    let (output, transcript) = finish_with_terminal(child, terminal);
    result(&output, 2, "failed");
    assert!(capture.join("editor-interrupted").exists(), "{transcript}");
    assert!(!fixture.was_spawned());
    assert_cleaned_up(&fixture);
}

#[test]
fn editor_ignores_signals_sent_to_due_until_the_editor_exits() {
    let fixture = Fixture::new("claude");
    let mut command = editor_command(
        &fixture,
        r#": > "$DUE_TEST_DIR/editor-ready"
IFS= read -r input
printf '%s' "$input" > "$path""#,
    );
    command.args(["--provider", "claude"]);
    let mut terminal = attach_terminal(&mut command);
    let mut child = command.spawn().unwrap();
    wait_for_capture(&fixture, &mut child, "editor-ready");
    send_signal(child.id(), libc::SIGINT);
    send_signal(child.id(), libc::SIGQUIT);
    thread::sleep(Duration::from_millis(100));
    assert!(child.try_wait().unwrap().is_none());
    assert!(!fixture.was_spawned());
    terminal.write_all(b"finished edit\n").unwrap();
    let (output, _) = finish_with_terminal(child, terminal);
    result(&output, 0, "succeeded");
    assert_eq!(fixture.capture("stdin"), b"finished edit");
    assert_cleaned_up(&fixture);
}

fn terminal_flags(file: &File) -> libc::tcflag_t {
    let mut settings = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: tcgetattr initializes settings on success.
    unsafe {
        assert_eq!(libc::tcgetattr(file.as_raw_fd(), settings.as_mut_ptr()), 0);
        settings.assume_init().c_lflag
    }
}

#[test]
fn terminating_due_stops_the_editor_and_keeps_its_directory() {
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        let fixture = Fixture::new("claude");
        let mut command = editor_command(
            &fixture,
            r#"trap ': > "$DUE_TEST_DIR/editor-terminated"; exit 0' TERM
printf 'still editing' > "$path"
printf 'recovery' > "${path%/*}/recovery"
: > "$DUE_TEST_DIR/editor-ready"
IFS= read -r input"#,
        );
        command.args(["--provider", "claude"]);
        let terminal = attach_terminal(&mut command);
        let mut child = command.spawn().unwrap();
        wait_for_capture(&fixture, &mut child, "editor-ready");
        send_signal(child.id(), signal);
        let (output, _) = finish_with_terminal(child, terminal);
        result(&output, 130, "cancelled");
        assert!(!fixture.was_spawned());
        assert!(
            fixture
                .root
                .path()
                .join("capture/editor-terminated")
                .exists()
        );
        let path = assert_saved(&fixture, &output);
        assert_eq!(fs::read(&path).unwrap(), b"still editing");
        assert_eq!(
            fs::read(path.with_file_name("recovery")).unwrap(),
            b"recovery"
        );
    }
}

#[test]
fn editor_kills_a_term_ignoring_editor_after_grace_and_restores_terminal() {
    let fixture = Fixture::new("claude");
    let mut command = editor_command(
        &fixture,
        r#"trap '' TERM
/bin/stty -echo -icanon
printf 'unfinished' > "$path"
printf '%s' "$$" > "$DUE_TEST_DIR/editor-pid"
: > "$DUE_TEST_DIR/editor-ready"
IFS= read -r input"#,
    );
    command.args(["--provider", "claude"]).env(
        "EDITOR",
        format!(
            "exec {}",
            quoted(&fixture.root.path().join("bin/fixture-editor"))
        ),
    );
    let terminal = attach_terminal(&mut command);
    let monitor = terminal.try_clone().unwrap();
    let initial_flags = terminal_flags(&monitor);
    let mut child = command.spawn().unwrap();
    wait_for_capture(&fixture, &mut child, "editor-ready");
    assert_ne!(terminal_flags(&monitor), initial_flags);
    let pid: libc::pid_t = String::from_utf8(fixture.capture("editor-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let start = Instant::now();
    send_signal(child.id(), libc::SIGTERM);
    let (output, _) = finish_with_terminal(child, terminal);
    result(&output, 130, "cancelled");
    assert!(start.elapsed() >= Duration::from_secs(2));
    assert_eq!(terminal_flags(&monitor), initial_flags);
    // SAFETY: the editor pid was recorded by the test fixture.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    assert!(!fixture.was_spawned());
    assert_eq!(
        fs::read(assert_saved(&fixture, &output)).unwrap(),
        b"unfinished"
    );
}

#[test]
fn editor_saves_the_file_when_the_provider_times_out_or_is_interrupted() {
    for timed_out in [true, false] {
        let fixture = Fixture::new("claude");
        let mut command = editor_command(&fixture, r#"printf 'task' > "$path""#);
        command
            .args(["--provider", "claude"])
            .env("DUE_TEST_MODE", "interruptible");
        if timed_out {
            command.args(["--timeout", "1s"]);
        }
        let terminal = attach_terminal(&mut command);
        let mut child = command.spawn().unwrap();
        wait_for_capture(&fixture, &mut child, "pids");
        if !timed_out {
            send_signal(child.id(), libc::SIGINT);
        }
        let (output, _) = finish_with_terminal(child, terminal);
        let value = if timed_out {
            result(&output, 124, "timed_out")
        } else {
            result(&output, 130, "cancelled")
        };
        assert_eq!(
            value["error"]["kind"],
            if timed_out { "timeout" } else { "cancelled" }
        );
        assert_eq!(fs::read(assert_saved(&fixture, &output)).unwrap(), b"task");
    }
}
