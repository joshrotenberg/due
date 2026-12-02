use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

// Copying a new executable must not overlap a fork/exec in another test thread.
// CLOEXEC closes an inherited writable handle at exec, not at fork; that brief
// inheritance can make Linux reject execution of the copy with ETXTBSY.
static COPY_OR_SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn capture(command: &mut Command) -> Output {
    let child = {
        let _guard = COPY_OR_SPAWN.lock().unwrap();
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    // The spawn has completed exec before releasing the lock. Process execution
    // and output collection can still proceed concurrently with other tests.
    child.wait_with_output().unwrap()
}

// Expected public routes are independent of the production catalog.
const ENTRIES: &[&str] = &[
    "configure",
    "delegate",
    "sessions",
    "setup",
    "work-loop",
    #[cfg(feature = "pilot")]
    "pilot",
    #[cfg(feature = "recall")]
    "recall",
];
const REFERENCES: &[(&str, &str)] = &[
    ("configure", "environment"),
    ("configure", "providers"),
    ("configure", "requests"),
    ("delegate", "contracts"),
    ("delegate", "observe"),
    ("delegate", "resident"),
    ("delegate", "run"),
    ("delegate", "use-cases"),
    ("setup", "overview"),
    #[cfg(feature = "mcp-stdio")]
    ("setup", "mcp"),
    #[cfg(all(unix, feature = "mcp-stdio"))]
    ("setup", "repl"),
    #[cfg(feature = "rpc")]
    ("setup", "rpc"),
];

struct Standalone {
    root: TempDir,
    binary: PathBuf,
}

impl Standalone {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let binary = root
            .path()
            .join(format!("relocated-due{}", std::env::consts::EXE_SUFFIX));
        {
            let _guard = COPY_OR_SPAWN.lock().unwrap();
            fs::copy(env!("CARGO_BIN_EXE_due"), &binary).unwrap();
        }
        for directory in ["cwd", "tmp"] {
            fs::create_dir(root.path().join(directory)).unwrap();
        }
        Self { root, binary }
    }

    fn run(&self, args: &[&str]) -> Output {
        capture(
            Command::new(&self.binary)
                .args(args)
                .current_dir(self.root.path().join("cwd"))
                .env_clear()
                .env("PATH", "")
                .env("TMPDIR", self.root.path().join("tmp"))
                .env("TMP", self.root.path().join("tmp"))
                .env("TEMP", self.root.path().join("tmp"))
                .env("PILOT_STATE_DIR", self.root.path().join("pilots"))
                .env("TMUX_TMPDIR", self.root.path().join("sockets"))
                .stdin(Stdio::null()),
        )
    }

    fn assert_no_files_written(&self) {
        for directory in ["cwd", "tmp"] {
            assert_eq!(
                fs::read_dir(self.root.path().join(directory))
                    .unwrap()
                    .count(),
                0,
                "skills wrote files to {directory}"
            );
        }
        assert_eq!(fs::read_dir(self.root.path()).unwrap().count(), 3);
    }
}

fn describe(output: &Output) -> String {
    format!(
        "status={:?}, stdout={}, stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn success(output: &Output) {
    assert!(output.status.success(), "{}", describe(output));
    assert!(output.stderr.is_empty(), "{}", describe(output));
}

fn envelope(output: &Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    let value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("invalid JSON: {error}; {}", describe(output)));
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["cli_version"], env!("CARGO_PKG_VERSION"));
    value
}

#[cfg(feature = "recall")]
#[test]
fn recall_guide_names_only_supported_subcommands_and_flags() {
    fn flags(text: &str) -> BTreeSet<&str> {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|word| {
                word.strip_prefix("--")
                    .is_some_and(|flag| flag.starts_with(|c: char| c.is_ascii_alphanumeric()))
            })
            .collect()
    }

    fn help_flags(help: &str) -> impl Iterator<Item = &str> {
        help.lines()
            .map(str::trim_start)
            .filter(|line| line.starts_with('-'))
            .flat_map(|line| flags(line.split("  ").next().unwrap()))
    }

    let standalone = Standalone::new();
    let output = standalone.run(&["skills", "show", "recall"]);
    success(&output);
    let guide = String::from_utf8(output.stdout).unwrap();
    let group = standalone.run(&["recall", "--help"]);
    success(&group);
    let group_help = String::from_utf8(group.stdout).unwrap();
    let commands = group_help
        .split_once("Commands:\n")
        .unwrap()
        .1
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_whitespace().next())
        .collect::<BTreeSet<_>>();
    let mut all_flags: BTreeSet<_> = help_flags(&group_help).collect();
    let mut help = std::collections::BTreeMap::new();
    let inline = guide.split('`').skip(1).step_by(2);
    let lines = guide.lines().map(str::trim_start);
    for example in inline.chain(lines) {
        let Some(command) = example.strip_prefix("due recall ") else {
            continue;
        };
        let name = command.split_whitespace().next().unwrap();
        if name.starts_with('-') {
            for flag in flags(command) {
                assert!(all_flags.contains(flag), "unknown group flag in {example}");
            }
            continue;
        }
        assert!(commands.contains(name), "unknown subcommand in {example}");
        let subcommand_help = help.entry(name).or_insert_with(|| {
            let output = standalone.run(&["recall", name, "--help"]);
            success(&output);
            String::from_utf8(output.stdout).unwrap()
        });
        for flag in flags(command) {
            assert!(
                help_flags(subcommand_help).any(|allowed| allowed == flag),
                "unknown flag in {example}"
            );
        }
    }
    assert_eq!(
        help.keys().copied().collect::<BTreeSet<_>>(),
        commands
            .into_iter()
            .filter(|&name| name != "help")
            .collect(),
        "the guide should show every Recall command"
    );
    for subcommand_help in help.values() {
        all_flags.extend(help_flags(subcommand_help));
    }
    let last = standalone.run(&["session", "last", "--help"]);
    success(&last);
    let last = String::from_utf8(last.stdout).unwrap();
    let last_flags: BTreeSet<_> = help_flags(&last).collect();
    for flag in ["--turn", "--types", "--chars"] {
        assert!(last_flags.contains(flag));
        assert!(guide.contains(flag) && group_help.contains(flag));
    }
    for flag in flags(&guide) {
        // Resume belongs to due run.
        if flag != "--resume" && !last_flags.contains(flag) {
            assert!(all_flags.contains(flag), "unknown Recall flag {flag}");
        }
    }
}

#[test]
fn relocated_binary_lists_embedded_skills_without_provider_or_assets() {
    let standalone = Standalone::new();
    let mut catalogs = Vec::new();
    for args in [
        vec!["skills", "--output", "json"],
        vec!["skills", "list", "--output", "json"],
        vec!["skills", "--output", "json", "list"],
    ] {
        let output = standalone.run(&args);
        success(&output);
        let catalog = envelope(&output, 0);
        let skills = catalog["skills"].as_array().unwrap();
        let names: BTreeSet<_> = skills
            .iter()
            .map(|skill| {
                assert!(!skill["description"].as_str().unwrap().trim().is_empty());
                skill["name"].as_str().unwrap()
            })
            .collect();
        assert_eq!(skills.len(), ENTRIES.len());
        assert_eq!(names, ENTRIES.iter().copied().collect());
        catalogs.push(catalog);
    }
    assert!(catalogs.windows(2).all(|pair| pair[0] == pair[1]));
    standalone.assert_no_files_written();
}

#[test]
fn text_catalog_lists_names_and_descriptions_and_defaults_to_list() {
    let standalone = Standalone::new();
    let default = standalone.run(&["skills"]);
    let explicit = standalone.run(&["skills", "list", "--output", "text"]);
    success(&default);
    success(&explicit);
    assert_eq!(default.stdout, explicit.stdout);
    let text = String::from_utf8(default.stdout).unwrap();
    let catalog = envelope(&standalone.run(&["skills", "--output", "json"]), 0);
    for skill in catalog["skills"].as_array().unwrap() {
        assert!(text.contains(skill["name"].as_str().unwrap()));
        assert!(text.contains(skill["description"].as_str().unwrap()));
    }
    standalone.assert_no_files_written();
}

#[test]
fn show_returns_complete_canonical_documents_in_text_and_json() {
    let standalone = Standalone::new();
    let entries = ENTRIES
        .iter()
        .map(|&name| (name, format!("{name}/SKILL.md")));
    let refs = REFERENCES
        .iter()
        .map(|&(skill, name)| (name, format!("{skill}/references/{name}.md")));
    let all = envelope(
        &standalone.run(&["skills", "list", "--all", "--output", "json"]),
        0,
    );
    let listed = all["skills"].as_array().unwrap();
    assert_eq!(listed.len(), ENTRIES.len() + REFERENCES.len());
    for (name, path) in entries.chain(refs) {
        let expected = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../plugin/due/skills")
                .join(&path),
        )
        .unwrap();
        let item = listed.iter().find(|s| s["path"] == path).unwrap();
        assert_eq!(item["name"], name);
        let kind = if path.ends_with("/SKILL.md") {
            let header = expected
                .strip_prefix("---\n")
                .unwrap()
                .split_once("\n---\n")
                .unwrap()
                .0;
            assert!(header.lines().any(|l| l == format!("name: {name}")));
            let kind = if name == "work-loop" {
                "example"
            } else {
                "tool"
            };
            assert!(header.lines().any(|line| line == format!("  kind: {kind}")));
            kind
        } else {
            let header = expected
                .strip_prefix("---\n")
                .unwrap()
                .split_once("\n---\n")
                .unwrap()
                .0;
            assert_eq!(
                header.strip_prefix("description: ").unwrap(),
                item["description"]
            );
            "reference"
        };
        assert_eq!(item["kind"], kind);
        // A skill may explain path lookup or cite another file, but must
        // already contain its own procedure.
        for args in expected.split("due skills show ").skip(1) {
            let route = args
                .split(|c: char| !(c.is_ascii_alphanumeric() || "-_/.".contains(c)))
                .next()
                .unwrap();
            assert!(
                due_skills::find(route).is_none_or(|file| file.path() != path),
                "{path} directs the reader back to itself"
            );
        }
        for route in [name, &path, path.strip_suffix(".md").unwrap()] {
            let output = standalone.run(&["skills", "show", route]);
            success(&output);
            assert_eq!(output.stdout, expected.as_bytes(), "{route}");
        }
        let output = standalone.run(&["skills", "--output", "json", "show", name]);
        let value = envelope(&output, 0);
        assert_eq!(value["skill"]["name"], name);
        assert_eq!(value["skill"]["content"], expected);
        assert_eq!(value["skill"]["description"], item["description"]);
    }
    for (available, name, path) in [
        (cfg!(feature = "rpc"), "rpc", "setup/references/rpc.md"),
        (cfg!(feature = "pilot"), "pilot", "pilot/SKILL.md"),
        (cfg!(feature = "recall"), "recall", "recall/SKILL.md"),
        (
            cfg!(feature = "mcp-stdio"),
            "mcp",
            "setup/references/mcp.md",
        ),
        (
            cfg!(all(unix, feature = "mcp-stdio")),
            "repl",
            "setup/references/repl.md",
        ),
    ] {
        if !available {
            for route in [name, path] {
                let output = standalone.run(&["skills", "show", route, "--output", "json"]);
                assert_eq!(envelope(&output, 2)["error"]["kind"], "invalid_input");
            }
        }
    }
    for (alias, name) in [("session", "sessions"), ("profiles", "requests")] {
        let output = standalone.run(&["skills", "show", alias]);
        success(&output);
        assert_eq!(
            output.stdout,
            standalone.run(&["skills", "show", name]).stdout
        );
    }
    let moved = standalone.run(&[
        "skills",
        "show",
        "delegate/references/profiles.md",
        "--output",
        "json",
    ]);
    assert_eq!(envelope(&moved, 2)["error"]["kind"], "invalid_input");
    standalone.assert_no_files_written();
}

#[test]
fn unknown_skill_uses_output_specific_error_contract() {
    let standalone = Standalone::new();
    let output = standalone.run(&["skills", "show", "missing-skill"]);
    assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
    assert!(output.stdout.is_empty(), "{}", describe(&output));
    assert!(!output.stderr.is_empty(), "{}", describe(&output));

    let output = standalone.run(&["skills", "show", "missing-skill", "--output", "json"]);
    let value = envelope(&output, 2);
    assert_eq!(value["error"]["kind"], "invalid_input");
    assert!(
        !value["error"]["message"]
            .as_str()
            .unwrap()
            .trim()
            .is_empty()
    );
    assert!(value.get("skill").is_none());
    standalone.assert_no_files_written();
}

#[test]
fn skills_reject_invalid_flags_subcommands_and_missing_names() {
    let standalone = Standalone::new();
    for args in [
        vec!["skills", "--unknown-option"],
        vec!["skills", "list", "--unknown-option"],
        vec!["skills", "show", "run", "--unknown-option"],
        vec!["skills", "show"],
        vec!["skills", "unknown-command"],
        vec!["skills", "--output", "unsupported"],
    ] {
        let output = standalone.run(&args);
        assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
        assert!(output.stdout.is_empty(), "{}", describe(&output));
        assert!(!output.stderr.is_empty(), "{}", describe(&output));
    }
    standalone.assert_no_files_written();
}

#[test]
fn help_exposes_run_and_skills_routes_without_a_provider() {
    let standalone = Standalone::new();
    for (args, discoverable) in [
        (vec!["--help"], vec!["run", "skills"]),
        (vec!["skills", "--help"], vec!["list", "show", "--output"]),
        (vec!["skills", "show", "--help"], vec!["show", "--output"]),
        (
            vec!["run", "--help"],
            vec!["--provider", "--schema", "--trace"],
        ),
    ] {
        let output = standalone.run(&args);
        success(&output);
        let help = String::from_utf8(output.stdout).unwrap();
        if args == ["--help"] {
            for (name, available) in [
                ("mcp", cfg!(feature = "mcp-stdio")),
                ("pilot", cfg!(feature = "pilot")),
                ("recall", cfg!(feature = "recall")),
                ("repl", cfg!(all(unix, feature = "mcp-stdio"))),
            ] {
                assert_eq!(help.contains(&format!("due skills show {name}")), available);
            }
        }
        for command in discoverable {
            assert!(
                help.contains(command),
                "help did not expose {command}: {help}"
            );
        }
    }
    standalone.assert_no_files_written();
}

#[cfg(not(feature = "recall"))]
#[test]
fn recall_is_absent_without_the_feature() {
    let standalone = Standalone::new();
    let help = standalone.run(&["--help"]);
    success(&help);
    assert!(!String::from_utf8(help.stdout).unwrap().contains("recall"));

    let out = standalone.run(&["recall", "list"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("unrecognized subcommand 'recall'")
    );
    standalone.assert_no_files_written();
}

#[test]
fn standalone_profile_guide_matches_the_workspace_example() {
    let standalone = Standalone::new();
    let output = standalone.run(&["skills", "show", "requests"]);
    success(&output);
    let guide = String::from_utf8(output.stdout).unwrap();
    let embedded: Value = guide
        .split("```json\n")
        .skip(1)
        .filter_map(|block| block.split_once("\n```").map(|(json, _)| json))
        .filter_map(|json| serde_json::from_str::<Value>(json).ok())
        .find(|value| value["provider"] == "codex" && value["native_args"].is_array())
        .expect("profile guide must ship the full workspace profile");
    let example: Value = serde_json::from_slice(
        &fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../examples/codex-workspace-profile.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(embedded, example);
    standalone.assert_no_files_written();
}

#[cfg(not(feature = "pilot"))]
#[test]
fn pilot_command_and_guide_are_absent_without_the_feature() {
    let standalone = Standalone::new();
    for args in [&["pilot", "--help"][..], &["skills", "show", "pilot"]] {
        let output = standalone.run(args);
        assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("pilot"));
    }
}

#[cfg(not(all(unix, feature = "mcp-stdio")))]
#[test]
fn repl_requires_unix_and_mcp_stdio() {
    let standalone = Standalone::new();
    for flag in ["-h", "--help"] {
        let output = standalone.run(&[flag]);
        success(&output);
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(!help.contains("repl"), "{help}");
    }
    let output = standalone.run(&["repl", "--help"]);
    assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand 'repl'"));
    let guide = envelope(
        &standalone.run(&["skills", "show", "repl", "--output", "json"]),
        2,
    );
    assert_eq!(guide["error"]["kind"], "invalid_input");

    let output = standalone.run(&["skills", "list", "--output", "json"]);
    success(&output);
    let catalog = envelope(&output, 0);
    let catalog = catalog["skills"].as_array().unwrap();
    assert!(catalog.iter().all(|skill| skill["name"] != "repl"));
    let output = standalone.run(&["skills", "show", "overview"]);
    success(&output);
    let overview = String::from_utf8(output.stdout).unwrap();
    let repl_rows: Vec<_> = overview
        .lines()
        .filter(|line| line.contains("`due repl`"))
        .collect();
    assert!(!repl_rows.is_empty());
    assert!(
        repl_rows
            .iter()
            .all(|row| row.contains("on Unix if this build includes `mcp-stdio`"))
    );
    standalone.assert_no_files_written();
}
