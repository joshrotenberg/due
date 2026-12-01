use std::{fs, io};

use super::*;

const ID: &str = "abcdef";
const CODEX_ID: &str = "01a22497-bb5c-75e3-848e-ac796bcf919b";
const NOW: SystemTime = SystemTime::UNIX_EPOCH;

struct Fixture {
    _home: tempfile::TempDir,
    roots: Roots,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::new(
            &home.path().join("claude"),
            &home.path().join("codex"),
            &home.path().join("pilot"),
        );
        Self { _home: home, roots }
    }

    fn session(&self, id: &str, open: bool) {
        let project = self.roots.claude_projects.join("project");
        fs::create_dir_all(&project).unwrap();
        let prompt = concat!(
            r#"{"type":"user","message":{"role":"user","content":"Review the code."}}"#,
            "\n"
        );
        let path = project.join(format!("{id}.jsonl"));
        fs::write(&path, if open { prompt } else { "" }).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(NOW)
            .unwrap();
    }

    fn codex_lock(&self) {
        fs::create_dir_all(&self.roots.codex_archived).unwrap();
        fs::write(
            self.roots
                .codex_archived
                .join(format!("rollout-2026-11-28T15-57-33-{CODEX_ID}.jsonl")),
            "",
        )
        .unwrap();
        fs::create_dir_all(&self.roots.codex_locks).unwrap();
        fs::write(self.roots.codex_locks.join(format!("{CODEX_ID}.lock")), "").unwrap();
    }

    fn claude_record(&self, entrypoint: &str, status: &str) {
        fs::create_dir_all(&self.roots.claude_records).unwrap();
        let record = serde_json::json!({
            "sessionId": ID,
            "pid": 42,
            "procStart": "Sat Nov 28 15:57:33 2026",
            "entrypoint": entrypoint,
            "status": status
        });
        fs::write(
            self.roots.claude_records.join("42.json"),
            record.to_string(),
        )
        .unwrap();
    }

    fn pilot(&self) {
        let directory = self.roots.pilot_state.join("project");
        fs::create_dir_all(&directory).unwrap();
        for (name, value) in [("provider", "claude"), ("session-id", ID), ("pane", "%1")] {
            fs::write(directory.join(name), value).unwrap();
        }
    }

    fn check(&self, id: &str, host: &dyn Host) -> ResumeCheckResult {
        check_session(Provider::Claude, id, &self.roots, host, NOW).unwrap()
    }
}

#[derive(Default)]
struct FakeHost {
    clients: &'static str,
    dead: &'static str,
    screen: &'static str,
    failed_probe: Option<&'static str>,
    pid_reply: Option<bool>,
    unheld_codex_lock: bool,
}

impl Host for FakeHost {
    fn run(&self, program: &str, args: &[&str], _: bool) -> (bool, String) {
        let output = match (program, args) {
            ("ps", ["-o", "lstart=", "-p", "42"]) if self.pid_reply.is_some() => {
                return (false, String::new());
            }
            ("ps", ["-o", "lstart=", "-p", "42"]) => "Sat Nov 28 15:57:33 2026",
            ("ps", ["-o", "command=", "-p", "99"]) => "codex",
            ("lsof", ["-F", "pn", "--", _]) if self.unheld_codex_lock => {
                return (false, String::new());
            }
            ("lsof", ["-F", "pn", "--", path]) => return (true, format!("p99\nn{path}\n")),
            ("tmux", ["-L", "pilot-project", "has-session", ..]) => "",
            ("tmux", ["-L", "pilot-project", "display-message", ..]) => self.dead,
            ("tmux", ["-L", "pilot-project", "list-clients", ..]) => self.clients,
            ("tmux", ["-L", "pilot-project", "capture-pane", ..]) => self.screen,
            _ => panic!("unexpected probe {program} {args:?}"),
        };
        (true, output.into())
    }

    fn try_run(&self, program: &str, args: &[&str], utc: bool) -> io::Result<(bool, String)> {
        if self.failed_probe == Some(program) {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "probe denied",
            ))
        } else {
            Ok(self.run(program, args, utc))
        }
    }

    fn pid_exists(&self, pid: u32) -> io::Result<bool> {
        assert_eq!(pid, 42);
        Ok(self.pid_reply.expect("expected no PID probe"))
    }
}

fn refused(reason: &'static str, state: &'static str, holder: Option<&str>) -> ResumeCheckResult {
    ResumeCheckResult::Refused {
        reason,
        state,
        holder: holder.map(str::to_owned),
    }
}

#[test]
fn no_holder_accepts_headless_resume() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    assert_eq!(
        fixture.check(ID, &FakeHost::default()),
        ResumeCheckResult::Clear
    );
}

#[test]
fn recent_open_turn_refuses_without_a_known_holder() {
    let fixture = Fixture::new();
    fixture.session(ID, true);
    assert_eq!(
        fixture.check(ID, &FakeHost::default()),
        refused("turn-open", "working", None)
    );
}

#[test]
fn claude_record_reports_the_holder_kind() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.claude_record("cli", "idle");
    assert_eq!(
        fixture.check(ID, &FakeHost::default()),
        refused("open-elsewhere", "idle", Some("tui"))
    );
}

#[test]
fn a_headless_holder_refuses_for_an_open_turn_only_when_the_turn_is_open_and_working() {
    let fixture = Fixture::new();
    for (open, state, reason) in [
        (false, "idle", "open-elsewhere"),
        (false, "busy", "open-elsewhere"),
        (true, "busy", "turn-open"),
    ] {
        fixture.session(ID, open);
        fixture.claude_record("sdk-cli", state);
        let expected_state = if state == "busy" { "working" } else { state };
        assert_eq!(
            fixture.check(ID, &FakeHost::default()),
            refused(reason, expected_state, Some("headless"))
        );
    }
}

#[test]
fn codex_lock_reports_the_holder_kind() {
    let fixture = Fixture::new();
    fixture.codex_lock();
    let result = check_session(
        Provider::Codex,
        CODEX_ID,
        &fixture.roots,
        &FakeHost::default(),
        NOW,
    )
    .unwrap();
    assert_eq!(result, refused("open-elsewhere", "idle", Some("tui")));
}

#[test]
fn a_reverted_codex_thread_is_checked_by_its_thread_id() {
    let fixture = Fixture::new();
    let day = fixture.roots.codex_sessions.join("2026/11/28");
    fs::create_dir_all(&day).unwrap();
    let reverted = format!(
        "rollout-2026-11-28T16-00-00-{CODEX_ID}_019fab57-0000-7000-8000-000000000001.jsonl"
    );
    fs::write(day.join(&reverted), "").unwrap();
    // Without a lock file the thread is found and clear.
    let host = FakeHost::default();
    assert_eq!(
        check_session(Provider::Codex, CODEX_ID, &fixture.roots, &host, NOW).unwrap(),
        ResumeCheckResult::Clear
    );
    // The writer lock is named by the thread ID, not the rollout file.
    fixture.codex_lock();
    assert_eq!(
        check_session(Provider::Codex, CODEX_ID, &fixture.roots, &host, NOW).unwrap(),
        refused("open-elsewhere", "idle", Some("tui"))
    );
    let files: Vec<_> = due_session::all(&fixture.roots)
        .into_iter()
        .filter(|file| file.id == CODEX_ID)
        .collect();
    assert_eq!(files.len(), 2);
    let chosen = exact_session(files, CODEX_ID).unwrap();
    assert!(chosen.path.ends_with(&reverted));
}

#[test]
fn unheld_codex_lock_is_clear() {
    let fixture = Fixture::new();
    fixture.codex_lock();
    let host = FakeHost {
        unheld_codex_lock: true,
        ..FakeHost::default()
    };
    let result = check_session(Provider::Codex, CODEX_ID, &fixture.roots, &host, NOW).unwrap();
    assert_eq!(result, ResumeCheckResult::Clear);
}

#[test]
fn a_gone_claude_pid_leaves_a_stale_record() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.claude_record("cli", "idle");
    let host = FakeHost {
        pid_reply: Some(false),
        ..FakeHost::default()
    };
    assert_eq!(fixture.check(ID, &host), ResumeCheckResult::Clear);
}

#[test]
fn a_hidden_claude_pid_leaves_ownership_unavailable() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.claude_record("cli", "idle");
    let host = FakeHost {
        pid_reply: Some(true),
        ..FakeHost::default()
    };
    assert_eq!(
        fixture.check(ID, &host),
        ResumeCheckResult::Unavailable {
            detail: format!(
                "ps could not see the process (PID 42) named by the Claude session record for {ID}"
            )
        }
    );
}

#[test]
fn pilot_at_its_prompt_still_refuses_headless_resume() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.pilot();
    let host = FakeHost {
        screen: "❯ ",
        ..FakeHost::default()
    };
    assert_eq!(
        fixture.check(ID, &host),
        refused("open-elsewhere", "idle", Some("pilot"))
    );
}

#[test]
fn pilot_refusals_keep_their_reasons() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.pilot();
    let cases = [
        (
            FakeHost {
                clients: "0\n",
                ..FakeHost::default()
            },
            "taken",
            "taken",
        ),
        (FakeHost::default(), "not-at-prompt", "waiting"),
        (
            FakeHost {
                dead: "1",
                ..FakeHost::default()
            },
            "exited",
            "exited",
        ),
    ];
    for (host, reason, state) in cases {
        assert_eq!(
            fixture.check(ID, &host),
            refused(reason, state, Some("pilot"))
        );
    }
}

#[test]
fn another_provider_is_invalid_input_even_if_a_probe_would_fail() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.claude_record("cli", "idle");
    let error = check_session(
        Provider::Codex,
        ID,
        &fixture.roots,
        &FakeHost {
            failed_probe: Some("ps"),
            ..FakeHost::default()
        },
        NOW,
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    assert!(
        error.message.contains("belongs to claude"),
        "{}",
        error.message
    );
}

#[test]
fn missing_session_defers_to_the_provider() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    assert_eq!(
        fixture.check("unknown", &FakeHost::default()),
        ResumeCheckResult::NotFound
    );
}

#[test]
fn ambiguous_prefix_defers_to_the_provider() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.session("abcd00", true);
    assert_eq!(
        fixture.check("abcd", &FakeHost::default()),
        ResumeCheckResult::NotFound
    );
}

#[test]
fn a_unique_prefix_cannot_match_a_busy_session() {
    let fixture = Fixture::new();
    fixture.session(ID, true);
    assert_eq!(
        fixture.check("abcd", &FakeHost::default()),
        ResumeCheckResult::NotFound
    );
}

#[test]
fn a_unique_prefix_cannot_match_a_session_from_another_provider() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    let result = check_session(
        Provider::Codex,
        "abcd",
        &fixture.roots,
        &FakeHost::default(),
        NOW,
    )
    .unwrap();
    assert_eq!(result, ResumeCheckResult::NotFound);
}

#[test]
fn uuid_case_is_ignored_for_full_ids() {
    let fixture = Fixture::new();
    fixture.session(CODEX_ID, true);
    assert_eq!(
        fixture.check(&CODEX_ID.to_ascii_uppercase(), &FakeHost::default()),
        refused("turn-open", "working", None)
    );
    fixture.session(ID, true);
    assert_eq!(
        fixture.check("ABCDEF", &FakeHost::default()),
        ResumeCheckResult::NotFound
    );
}

#[test]
fn failed_holder_probe_preserves_the_error() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.claude_record("cli", "idle");
    fixture.codex_lock();
    for (provider, id, program) in [
        (Provider::Claude, ID, "ps"),
        (Provider::Codex, CODEX_ID, "lsof"),
    ] {
        let host = FakeHost {
            failed_probe: Some(program),
            ..FakeHost::default()
        };
        assert_eq!(
            check_session(provider, id, &fixture.roots, &host, NOW).unwrap(),
            ResumeCheckResult::Unavailable {
                detail: format!("run {program}: probe denied")
            }
        );
    }
}

#[test]
fn a_claude_check_does_not_probe_codex_locks() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.codex_lock();
    let host = FakeHost {
        failed_probe: Some("lsof"),
        ..FakeHost::default()
    };
    assert_eq!(fixture.check(ID, &host), ResumeCheckResult::Clear);
}

#[test]
fn session_read_failure_is_unavailable() {
    let fixture = Fixture::new();
    fs::create_dir_all(&fixture.roots.codex_archived).unwrap();
    fs::write(
        fixture
            .roots
            .codex_archived
            .join(format!("rollout-2026-11-28T15-57-33-{ID}.jsonl.zst")),
        "invalid compressed bytes",
    )
    .unwrap();
    let result = check_session(
        Provider::Codex,
        ID,
        &fixture.roots,
        &FakeHost::default(),
        NOW,
    )
    .unwrap();
    assert!(matches!(result, ResumeCheckResult::Unavailable { detail } if !detail.is_empty()));
}

#[test]
fn skip_bypasses_the_lookup() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let result = runtime
        .block_on(check(ResumeCheck::Skip, Provider::Codex, ID))
        .unwrap();
    assert_eq!(result, ResumeCheckResult::Skipped);
}

#[test]
fn require_rejects_unverified_outcomes_without_changing_busy_refusals() {
    for (outcome, diagnostic) in [
        (ResumeCheckResult::NotFound, "no unique match"),
        (ResumeCheckResult::Skipped, "the check was skipped"),
        (
            ResumeCheckResult::Unavailable {
                detail: "process probe failed".into(),
            },
            "process probe failed",
        ),
    ] {
        assert!(refusal(ResumeCheck::Enforce, ID, &outcome).is_none());
        let error = refusal(ResumeCheck::Require, ID, &outcome).unwrap();
        assert_eq!(error.kind, ErrorKind::ResumeUnverified);
        assert_eq!(error.exit_code(), 3);
        assert!(error.message.contains(diagnostic));
    }

    for mode in [ResumeCheck::Require, ResumeCheck::Enforce] {
        assert!(refusal(mode, ID, &ResumeCheckResult::Clear).is_none());
        let outcome = refused("open-elsewhere", "idle", Some("tui"));
        let error = refusal(mode, ID, &outcome).unwrap();
        assert_eq!(error.kind, ErrorKind::SessionBusy);
        assert_eq!(error.exit_code(), 3);
    }
}
