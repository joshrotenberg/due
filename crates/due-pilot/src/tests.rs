use std::cell::{Cell, RefCell};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use tempfile::TempDir;

use crate::{
    Driver, Error, Host, Mode, Output, Provider, Refusal, Roots, Slot, Start, State, TurnEnd,
};

const ID: &str = "7a07afe2-0000-4000-8000-000000000001";
const PROMPT: &str = r#"{"type":"user","message":{"content":"prompt"}}"#;
const ANSWER: &str = r#"{"type":"assistant","message":{"id":"answer","stop_reason":"end_turn","content":[{"type":"text","text":"From the file."}]}}"#;
const OLD: &str = r#"{"type":"assistant","message":{"id":"old","stop_reason":"end_turn","content":[{"type":"text","text":"Old answer."}]}}"#;

struct Fake {
    calls: RefCell<Vec<Vec<String>>>,
    running: Cell<bool>,
    dead: Cell<bool>,
    dead_status: Cell<&'static str>,
    missing: Cell<bool>,
    token: RefCell<String>,
    version: Cell<&'static str>,
    codex_help: Cell<Option<&'static str>>,
    bracket: Cell<bool>,
    pane_mode: Cell<&'static str>,
    timeout_after: Cell<&'static str>,
    screen: Cell<&'static str>,
    next_screen: Cell<Option<&'static str>>,
    after_paste_dead: Cell<bool>,
    after_paste_foreign: Cell<bool>,
    socket_path: RefCell<PathBuf>,
    clients: Cell<&'static str>,
    after_paste_clients: Cell<&'static str>,
    after_paste_screen: Cell<&'static str>,
    writes: RefCell<Option<(PathBuf, String)>>,
    read_only: Cell<bool>,
    control: RefCell<String>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            calls: RefCell::default(),
            running: Cell::new(false),
            dead: Cell::new(false),
            dead_status: Cell::new("1"),
            missing: Cell::new(false),
            version: Cell::new("tmux 3.8"),
            codex_help: Cell::new(Some("--no-daemon")),
            token: RefCell::new("fake-token".into()),
            bracket: Cell::new(true),
            pane_mode: Cell::new("0"),
            timeout_after: Cell::new(""),
            screen: Cell::new("› \n\n"),
            next_screen: Cell::new(None),
            after_paste_dead: Cell::new(false),
            after_paste_foreign: Cell::new(false),
            socket_path: RefCell::default(),
            clients: Cell::new(""),
            after_paste_clients: Cell::new(""),
            after_paste_screen: Cell::new("› prompt"),
            writes: RefCell::default(),
            read_only: Cell::new(false),
            control: RefCell::default(),
        }
    }
}

impl Host for Fake {
    fn executable(&self, _name: &str) -> Option<PathBuf> {
        Some("/fake/stand-in".into())
    }

    fn run(&self, program: &str, args: &[&str], mode: Mode<'_>) -> io::Result<Output> {
        if program == "git" {
            return Ok(Output::default());
        }
        if args == ["--help"] {
            return Ok(Output {
                success: self.codex_help.get().is_some(),
                stdout: self.codex_help.get().unwrap_or_default().into(),
                ..Output::default()
            });
        }
        assert_eq!(program, "tmux");
        if self.missing.get() {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.calls
            .borrow_mut()
            .push(args.iter().map(|arg| (*arg).into()).collect());
        let mut output = Output {
            success: true,
            ..Output::default()
        };
        if args == ["-V"] {
            output.stdout = self.version.get().as_bytes().to_vec();
        } else {
            assert_eq!(args[0], "-L");
            assert!(args[1].starts_with("pilot-"));
            output.stdout = match args[2] {
                "has-session" | "list-sessions" if !self.running.get() => {
                    output.success = false;
                    output.stderr = format!(
                        "no server running on {}",
                        self.socket_path.borrow().display()
                    )
                    .into_bytes();
                    ""
                }
                "-f" => {
                    assert!(matches!(mode, Mode::Start(_)));
                    *self.token.borrow_mut() = args.last().unwrap().to_string();
                    self.running.set(true);
                    "%0\n"
                }
                "show-options" => {
                    return Ok(Output {
                        success: true,
                        stdout: self.token.borrow().as_bytes().to_vec(),
                        stderr: vec![],
                    });
                }
                "display-message" => match *args.last().unwrap() {
                    "#{pane_in_mode}" => self.pane_mode.get(),
                    "#{bracket_paste_flag}" => {
                        if self.bracket.get() {
                            "1"
                        } else {
                            "0"
                        }
                    }
                    "#{pane_dead}" if self.dead.get() => "1\n",
                    "#{pane_dead}" => "0\n",
                    "#{socket_path}" => {
                        output.stdout = self
                            .socket_path
                            .borrow()
                            .to_str()
                            .unwrap()
                            .as_bytes()
                            .to_vec();
                        return Ok(output);
                    }
                    "#{pane_dead_status}" => self.dead_status.get(),
                    key => panic!("unexpected field {key}"),
                },
                "capture-pane" => {
                    let current = self.screen.get();
                    if let Some(next) = self.next_screen.take() {
                        self.screen.set(next);
                    }
                    current
                }
                "list-clients" => self.clients.get(),
                "paste-buffer" => {
                    self.dead.set(self.after_paste_dead.get());
                    if self.after_paste_foreign.get() {
                        self.token.replace("other".into());
                    }
                    self.screen.set(self.after_paste_screen.get());
                    self.clients.set(self.after_paste_clients.get());
                    ""
                }
                "send-keys" if self.read_only.get() => {
                    output.success = false;
                    output.stderr = b"client is read-only".to_vec();
                    ""
                }
                "send-keys" if args.last() == Some(&"Enter") => {
                    self.write_turn()?;
                    ""
                }
                "kill-server" => {
                    self.running.set(false);
                    ""
                }
                "-C" => {
                    let Mode::Control(input) = mode else {
                        panic!("expected control input")
                    };
                    if input.ends_with("'Enter'\n") {
                        self.write_turn()?;
                    }
                    *self.control.borrow_mut() = input.to_owned();
                    ""
                }
                "attach" => {
                    assert!(matches!(mode, Mode::Attach));
                    ""
                }
                "has-session" | "list-sessions" | "load-buffer" | "send-keys" => "",
                cmd => panic!("unexpected tmux command {cmd}"),
            }
            .as_bytes()
            .to_vec();
            if self.timeout_after.get() == args[2] {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        Ok(output)
    }
}

impl Fake {
    fn write_turn(&self) -> io::Result<()> {
        if let Some((path, records)) = self.writes.borrow_mut().take() {
            fs::create_dir_all(path.parent().unwrap())?;
            writeln!(
                OpenOptions::new().create(true).append(true).open(path)?,
                "{records}"
            )?;
        }
        Ok(())
    }

    fn never_typed(&self) {
        assert!(!self.calls.borrow().iter().any(|args| {
            args.get(2)
                .is_some_and(|cmd| matches!(cmd.as_str(), "paste-buffer" | "send-keys" | "-C"))
        }));
    }
}

struct Setup {
    root: TempDir,
    roots: Roots,
    host: Fake,
}

impl Setup {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let roots = Roots::new(
            &root.path().join("claude"),
            &root.path().join("codex"),
            &root.path().join("pilots"),
        );
        Self {
            root,
            roots,
            host: Fake::default(),
        }
    }

    fn driver(&self) -> Driver<'_> {
        let mut driver = Driver::new(self.roots.clone(), &self.host, self.root.path()).unwrap();
        driver.managed_settings = Some(self.root.path().join("managed-settings.json"));
        driver
    }

    fn path(&self) -> PathBuf {
        self.roots
            .claude_projects
            .join("project")
            .join(format!("{ID}.jsonl"))
    }

    fn records(&self, records: &str) {
        fs::create_dir_all(self.path().parent().unwrap()).unwrap();
        fs::write(self.path(), records).unwrap();
    }

    fn existing(&self, owner: Option<&str>) -> Driver<'_> {
        let driver = self.driver();
        fs::create_dir_all(&driver.slot.dir).unwrap();
        for (name, value) in [
            ("provider", "claude"),
            ("session-id", ID),
            ("base", "0"),
            ("pane", "%0"),
            ("server-token", "fake-token"),
        ] {
            driver.slot.write(name, value).unwrap();
        }
        driver
            .slot
            .write("cwd", self.root.path().display())
            .unwrap();
        if let Some(owner) = owner {
            driver.slot.write("owner", owner).unwrap();
        }
        self.host.running.set(true);
        driver
    }
}

#[test]
fn say_does_not_paste_or_press_enter_at_a_dialog() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    for screen in [
        "Update now\n› 1. Install",
        "Trust this folder?\n  › Trust",
        "› \nPress Enter to continue",
        "❯ \nesc to cancel",
        "❯ \nEnter to confirm",
        "❯ \nEnter to select",
    ] {
        setup.host.screen.set(screen);
        assert_eq!(
            driver.say("prompt").unwrap_err().reason(),
            Some(Refusal::NotAtPrompt)
        );
    }
    setup.host.never_typed();
}

#[test]
fn say_rejects_a_prompt_that_can_end_bracketed_paste() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    assert!(matches!(
        driver.say("prompt\x1b[201~\r"),
        Err(Error::Usage(_))
    ));
    setup.host.never_typed();
}

#[test]
fn a_dialog_after_paste_holds_enter() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.host.after_paste_screen.set("› prompt\nEsc to cancel");
    let error = driver.say("prompt").unwrap_err();
    assert_eq!(error.reason(), Some(Refusal::NotAtPrompt));
    assert!(
        error
            .to_string()
            .contains("no longer shows the expected prompt")
    );
    assert!(error.to_string().contains("may hold other text"));
    assert!(error.to_string().contains("Enter was not pressed"));
    assert!(!error.to_string().contains("prompt is in the composer"));
    assert!(!error.to_string().contains("was pasted"));
    assert!(
        !setup
            .host
            .calls
            .borrow()
            .iter()
            .any(|args| args.last().is_some_and(|key| key == "Enter"))
    );
    assert_eq!(driver.slot.offset("from").unwrap(), Some(0));
    assert_eq!(
        fs::read_to_string(driver.slot.dir.join("draft.txt")).unwrap(),
        "prompt"
    );
}

#[test]
fn writable_clients_block_say_and_key() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup
        .host
        .clients
        .set("1 0 watcher\n0 1 a control client\n");
    assert_eq!(
        driver.say("prompt").unwrap_err().reason(),
        Some(Refusal::Taken)
    );
    assert_eq!(
        driver.key(&["Enter".into()]).unwrap_err().reason(),
        Some(Refusal::Taken)
    );
    setup.host.never_typed();
}

#[test]
fn a_client_that_takes_over_after_paste_holds_enter() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.host.after_paste_clients.set("0 0 human\n");
    assert_eq!(
        driver.say("prompt").unwrap_err().reason(),
        Some(Refusal::Taken)
    );
    setup.host.clients.set("");
    let err = driver.say("different").unwrap_err();
    assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
    for text in [
        "earlier prompt",
        "\"prompt\"",
        "same say",
        "due pilot take",
        "due pilot key",
    ] {
        assert!(err.to_string().contains(text), "{err}");
    }
    *setup.host.writes.borrow_mut() = Some((setup.path(), format!("{PROMPT}\n{ANSWER}")));
    assert_eq!(
        driver.say("prompt").unwrap().text.as_deref(),
        Some("From the file.")
    );
    let calls = setup.host.calls.borrow();
    assert_eq!(
        calls
            .iter()
            .filter(|args| args.get(2).is_some_and(|cmd| cmd == "paste-buffer"))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|args| args.last().is_some_and(|key| key == "Enter"))
            .count(),
        1
    );
    assert!(!driver.slot.dir.join("draft.txt").exists());
}

#[test]
fn an_unanswered_prompt_is_an_open_turn() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.records(&format!("{PROMPT}\n"));
    assert_eq!(
        driver.say("prompt").unwrap_err().reason(),
        Some(Refusal::TurnOpen)
    );
    setup.host.never_typed();
}

#[test]
fn an_exited_tui_refuses_input_but_its_screen_can_be_read() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.host.dead.set(true);
    assert_eq!(
        driver.say("prompt").unwrap_err().reason(),
        Some(Refusal::Exited)
    );
    assert_eq!(driver.screen().unwrap().text, "› ");
    setup.host.never_typed();
}

#[test]
fn say_and_wait_report_the_first_fast_answer_after_the_saved_offset() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    let old = format!("{PROMPT}\n{OLD}\n");
    setup.records(&old);
    *setup.host.writes.borrow_mut() = Some((setup.path(), format!("{PROMPT}\n{ANSWER}")));
    let answer = driver.say("prompt").unwrap();
    assert_eq!(answer.text.as_deref(), Some("From the file."));
    assert_eq!(driver.slot.offset("from").unwrap(), Some(old.len() as u64));

    // A turn started at the keyboard later does not replace say's answer.
    writeln!(
        OpenOptions::new().append(true).open(setup.path()).unwrap(),
        "{PROMPT}\n{OLD}"
    )
    .unwrap();
    setup.host.dead.set(true);
    assert_eq!(driver.wait(Some(Duration::ZERO)).unwrap().text, answer.text);
}

#[test]
fn wait_reports_open_without_typing() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    driver.slot.write("from", 0).unwrap();
    setup.records(&format!("{PROMPT}\n"));
    assert_eq!(
        driver.wait(Some(Duration::ZERO)).unwrap().end,
        TurnEnd::Open
    );
    setup.host.never_typed();
}

#[test]
fn watch_is_read_only_and_take_is_writable() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    driver.watch().unwrap();
    driver.take().unwrap();
    let calls = setup.host.calls.borrow();
    let mut attach = calls
        .iter()
        .filter(|args| args.get(2).is_some_and(|cmd| cmd == "attach"));
    assert!(attach.next().unwrap().iter().any(|flag| flag == "-r"));
    assert!(!attach.next().unwrap().iter().any(|flag| flag == "-r"));
    assert!(attach.next().is_none());
}

#[test]
fn a_read_only_watcher_allows_keys_via_control_mode() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.host.clients.set("1 0 watcher\n");
    setup.host.read_only.set(true);
    driver
        .key(&[";".into(), "$HOME".into(), "'".into()])
        .unwrap();
    let calls = setup.host.calls.borrow();
    let send = calls
        .iter()
        .find(|args| args.get(2).is_some_and(|cmd| cmd == "send-keys"))
        .unwrap();
    assert!(send.iter().any(|arg| arg == "\\;"));
    assert_eq!(
        *setup.host.control.borrow(),
        "'send-keys' '-t' '%0' '--' ';' '$HOME' ''\\'''\n"
    );
}

#[test]
fn stop_kills_the_server_and_preserves_the_session_file() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.records(PROMPT);
    assert_eq!(driver.stop().unwrap().session_id.as_deref(), Some(ID));
    assert!(!setup.host.running.get());
    assert!(!driver.slot.dir.exists());
    assert_eq!(fs::read_to_string(setup.path()).unwrap(), PROMPT);
}

#[test]
fn start_creates_compatible_state_and_uses_the_claude_tui_policy() {
    let setup = Setup::new();
    let driver = setup.driver();
    let mut options = Start::new(Provider::Claude);
    options.edit = true;
    options.net = true;
    options.manual = true;
    options.model = Some("example:model".into());
    let pilot = driver.start(&options).unwrap();
    assert!(uuid::Uuid::parse_str(pilot.session_id.as_deref().unwrap()).is_ok());
    assert_eq!(driver.slot.value("owner").unwrap().as_deref(), Some("due"));
    assert_eq!(
        driver.slot.value("provider").unwrap().as_deref(),
        Some("claude")
    );
    assert_eq!(driver.slot.offset("base").unwrap(), Some(0));
    assert_eq!(driver.slot.pane().unwrap(), "%0");
    assert_eq!(driver.list().unwrap()[0].state, State::Idle);
    let launch = fs::read_to_string(driver.slot.dir.join("launch.sh")).unwrap();
    assert!(launch.contains("'--permission-mode' 'manual'"));
    assert!(launch.contains(r#""allowedDomains":["*"]"#));
    assert!(!launch.contains("allowUnixSockets"));
    assert!(!launch.contains("allowAllUnixSockets"));
    assert!(!launch.contains("allowLocalBinding"));
    assert!(launch.contains(r#""enableWeakerNetworkIsolation":true"#));
    assert!(launch.contains("'--effort' 'medium'"));
    assert!(launch.contains("'--model' 'example:model'"));
    assert!(!launch.contains("--permission-prompts"));
}

#[test]
fn codex_runs_without_its_shared_server_when_it_has_one() {
    let launch = |help| {
        let setup = Setup::new();
        setup.host.codex_help.set(help);
        let driver = setup.driver();
        driver
            .start(&Start::new(Provider::Codex))
            .map(|_| fs::read_to_string(driver.slot.dir.join("launch.sh")).unwrap())
    };
    assert!(launch(Some("--no-daemon")).unwrap().contains("--no-daemon"));
    assert!(
        !launch(Some("--no-alt-screen"))
            .unwrap()
            .contains("--no-daemon")
    );
    assert!(matches!(launch(None), Err(Error::Failed(_))));
}

#[test]
fn codex_is_ready_only_after_its_startup_composer() {
    const STARTING: &str = "  Resuming session…\n› Ask Codex to do anything\n  ? for shortcuts";
    const READY: &str =
        "› Ask Codex to do anything\n  GPT-6-Sol medium · ~/work\n  ← for agents · ? for shortcuts";
    let captures = |next| {
        let setup = Setup::new();
        setup.host.screen.set(STARTING);
        setup.host.next_screen.set(next);
        setup.driver().start(&Start::new(Provider::Codex)).unwrap();
        let calls = setup.host.calls.borrow();
        calls
            .iter()
            .filter(|call| call.get(2).is_some_and(|name| name == "capture-pane"))
            .count()
    };
    assert_eq!(captures(Some(READY)), 2);
    // Another version may keep this footer, so it is accepted after a while.
    assert!(captures(None) > 10);
}

#[test]
fn a_new_codex_file_is_discovered_only_after_the_first_prompt() {
    let setup = Setup::new();
    let driver = setup.driver();
    let mut options = Start::new(Provider::Codex);
    options.net = true;
    let pilot = driver.start(&options).unwrap();
    assert!(pilot.session_id.is_none());
    assert!(!driver.slot.dir.join("session-file").exists());
    let launch = fs::read_to_string(driver.slot.dir.join("launch.sh")).unwrap();
    for argument in [
        r#"default_permissions="pilot-net""#,
        "check_for_update_on_startup=false",
        "--no-alt-screen",
        "'--no-daemon'",
    ] {
        assert!(launch.contains(argument));
    }
    assert!(!launch.contains("sandbox_mode="));
    assert!(!launch.contains("--ignore-user-config"));
    assert!(!launch.contains("--ignore-rules"));
    let (file, mut records) = codex_turn(&setup, &driver);
    records.push_str(CODEX_ANSWER);
    *setup.host.writes.borrow_mut() = Some((file.clone(), records));
    let answer = driver.say("prompt").unwrap();
    assert_eq!(answer.text.as_deref(), Some("Answer."));
    assert_eq!(answer.session_id.as_deref(), Some(ID));
    assert_eq!(driver.slot.file(&setup.roots).unwrap().unwrap().path, file);
    assert_eq!(driver.wait(None).unwrap(), answer);
}

const CODEX_ANSWER: &str =
    r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Answer."}}"#;

fn codex_turn(setup: &Setup, driver: &Driver<'_>) -> (PathBuf, String) {
    let now = due_session::json::iso(std::time::SystemTime::now());
    let date = now[..10].replace('-', "/");
    let file = setup
        .roots
        .codex_sessions
        .join(date)
        .join(format!("rollout-2026-11-29T00-00-00-{ID}.jsonl"));
    let cwd = driver.cwd.display();
    let records = format!(
        r#"{{"type":"session_meta","payload":{{"timestamp":"{now}","cwd":"{cwd}","originator":"codex-tui"}}}}
{{"type":"event_msg","payload":{{"type":"task_started"}}}}
{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"prompt"}}]}}}}
"#
    );
    (file, records)
}

#[test]
fn a_possible_manually_started_codex_turn_blocks_say_until_resume() {
    let setup = Setup::new();
    let driver = setup.driver();
    driver.start(&Start::new(Provider::Codex)).unwrap();
    let (file, records) = codex_turn(&setup, &driver);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, records).unwrap();
    let recovery = format!("due pilot stop, then due pilot start codex -r {ID}");
    let err = driver.say("next").unwrap_err();
    assert_eq!(err.reason(), Some(Refusal::TurnOpen));
    assert!(err.to_string().contains(&recovery));
    writeln!(
        OpenOptions::new().append(true).open(&file).unwrap(),
        "{CODEX_ANSWER}"
    )
    .unwrap();
    let err = driver.say("next").unwrap_err();
    assert_eq!(err.reason(), Some(Refusal::OpenElsewhere));
    assert!(err.to_string().contains(&recovery));
    setup.host.never_typed();
}

#[test]
fn foreign_pilots_can_be_listed_and_read_but_only_due_pilots_can_be_driven() {
    let setup = Setup::new();
    let driver = setup.existing(None);
    let elsewhere = Slot::new(setup.roots.pilot_state.join("12345678"));
    fs::create_dir(&elsewhere.dir).unwrap();
    elsewhere.write("owner", "due").unwrap();
    elsewhere.write("provider", "codex").unwrap();
    elsewhere.write("pane", "%1").unwrap();

    for owner in [None, Some("other")] {
        let rows = driver.list().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.owner.as_deref() == owner));
        assert!(rows.iter().any(|row| row.owner.as_deref() == Some("due")));
        assert!(driver.screen().unwrap().at_prompt);
        driver.watch().unwrap();
        let expected = Some(Refusal::OpenElsewhere);
        assert_eq!(driver.say("prompt").unwrap_err().reason(), expected);
        assert_eq!(
            driver.key(&["Enter".into()]).unwrap_err().reason(),
            expected
        );
        assert_eq!(driver.take().unwrap_err().reason(), expected);
        assert_eq!(driver.stop().unwrap_err().reason(), expected);
        assert_eq!(
            driver
                .start(&Start::new(Provider::Claude))
                .unwrap_err()
                .reason(),
            expected
        );
        driver.slot.write("owner", "other").unwrap();
    }
    setup.host.never_typed();
    assert!(setup.host.running.get());
    assert!(driver.slot.dir.exists());
}

#[test]
fn missing_tmux_is_typed_for_each_verb() {
    let setup = Setup::new();
    let driver = setup.driver();
    setup.host.missing.set(true);
    for error in [
        driver.start(&Start::new(Provider::Claude)).unwrap_err(),
        driver.say("prompt").unwrap_err(),
        driver.wait(None).unwrap_err(),
        driver.screen().unwrap_err(),
        driver.key(&["Enter".into()]).unwrap_err(),
        driver.watch().unwrap_err(),
        driver.take().unwrap_err(),
        driver.stop().unwrap_err(),
        driver.list().unwrap_err(),
    ] {
        assert!(matches!(error, Error::NotFound("tmux")));
    }
}

#[test]
fn normalize_line_endings_and_name_every_unsafe_control_byte() {
    assert_eq!(
        crate::turn::normalize("one\r\ntwo\rthree\tfour").unwrap(),
        "one\ntwo\nthree\tfour"
    );
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    for byte in (0..32u8).chain([0x7f]).filter(|b| !b"\t\r\n".contains(b)) {
        let error = driver.say(&format!("p{}", char::from(byte))).unwrap_err();
        assert!(matches!(error, Error::Usage(_)));
        assert!(error.to_string().contains(&format!("0x{byte:02X}")));
    }
    setup.host.bracket.set(false);
    assert_eq!(
        driver.say("one\rtwo").unwrap_err().reason(),
        Some(Refusal::NotAtPrompt)
    );
    assert_eq!(
        driver.say("one\ttwo").unwrap_err().reason(),
        Some(Refusal::NotAtPrompt)
    );
    setup.host.never_typed();
}

#[test]
fn staged_prompt_uses_the_scripts_prefix_and_placeholders_but_checks_numbered_choices() {
    use crate::turn::staged;
    assert!(!staged("› 1. Trust and continue", "1"));
    assert!(staged("› 1. review the diff", "1. review the diff"));
    assert!(!staged("› 1. review", "1. review the diff"));
    // A numbered first line wrapped by the TUI, short of the pane width.
    assert!(staged(
        "› 1. review the\n  diff\n\n  ? for shortcuts",
        "1. review the diff"
    ));
    assert!(!staged(
        "› 1. Trust and continue\n  2. Exit",
        "1. Trust and continue with it"
    ));
    assert!(staged(
        "› abcdefghijklmnopqrst",
        &"abcdefghijklmnopqrstuvwxyz".repeat(6)
    ));
    assert!(staged("› 🎈🎈🎈🎈🎈🎈🎈🎈🎈🎈", &"🎈".repeat(30)));
    assert!(staged("› First words", "\n \nFirst words"));
    assert!(staged(
        "› [Pasted text #1 +14 lines]",
        &["line"; 15].join("\n")
    ));
    assert!(staged("❯ [Pasted Content 3500 chars]", &"z".repeat(3500)));
    assert!(!staged(" › [Pasted Content 3500 chars]", "x"));
    assert!(!staged("› [Pasted text #1 +14 lines]\nEsc to cancel", "x"));
}

#[test]
fn stale_mismatched_and_busy_state_have_distinct_outcomes() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    let lock = driver.slot.lock().unwrap().unwrap();
    assert_eq!(
        driver.say("prompt").unwrap_err().reason(),
        Some(Refusal::Busy)
    );
    drop(lock);
    setup.host.token.replace("some-other-server".into());
    for err in [
        driver.say("prompt").unwrap_err(),
        driver.key(&["Enter".into()]).unwrap_err(),
        driver.take().unwrap_err(),
        driver.stop().unwrap_err(),
    ] {
        assert_eq!(err.reason(), Some(Refusal::OpenElsewhere));
        assert!(err.to_string().contains("stale"));
    }
    setup.host.never_typed();
    setup.host.running.set(false);
    assert!(driver.stop().unwrap().already_gone);
    assert!(!driver.slot.dir.exists());
}

#[test]
fn list_keeps_good_rows_and_reports_unknown_panes_and_read_errors() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    let bad = setup.roots.pilot_state.join("11111111");
    fs::create_dir_all(bad.join("owner")).unwrap();
    let rows = driver.list().unwrap();
    assert!(rows.iter().any(|row| row.state == State::Idle));
    assert!(rows.iter().any(|row| row.state_dir == bad
        && row.state == State::Unreadable
        && row.problem.is_some()));
    driver.slot.remove("pane").unwrap();
    assert!(
        driver
            .list()
            .unwrap()
            .iter()
            .any(|row| row.state == State::Unknown && row.problem.is_some())
    );
}

#[test]
fn start_checks_version_and_cleans_up_an_exec_failure() {
    let setup = Setup::new();
    let driver = setup.driver();
    let options = Start::new(Provider::Claude);
    setup.host.version.set("tmux 3.6a");
    assert_eq!(
        driver.start(&options).unwrap_err().reason(),
        Some(Refusal::UnsupportedTmux)
    );
    assert!(!driver.slot.dir.exists());
    setup.host.version.set("tmux 3.7");
    setup.host.dead.set(true);
    setup.host.dead_status.set("127");
    assert!(matches!(
        driver.start(&options),
        Err(Error::NotFound("claude"))
    ));
    assert!(!setup.host.running.get());
    assert!(!driver.slot.dir.exists());
}

#[test]
fn a_cleared_draft_allows_a_fresh_paste() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.host.after_paste_clients.set("0 0 human");
    assert_eq!(
        driver.say("prompt").unwrap_err().reason(),
        Some(Refusal::Taken)
    );
    setup.host.clients.set("");
    setup.host.after_paste_clients.set("");
    setup.host.screen.set("› Ask Codex to do anything");
    setup.host.after_paste_screen.set("› next");
    *setup.host.writes.borrow_mut() = Some((setup.path(), format!("{PROMPT}\n{ANSWER}")));
    assert_eq!(driver.say("next").unwrap().end, TurnEnd::Ended);
    assert!(!driver.slot.dir.join("draft.txt").exists());
}

#[test]
fn copy_mode_with_a_depth_greater_than_one_is_cancelled() {
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    setup.host.pane_mode.set("2");
    driver
        .say_with("prompt", Some(Duration::ZERO), |_| {})
        .unwrap();
    let calls = setup.host.calls.borrow();
    let cancel = calls
        .iter()
        .position(|args| args.ends_with(&["-X".into(), "cancel".into()]))
        .unwrap();
    let paste = calls
        .iter()
        .position(|args| args.get(2).is_some_and(|cmd| cmd == "paste-buffer"))
        .unwrap();
    assert!(cancel < paste);
}

#[test]
fn uncertain_delivery_preserves_the_new_prompts_follow_position() {
    for cmd in ["paste-buffer", "send-keys", "-C"] {
        let setup = Setup::new();
        let driver = setup.existing(Some("due"));
        let old = format!("{PROMPT}\n{OLD}\n");
        setup.records(&old);
        driver.slot.write("from", 0).unwrap();
        driver.slot.write_raw("prompt.txt", "previous").unwrap();
        setup.host.timeout_after.set(cmd);
        setup.host.read_only.set(cmd == "-C");
        *setup.host.writes.borrow_mut() = Some((setup.path(), format!("{PROMPT}\n{ANSWER}")));
        let err = driver.say("prompt").unwrap_err();
        assert!(matches!(&err, Error::Io(e) if e.kind() == io::ErrorKind::TimedOut));
        assert_eq!(driver.slot.offset("from").unwrap(), Some(old.len() as u64));
        assert_eq!(
            fs::read_to_string(driver.slot.dir.join("prompt.txt")).unwrap(),
            "prompt"
        );
        if cmd == "paste-buffer" {
            assert!(err.to_string().contains("draft may be in the composer"));
            assert_eq!(driver.wait(Some(Duration::ZERO)).unwrap().text, None);
        } else {
            assert!(err.to_string().contains("Enter may have been pressed"));
            assert!(err.to_string().contains("due pilot wait"));
            assert_eq!(
                driver.wait(None).unwrap().text.as_deref(),
                Some("From the file.")
            );
            assert!(!driver.slot.dir.join("draft.txt").exists());
        }
    }
}

#[test]
fn wait_remembers_the_codex_rollout_that_appeared_after_say_timed_out() {
    let setup = Setup::new();
    let driver = setup.driver();
    driver.start(&Start::new(Provider::Codex)).unwrap();
    let answer = driver
        .say_with("prompt", Some(Duration::ZERO), |_| {})
        .unwrap();
    assert!(answer.session_id.is_none());
    let (file, records) = codex_turn(&setup, &driver);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, records + CODEX_ANSWER + "\n").unwrap();
    assert_eq!(driver.wait(None).unwrap().session_id.as_deref(), Some(ID));
    assert_eq!(
        driver.slot.value("session-id").unwrap().as_deref(),
        Some(ID)
    );
    assert_eq!(driver.slot.file(&setup.roots).unwrap().unwrap().path, file);
}

#[test]
fn reuse_validates_the_draft_before_deciding_and_before_enter() {
    let draft = "abcdefghijklmnopqrst original";
    for changed in [
        "› abcdefghijklmnopqrst edited",
        "› [Pasted text #2 +4 lines]",
        "› [Pasted Content 99 chars]",
        "› abcdefghijklmnopqrst original\n1\n2\n3\n4\n5\n6\n7\n8",
        "› abcdefghijklmnopqrst\n  edited",
        "› abcdefghijklmnopqrst",
    ] {
        for late in [false, true] {
            let setup = Setup::new();
            let driver = setup.existing(Some("due"));
            driver.slot.write_raw("draft.txt", draft).unwrap();
            if late {
                setup.host.screen.set("› abcdefghijklmnopqrst original");
                setup.host.next_screen.set(Some(changed));
            } else {
                setup.host.screen.set(changed);
            }
            let err = driver.say(draft).unwrap_err();
            assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
            for text in ["prompt Due left", "due pilot take", "due pilot key"] {
                assert!(err.to_string().contains(text), "{err}");
            }
            setup.host.never_typed();
            assert_eq!(driver.slot.value("draft.txt").unwrap().unwrap(), draft);
        }
    }
}

#[test]
fn reuse_accepts_matching_placeholder_counts_and_a_visible_numbered_line() {
    for (draft, shown) in [
        ("α\nb\n", "› [Pasted text #12 +2 lines]"),
        ("🐳a\nb", "❯ [Pasted Content 4 chars]"),
        ("1. fix it", "› 1. fix it\n1\n2\n3\n4\n5\n6\n7"),
        (
            "review the long first line\nsecond line",
            "› review the long\n  first line\n  second line\n1\n2\n3\n4\n5\n6\n7",
        ),
    ] {
        let setup = Setup::new();
        let driver = setup.existing(Some("due"));
        driver.slot.write_raw("draft.txt", draft).unwrap();
        setup.host.screen.set(shown);
        driver
            .say_with(draft, Some(Duration::ZERO), |_| {})
            .unwrap();
        let calls = setup.host.calls.borrow();
        assert!(
            !calls
                .iter()
                .any(|args| args.get(2).is_some_and(|cmd| cmd == "paste-buffer"))
        );
        assert_eq!(
            calls
                .iter()
                .filter(|args| args.last().is_some_and(|key| key == "Enter"))
                .count(),
            1
        );
    }
}

#[test]
fn draft_refusal_quotes_first_nonblank_line_even_at_a_numbered_choice() {
    for shown in ["› Fix it", "› 1. trust this folder"] {
        let setup = Setup::new();
        let driver = setup.existing(Some("due"));
        driver.slot.write_raw("draft.txt", "\nFix it").unwrap();
        setup.host.screen.set(shown);
        let err = driver.say("different").unwrap_err();
        assert_eq!(err.reason(), Some(Refusal::NotAtPrompt));
        assert!(err.to_string().contains("earlier prompt from Due"));
        assert!(err.to_string().contains("\"Fix it\""));
        setup.host.never_typed();
    }
}

#[test]
fn held_enter_after_take_exit_or_owner_change_only_reports_the_paste() {
    for reason in [Refusal::Taken, Refusal::Exited, Refusal::OpenElsewhere] {
        let setup = Setup::new();
        let driver = setup.existing(Some("due"));
        match reason {
            Refusal::Taken => setup.host.after_paste_clients.set("0 0 taken"),
            Refusal::Exited => setup.host.after_paste_dead.set(true),
            Refusal::OpenElsewhere => setup.host.after_paste_foreign.set(true),
            _ => unreachable!(),
        }
        let err = driver.say("prompt").unwrap_err();
        assert_eq!(err.reason(), Some(reason));
        assert!(
            err.to_string()
                .contains("prompt was pasted and Enter was not pressed")
        );
        assert!(!err.to_string().contains("in the composer"));
    }
}

#[cfg(unix)]
#[test]
fn stop_unlinks_only_its_own_socket_and_only_after_stopping_a_live_server() {
    use std::os::unix::net::UnixListener;
    for live in [false, true] {
        for same_name in [false, true] {
            for socket in [false, true] {
                let setup = Setup::new();
                let driver = setup.existing(Some("due"));
                let name = if same_name {
                    driver.slot.socket.clone()
                } else {
                    format!("other-{}", driver.slot.socket)
                };
                let path = setup.root.path().join(name);
                if socket {
                    drop(UnixListener::bind(&path).unwrap());
                } else {
                    fs::write(&path, "").unwrap();
                }
                setup.host.socket_path.replace(path.clone());
                setup.host.running.set(live);
                assert_eq!(driver.stop().unwrap().already_gone, !live);
                assert_eq!(path.exists(), !(live && same_name && socket));
            }
        }
    }
}

#[test]
fn reuse_needs_every_line_of_the_draft_and_accepts_a_bare_placeholder() {
    let draft = "first line\nsecond line";
    for (shown, sent) in [
        ("› first line\n  second line\n  ? for shortcuts", true),
        ("› first line\n  second lime\n  ? for shortcuts", false),
        ("› first line\n  ? for shortcuts", false),
    ] {
        let setup = Setup::new();
        let driver = setup.existing(Some("due"));
        driver.slot.write_raw("draft.txt", draft).unwrap();
        setup.host.screen.set(shown);
        let result = driver.say_with(draft, Some(Duration::ZERO), |_| {});
        assert_eq!(result.is_ok(), sent, "{shown}");
        if !sent {
            setup.host.never_typed();
        }
    }
    let setup = Setup::new();
    let driver = setup.existing(Some("due"));
    driver.slot.write_raw("draft.txt", "one long line").unwrap();
    setup.host.screen.set("❯ [Pasted text #3]");
    driver
        .say_with("one long line", Some(Duration::ZERO), |_| {})
        .unwrap();
}
