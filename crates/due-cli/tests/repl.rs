#![cfg(all(unix, feature = "mcp-stdio"))]

use std::{
    env,
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::Mutex,
};

// A concurrent fork must not inherit a writable handle to a copied executable.
static COPY_OR_SPAWN: Mutex<()> = Mutex::new(());

struct FakeRepl {
    _temp: tempfile::TempDir,
    cwd: PathBuf,
    due: PathBuf,
    log: PathBuf,
    pid: PathBuf,
}

impl FakeRepl {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().canonicalize().unwrap();
        Self {
            _temp: temp,
            log: cwd.join("args"),
            pid: cwd.join("pid"),
            cwd,
            due: Path::new(env!("CARGO_BIN_EXE_due")).canonicalize().unwrap(),
        }
    }

    fn install(&self, name: &str, status: i32) -> PathBuf {
        let path = self.cwd.join(name);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"$DUE_REPL_TEST_PID\"\nfor arg do\n    printf '%s\\000' \"$arg\"\ndone > \"$DUE_REPL_TEST_ARGS\"\nexit {status}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.due);
        command
            .arg("repl")
            .current_dir(&self.cwd)
            .env_remove("DUE_MCP_REPL")
            .env("PATH", "")
            .env("DUE_REPL_TEST_ARGS", &self.log)
            .env("DUE_REPL_TEST_PID", &self.pid);
        command
    }

    fn assert_args(&self, extra: &[&str], server: &[&OsStr]) {
        let mut expected: Vec<_> = extra.iter().map(OsStr::new).collect();
        expected.extend([OsStr::new("--"), self.due.as_os_str(), OsStr::new("mcp")]);
        expected.extend_from_slice(server);
        let logged = fs::read(&self.log).unwrap();
        assert_eq!(logged_args(&logged), expected);
    }
}

fn spawn(command: &mut Command) -> Child {
    let _guard = COPY_OR_SPAWN.lock().unwrap();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn capture(command: &mut Command) -> Output {
    spawn(command).wait_with_output().unwrap()
}

fn logged_args(bytes: &[u8]) -> Vec<&OsStr> {
    bytes
        .strip_suffix(&[0])
        .unwrap()
        .split(|byte| *byte == 0)
        .map(OsStr::from_bytes)
        .collect()
}

fn assert_status(output: &Output, expected: i32) {
    assert_eq!(output.status.code(), Some(expected), "{output:?}");
}

fn assert_usage(output: &Output, argument: &str, reason: &str) {
    assert_status(output, 2);
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    assert!(stderr.contains(argument), "{stderr}");
    assert!(stderr.contains(reason), "{stderr}");
}

fn assert_missing(output: &Output, requested: &str) {
    assert_status(output, 127);
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    for text in [
        requested,
        "separate program",
        "cargo install mcp-repl",
        "README",
    ] {
        assert!(stderr.contains(text), "{stderr}");
    }
}

#[test]
fn launches_same_due_with_no_server_options_by_default() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    let child = spawn(fake.command().env("PATH", &fake.cwd));
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    assert_status(&output, 0);
    fake.assert_args(&[], &[]);
    let repl_pid: u32 = fs::read_to_string(&fake.pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(repl_pid, pid);
}

#[test]
fn empty_path_entries_search_the_launch_directory() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    let empty = Path::new("");
    let missing = fake.cwd.join("missing");
    for entries in [
        vec![empty],
        vec![empty, empty],
        vec![empty, &missing],
        vec![&missing, empty],
    ] {
        let path = env::join_paths(entries).unwrap();
        let mut command = fake.command();
        command.env("PATH", &path);
        assert_status(&capture(&mut command), 0);
        fake.assert_args(&[], &[]);
        fs::remove_file(&fake.log).unwrap();
        let dry_run = capture(command.arg("--dry-run"));
        assert_status(&dry_run, 0);
        assert!(
            !fake.log.exists(),
            "dry run with PATH={path:?} launched mcp-repl"
        );
    }
}

#[test]
fn forwards_relative_server_options_as_absolute_paths() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    let output = capture(
        fake.command()
            .args([
                "--mcp-repl",
                "mcp-repl",
                "--cwd",
                "work tree",
                "--profiles",
                "workers.json",
            ])
            .args(["-e", "session_list n=3"]),
    );
    assert_status(&output, 0);
    fake.assert_args(
        &["-e", "session_list n=3"],
        &[
            OsStr::new("--cwd"),
            fake.cwd.join("work tree").as_os_str(),
            OsStr::new("--profiles"),
            fake.cwd.join("workers.json").as_os_str(),
        ],
    );
}

#[test]
fn forwards_hyphen_arguments_in_order() {
    let fake = FakeRepl::new();
    let binary = fake.install("mcp-repl", 0);
    let mut command = fake.command();
    command
        .env("DUE_MCP_REPL", binary)
        .args(["--json", "-e", "tools"]);
    assert_status(&capture(&mut command), 0);
    fake.assert_args(&["--json", "-e", "tools"], &[]);

    command.args(["--color=never", "--exec", "plugin", "-e", ""]);
    assert_status(&capture(&mut command), 0);
    fake.assert_args(
        &[
            "--json",
            "-e",
            "tools",
            "--color=never",
            "--exec",
            "plugin",
            "-e",
            "",
        ],
        &[],
    );
}

#[test]
fn rejects_launcher_options_after_forwarded_arguments() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    for args in [
        &["--dry-run"][..],
        &["--dry-run=true"],
        &["--cwd", "x"],
        &["--cwd=x"],
        &["--profiles", "x"],
        &["--profiles=x"],
        &["--mcp-repl", "x"],
        &["--mcp-repl=x"],
    ] {
        let output = capture(fake.command().args(["-e", "tools"]).args(args));
        assert_usage(
            &output,
            args[0],
            "launcher options must come before the arguments forwarded to mcp-repl",
        );
    }
    assert!(!fake.log.exists());
}

#[test]
fn forwards_option_like_values_unchanged() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    for args in [
        &["-e", "--dry-run"][..],
        &["--exec", "--profiles=x"],
        &["--exec=--dry-run"],
    ] {
        let output = capture(fake.command().args(args));
        assert_status(&output, 0);
        fake.assert_args(args, &[]);
    }
}

#[test]
fn rejects_forwarded_server_and_standalone_modes() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    for dry_run in [false, true] {
        let command = || {
            let mut command = fake.command();
            if dry_run {
                command.arg("--dry-run");
            }
            command
        };
        for (option, reason) in [
            ("--demo", "selects the Due MCP server"),
            ("--http", "selects the Due MCP server"),
            ("--server", "selects the Due MCP server"),
            ("--config", "uses the default mcp-repl configuration"),
            ("--scan", "runs without the Due MCP server"),
            ("--list-servers", "runs without the Due MCP server"),
            ("--login", "runs without the Due MCP server"),
            ("--logout", "runs without the Due MCP server"),
            ("--completions", "runs without the Due MCP server"),
            ("--man", "runs without the Due MCP server"),
            ("--help", "runs without the Due MCP server"),
            ("--version", "runs without the Due MCP server"),
        ] {
            let attached = format!("{option}=value");
            for args in [vec![option, "value"], vec![&attached]] {
                // The initial --json makes help and version flags part of the
                // forwarded tail instead of flags for Due itself.
                let output = capture(command().arg("--json").args(&args));
                assert_usage(&output, args[0], reason);
            }
        }
        for flag in ["-h", "-V", "-hV"] {
            let output = capture(command().args(["--json", flag]));
            assert_usage(&output, flag, "runs without the Due MCP server");
        }
        let output = capture(command().args(["-e", "tools", "--", "--json"]));
        assert_usage(&output, "\"--\"", "supplies the server separator");
        let output = capture(command().args(["plugin", "status"]));
        assert_usage(&output, "plugin", "plugin subcommand");
        let output = capture(command().args(["--json", "plugin", "status"]));
        assert_usage(&output, "plugin", "plugin subcommand");
        for args in [
            vec!["other-server"],
            vec!["-e", "tools", "other-server"],
            vec!["-"],
        ] {
            let output = capture(command().args(&args));
            assert_usage(
                &output,
                args[args.len() - 1],
                "positional argument would replace the Due MCP server",
            );
        }
    }
    assert!(!fake.log.exists());
}

#[test]
fn executable_precedence_and_child_status() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 12);
    let from_env = fake.install("env-repl", 23);
    let from_flag = fake.install("flag-repl", 34);
    let mut command = fake.command();
    command.env("PATH", &fake.cwd);
    assert_status(&capture(&mut command), 12);

    command.env("DUE_MCP_REPL", "");
    assert_status(&capture(&mut command), 12);

    command.env("DUE_MCP_REPL", from_env);
    assert_status(&capture(&mut command), 23);

    command.arg("--mcp-repl").arg(from_flag);
    assert_status(&capture(&mut command), 34);
}

#[test]
fn missing_repl_reports_installation_for_launch_and_dry_run() {
    let fake = FakeRepl::new();
    let mut command = fake.command();
    assert_missing(&capture(&mut command), "mcp-repl on PATH");
    command.arg("--dry-run");
    assert_missing(&capture(&mut command), "mcp-repl on PATH");
}

#[test]
fn non_executable_override_fails_without_falling_back() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    let non_executable = fake.install("non-executable-repl", 0);
    fs::set_permissions(&non_executable, fs::Permissions::from_mode(0o644)).unwrap();

    let mut command = fake.command();
    command
        .env("PATH", &fake.cwd)
        .env("DUE_MCP_REPL", non_executable);
    assert_missing(&capture(&mut command), "non-executable-repl");
    command.arg("--dry-run");
    assert_missing(&capture(&mut command), "non-executable-repl");
    assert!(!fake.log.exists());
}

#[test]
fn missing_interpreter_is_a_launch_error_with_status_127() {
    let fake = FakeRepl::new();
    let binary = fake.install("mcp-repl", 0);
    fs::write(
        &binary,
        format!("#!{}\n", fake.cwd.join("missing").display()),
    )
    .unwrap();
    assert_missing(
        &capture(fake.command().arg("--mcp-repl").arg(&binary)),
        "cannot launch",
    );
    let dry_run = capture(
        fake.command()
            .arg("--mcp-repl")
            .arg(binary)
            .arg("--dry-run"),
    );
    assert_status(&dry_run, 0);
    assert!(!fake.log.exists());
}

#[test]
fn rejects_non_utf8_server_options_before_launch() {
    let fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    let non_utf8 = OsStr::from_bytes(b"raw-\xff");
    for option in ["--cwd", "--profiles"] {
        for dry_run in [false, true] {
            let mut command = fake.command();
            command.arg(option).arg(non_utf8);
            if dry_run {
                command.arg("--dry-run");
            }
            assert_usage(&capture(&mut command), option, "must be valid UTF-8");
        }
    }

    assert!(!fake.log.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn rejects_non_utf8_executable_path_before_launch() {
    let mut fake = FakeRepl::new();
    fake.install("mcp-repl", 0);
    let copied = fake.cwd.join(OsStr::from_bytes(b"raw-\xff"));
    let copied_result = {
        let _guard = COPY_OR_SPAWN.lock().unwrap();
        fs::copy(&fake.due, &copied)
    };
    copied_result.unwrap();
    fake.due = copied;
    let mut command = fake.command();
    assert_usage(
        &capture(&mut command),
        "Due executable path",
        "must be valid UTF-8",
    );
    assert_usage(
        &capture(command.arg("--dry-run")),
        "Due executable path",
        "must be valid UTF-8",
    );
    assert!(!fake.log.exists());
}

#[test]
fn dry_run_prints_posix_quoted_arguments_without_launching() {
    let fake = FakeRepl::new();
    let binary = fake.install("fake repl's binary", 42);
    let special = "space ' $ ` \" \\\nsecond line";
    let output = capture(fake.command().arg("--mcp-repl").arg(&binary).args([
        "--cwd",
        "work tree",
        "--dry-run",
        "-e",
        special,
    ]));
    assert_status(&output, 0);
    assert!(output.stderr.is_empty(), "{output:?}");
    let plan = std::str::from_utf8(&output.stdout).unwrap();

    let parsed = capture(Command::new("/bin/sh").env_clear().args([
        "-c",
        "eval \"set -- $1\"; printf '%s\\000' \"$@\"",
        "sh",
        plan,
    ]));
    assert_status(&parsed, 0);
    assert_eq!(
        logged_args(&parsed.stdout),
        [
            binary.as_os_str(),
            OsStr::new("-e"),
            OsStr::new(special),
            OsStr::new("--"),
            fake.due.as_os_str(),
            OsStr::new("mcp"),
            OsStr::new("--cwd"),
            fake.cwd.join("work tree").as_os_str(),
        ]
    );
    assert!(!fake.log.exists());
}
