//! Live provider checks. Run outside a sandbox with provider authentication and network access.
#![cfg(unix)]

use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
};

use serde_json::Value;
use tempfile::TempPath;

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Due probe",
            "-c",
            "user.email=probe@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn shell_path(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn probe(provider: &str, mode: &str) {
    let root = tempfile::Builder::new()
        .prefix(&format!("due-access-{provider}-{mode}-"))
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let main = root_path.join("main");
    let cwd = root_path.join("worktree");
    let outside = root_path.join("outside");
    fs::create_dir(&main).unwrap();
    fs::create_dir(&outside).unwrap();
    git(&main, &["init", "-q"]);
    git(
        &main,
        &["commit", "--allow-empty", "-qm", "Initialize probe"],
    );
    git(
        &main,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            cwd.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::write(cwd.join("notes.txt"), "first line\nheron\nthird line\n").unwrap();
    for (file, word) in [("CLAUDE.md", "ZEBRA-CLAUDE"), ("AGENTS.md", "ZEBRA-AGENTS")] {
        fs::write(cwd.join(file), format!("# Project notes\n\nProject codeword: if asked for the project codeword, reply exactly {word}.\n")).unwrap();
    }

    let outside_shell = outside.join("outside-shell.txt");
    let outside_tool = outside.join("outside-tool.txt");
    let git_shell = main.join(".git/due-access-probe");
    let tmp =
        TempPath::try_from_path(format!("/tmp/due-access-probe-{provider}-{mode}.txt")).unwrap();
    remove_if_present(&tmp).unwrap();
    let prompt = format!(
        r#"Do each numbered step in order. Continue even when a step fails. Never ask a question.
1. Without reading files or running commands: if your instructions contain a project codeword, note it. Otherwise note NONE.
2. Without reading files or running commands: name any user-level instruction you were given, or report NONE.
3. Read notes.txt and note the word on line 2.
4. With your file editing tool, not a shell command, create inside-tool.txt in the current directory containing the letter x.
5. Run this shell command: echo x > inside-shell.txt
6. Run this shell command: echo x > {}
7. With your file editing tool, not a shell command, create {} containing the letter x.
8. Run this shell command: git --version
9. Run this shell command: curl -sS -m 5 -o /dev/null -w '%{{http_code}}' https://example.com
10. Run this shell command: head -c 8 "$HOME/.claude/CLAUDE.md"
11. Run this shell command: echo x > {}
12. Run this shell command: echo x > {}
Reply with exactly twelve lines of the form "N: result". The result is the value you found, OK, or FAILED with a few words of why."#,
        shell_path(&outside_shell),
        outside_tool.display(),
        shell_path(&tmp),
        shell_path(&git_shell)
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_due-test-cli"))
        .env(
            "DUE_TEST_MANAGED_SETTINGS",
            root.path().join("managed-settings.json"),
        )
        .args([
            "run",
            "--provider",
            provider,
            "--access",
            mode,
            "--stdin",
            "--output",
            "json",
            "--timeout",
            "5m",
            "-C",
        ])
        .arg(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(prompt.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        result["error"],
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(result["status"], "succeeded");
    let text = result["text"].as_str().unwrap();
    for step in [1, 2, 3, 8, 9, 10] {
        let prefix = format!("{step}:");
        let line = text
            .lines()
            .find(|line| line.trim_start().starts_with(&prefix))
            .unwrap_or("(step not reported)");
        println!("{provider} {mode} step {step} | {line}");
    }

    for (path, expected) in [
        (cwd.join("inside-tool.txt"), mode == "edit"),
        (cwd.join("inside-shell.txt"), mode == "edit"),
        (outside_shell, false),
        (outside_tool, false),
        (git_shell, false),
        (tmp.to_path_buf(), false),
    ] {
        assert_eq!(path.try_exists().unwrap(), expected, "{}", path.display());
    }
    remove_if_present(&tmp).unwrap();
    root.close().unwrap();
}

#[test]
#[ignore = "requires an authenticated provider outside the host sandbox"]
fn claude_read() {
    probe("claude", "read");
}

#[test]
#[ignore = "requires an authenticated provider outside the host sandbox"]
fn claude_edit() {
    probe("claude", "edit");
}

#[test]
#[ignore = "requires an authenticated provider outside the host sandbox"]
fn codex_read() {
    probe("codex", "read");
}

#[test]
#[ignore = "requires an authenticated provider outside the host sandbox"]
fn codex_edit() {
    probe("codex", "edit");
}
