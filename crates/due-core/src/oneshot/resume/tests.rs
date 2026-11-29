use std::{fs, io};

use super::*;

const ID: &str = "abcdef";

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
        fs::write(
            project.join(format!("{id}.jsonl")),
            if open { prompt } else { "" },
        )
        .unwrap();
    }

    fn claude_record(&self) {
        fs::create_dir_all(&self.roots.claude_records).unwrap();
        let record = serde_json::json!({
            "sessionId": ID,
            "pid": 42,
            "procStart": "Sat Nov 28 15:57:33 2026",
            "entrypoint": "cli",
            "status": "idle"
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
        check(
            ResumeCheck::default(),
            Provider::Claude,
            id,
            &self.roots,
            host,
        )
        .unwrap()
    }
}

#[derive(Default)]
struct FakeHost {
    clients: &'static str,
    dead: &'static str,
    screen: &'static str,
    failed_probe: Option<&'static str>,
}

impl Host for FakeHost {
    fn run(&self, program: &str, args: &[&str], _: bool) -> (bool, String) {
        let output = match (program, args) {
            ("ps", ["-o", "lstart=", "-p", "42"]) => "Sat Nov 28 15:57:33 2026",
            ("lsof", ["-F", "pn", "+D", _]) => "",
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
    fixture.claude_record();
    assert_eq!(
        fixture.check(ID, &FakeHost::default()),
        refused("open-elsewhere", "idle", Some("tui"))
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
    fixture.claude_record();
    let error = check(
        ResumeCheck::Enforce,
        Provider::Codex,
        ID,
        &fixture.roots,
        &FakeHost {
            failed_probe: Some("ps"),
            ..FakeHost::default()
        },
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
fn failed_holder_probe_preserves_the_error() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    fixture.claude_record();
    fs::create_dir_all(&fixture.roots.codex_locks).unwrap();
    for program in ["ps", "lsof"] {
        let host = FakeHost {
            failed_probe: Some(program),
            ..FakeHost::default()
        };
        assert_eq!(
            fixture.check(ID, &host),
            ResumeCheckResult::Unavailable {
                detail: format!("run {program}: probe denied")
            }
        );
    }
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
    let result = check(
        ResumeCheck::Enforce,
        Provider::Codex,
        ID,
        &fixture.roots,
        &FakeHost::default(),
    )
    .unwrap();
    assert!(matches!(result, ResumeCheckResult::Unavailable { detail } if !detail.is_empty()));
}

#[test]
fn skip_bypasses_the_lookup() {
    let fixture = Fixture::new();
    fixture.session(ID, false);
    let result = check(
        ResumeCheck::Skip,
        Provider::Codex,
        ID,
        &fixture.roots,
        &FakeHost::default(),
    )
    .unwrap();
    assert_eq!(result, ResumeCheckResult::Skipped);
}
