// Compile the same command factory as the executable so the tests can walk
// feature-gated and hidden commands while exercising the actual binary.
// This also runs the binary's in-source unit tests in this test target.
include!("../src/main.rs");

mod help_layout {
    use std::{
        collections::BTreeSet,
        ffi::OsString,
        fs::{self, File},
        path::Path,
        process::{Command, Output, Stdio},
    };

    use clap::{ArgMatches, error::ErrorKind};

    use crate::{cli, help};

    const TOPICS: &[&str] = &[
        "ACCESS",
        "CONTRACTS",
        "DRIVING A SESSION",
        "ERRORS AND PARAMETERS",
        "FIND A SESSION",
        "FOLLOWING",
        "FORWARDED ARGUMENTS",
        "GUIDES",
        "HISTORY",
        "HOLDERS",
        "INDEX",
        "LAUNCH",
        "LIMITS",
        "OPTIONAL INTEGRATIONS",
        "OPERATIONS",
        "PLANNING AND NATIVE OPTIONS",
        "PREVIEW AND RECOVERY",
        "PROFILES AND RESUME",
        "PROGRESS AND DEADLINES",
        "PROMPT EDITING",
        "READ A SAVED RUN",
        "READ HISTORY AND LIVE TURNS",
        "READ-ONLY",
        "READING SESSIONS",
        "RECALL",
        "SCOPE",
        "SEARCH AND FILTERS",
        "SELECTION",
        "STATUS FIELDS",
        "STREAMING AND LIFETIME",
        "STRUCTURED ANSWERS",
        "UNKNOWN SOURCE METADATA",
        "WAITING",
        "WHAT IT REPORTS",
        "WHAT REMOVAL DOES",
        "WHAT SETUP DOES",
        "WHAT STATUS REPORTS",
        "WORKERS",
        "WORKFLOWS",
    ];

    fn due(scratch: &Path, args: &[&str], stdin: Stdio) -> Output {
        Command::new(env!("CARGO_BIN_EXE_due"))
            .args(args)
            .current_dir(scratch)
            .env_clear()
            .env("PATH", scratch.join("bin"))
            .env("HOME", scratch)
            .env("XDG_CONFIG_HOME", scratch.join("config"))
            .env("DUE_PROFILES_DIR", scratch.join("profiles"))
            .env("USERPROFILE", scratch)
            .env("TMPDIR", scratch)
            .env("TMP", scratch)
            .env("TEMP", scratch)
            .env("PILOT_STATE_DIR", scratch.join("pilot"))
            .env("TMUX_TMPDIR", scratch.join("tmux"))
            .stdin(stdin)
            .output()
            .unwrap()
    }

    fn stdout(output: Output, args: &[&str]) -> String {
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{args:?}: {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn walk<'a>(
        command: &'a clap::Command,
        path: &mut Vec<&'a str>,
        visit: &mut impl FnMut(&clap::Command, &[&str]),
    ) {
        visit(command, path);
        for subcommand in command.get_subcommands() {
            path.push(subcommand.get_name());
            walk(subcommand, path, visit);
            path.pop();
        }
    }

    #[test]
    fn short_and_long_help_are_distinct_offline_views() {
        let scratch = tempfile::tempdir().unwrap();
        let mut tree = cli::command();
        tree.build();
        walk(&tree, &mut Vec::new(), &mut |command, path| {
            let invoke = |flag| {
                let mut args = path.to_vec();
                args.push(flag);
                stdout(due(scratch.path(), &args, Stdio::null()), &args)
            };
            let short = invoke("-h");
            let long = invoke("--help");
            assert!(
                long.len() > short.len(),
                "{path:?}: long help adds no detail"
            );
            assert_ne!(short, long, "{path:?}: identical help");
            assert!(short.lines().count() <= 60, "{path:?}: {short}");
            assert_eq!(short.lines().last(), Some(help::SHORT), "{path:?}");
            for (flag, description) in [
                ("-h", "Print help (use --help for more detail)"),
                ("--help", "Print detailed help with examples"),
            ] {
                assert!(
                    short.lines().any(|line| {
                        line.trim_start().strip_prefix(flag).is_some_and(|rest| {
                            rest.starts_with(' ') && rest.trim_start() == description
                        })
                    }),
                    "{path:?}: expected a separate {flag} option with {description:?}\n{short}",
                );
            }
            for line in short.lines() {
                assert!(
                    !line.starts_with("        "),
                    "{path:?}: wrapped short help: {line}"
                );
            }

            let appendix = command.get_after_long_help().unwrap().to_string();
            assert!(long.trim_end().ends_with(&appendix), "{path:?}: {long}");
            let mut previous = 0;
            let mut seen = BTreeSet::new();
            let mut last_heading = None;
            for line in appendix
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with(' '))
            {
                let heading = line.strip_suffix(':').expect("expected a section heading");
                let rank = match heading {
                    "GETTING STARTED" => 0,
                    "EXAMPLES" => 1,
                    "ENVIRONMENT VARIABLES" => 3,
                    "FILES" => 4,
                    "OUTPUT AND EXIT CODES" => 5,
                    "LEARN MORE" => 6,
                    topic if TOPICS.contains(&topic) => 2,
                    _ => panic!("{path:?}: unknown section {heading:?}"),
                };
                assert!(rank >= previous, "{path:?}: {heading} is out of order");
                assert!(seen.insert(heading), "{path:?}: repeated heading {heading}");
                previous = rank;
                last_heading = Some(heading);
            }
            assert_eq!(last_heading, Some("LEARN MORE"), "{path:?}");
            assert!(appendix.ends_with(
                "  https://joshrotenberg.com/due/\n  https://github.com/joshrotenberg/due"
            ));
            let width = if path.first() == Some(&"recall") {
                78
            } else {
                80
            };
            for line in short.lines().chain(long.lines()) {
                assert!(line.trim_end().chars().count() <= width, "{path:?}: {line}");
                assert!(!line.contains('\u{2014}'), "{path:?}: {line}");
            }
            let mut via_help = vec!["help"];
            via_help.extend(path);
            assert_eq!(
                stdout(due(scratch.path(), &via_help, Stdio::null()), &via_help),
                long,
                "{path:?}: help route",
            );
            if path.is_empty() {
                assert!(long.ends_with(concat!(
                    "  due ",
                    env!("CARGO_PKG_VERSION"),
                    "\n",
                    "  https://joshrotenberg.com/due/\n",
                    "  https://github.com/joshrotenberg/due\n",
                )));
            }
        });
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
    }

    fn dry_run(
        command: &clap::Command,
        matches: &ArgMatches,
        depth: usize,
    ) -> Option<(usize, bool)> {
        if let Some((name, submatches)) = matches.subcommand() {
            return dry_run(
                command.find_subcommand(name).unwrap(),
                submatches,
                depth + 1,
            );
        }
        let arg = command
            .get_arguments()
            .find(|arg| arg.get_long() == Some("dry-run"))?;
        let offline = matches.get_flag(arg.get_id().as_str())
            || (command.get_name() == "run" && matches.get_flag("list_profiles"));
        Some((depth, offline))
    }

    fn planned_example(scratch: &Path, args: &[&str]) {
        let bin = scratch.join("bin");
        fs::create_dir(&bin).unwrap();
        for name in ["claude", "codex", "mcp-repl"] {
            let executable = bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::write(&executable, "#!/bin/sh\n: > unexpected-launch\nexit 97\n").unwrap();
                fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            }
            #[cfg(not(unix))]
            fs::copy(env!("CARGO_BIN_EXE_due"), executable).unwrap();
        }
        fs::write(
            scratch.join("worker.json"),
            r#"{"schema_version":1,"provider":"claude"}"#,
        )
        .unwrap();
        fs::create_dir(scratch.join("profiles")).unwrap();
        fs::copy(
            scratch.join("worker.json"),
            scratch.join("profiles/review.json"),
        )
        .unwrap();
        fs::write(scratch.join("answer.json"), r#"{"type":"object"}"#).unwrap();
        let prompt = scratch.join("prompt.txt");
        fs::write(&prompt, "Review the parser.\n").unwrap();
        let result = due(scratch, args, File::open(prompt).unwrap().into());
        assert!(
            result.status.success() && !result.stdout.is_empty(),
            "{args:?}: {:?}: {}\n{}",
            result.status.code(),
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr),
        );
        assert!(!scratch.join("unexpected-launch").exists(), "{args:?}");
    }

    fn check_example(
        tree: &clap::Command,
        path: &[&str],
        example: &str,
        guides: &BTreeSet<&str>,
        preview: bool,
    ) {
        let tokens = shlex::split(example).unwrap_or_else(|| panic!("{path:?}: {example}"));
        let input: Vec<_> = tokens.iter().map(OsString::from).collect();
        if let Err(error) = cli::try_parse_from(&input) {
            assert_eq!(
                error.kind(),
                ErrorKind::DisplayHelp,
                "{path:?}: {example}\n{error}"
            );
            return;
        }
        if let [_, skills, show, name, ..] = tokens.as_slice()
            && skills == "skills"
            && show == "show"
        {
            assert!(
                guides.contains(name.as_str()),
                "{path:?}: unknown guide {name:?}"
            );
        }
        if preview {
            let matches = tree.clone().try_get_matches_from(&tokens).unwrap();
            if let Some((depth, already_enabled)) = dry_run(tree, &matches, 0) {
                let mut args: Vec<_> = tokens[1..].iter().map(String::as_str).collect();
                if !already_enabled {
                    args.insert(depth, "--dry-run");
                }
                let scratch = tempfile::tempdir().unwrap();
                planned_example(scratch.path(), &args);
            }
        }
    }

    #[test]
    fn documented_examples_parse_and_supported_previews_run_offline() {
        let scratch = tempfile::tempdir().unwrap();
        let args = ["skills", "list", "--all", "--output", "json"];
        let catalog = stdout(due(scratch.path(), &args, Stdio::null()), &args);
        let catalog: serde_json::Value = serde_json::from_str(&catalog).unwrap();
        let guides = catalog["skills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|skill| skill["name"].as_str().unwrap())
            .chain(["session"])
            .collect();

        let mut tree = cli::command();
        tree.build();
        let mut pipeline_examples = 0;
        let mut inline_examples = 0;
        walk(&tree, &mut Vec::new(), &mut |command, path| {
            let appendix = command.get_after_long_help().unwrap().to_string();
            let (_, examples) = appendix
                .split_once("EXAMPLES:\n")
                .unwrap_or_else(|| panic!("{path:?}: missing EXAMPLES section"));
            let mut checked = 0;
            for line in examples
                .lines()
                .take_while(|line| line.starts_with(' ') || line.is_empty())
                .map(str::trim)
            {
                if line.starts_with("due ") {
                    check_example(&tree, path, line, &guides, true);
                } else if let Some((_, example)) = line.rsplit_once(" | ")
                    && example.starts_with("due ")
                {
                    check_example(&tree, path, example, &guides, true);
                    pipeline_examples += 1;
                } else {
                    continue;
                }
                checked += 1;
            }
            assert!(checked > 0, "{path:?}: no invocations under EXAMPLES");

            let (_, learn_more) = appendix.split_once("LEARN MORE:\n").unwrap();
            let mut guide_routes = 0;
            for guide in learn_more
                .lines()
                .map(str::trim_start)
                .filter(|line| line.starts_with("due skills show "))
            {
                check_example(&tree, path, guide, &guides, false);
                guide_routes += 1;
            }
            assert!(guide_routes > 0, "{path:?}: no guide under LEARN MORE");

            let option_help = command
                .get_arguments()
                .filter_map(clap::Arg::get_long_help)
                .map(ToString::to_string);
            for source in std::iter::once(appendix).chain(option_help) {
                for example in source
                    .split('`')
                    .skip(1)
                    .step_by(2)
                    .filter(|example| example.starts_with("due "))
                {
                    check_example(&tree, path, example, &guides, false);
                    inline_examples += 1;
                }
            }
        });
        assert!(pipeline_examples > 0, "no pipeline invocations checked");
        assert!(inline_examples > 0, "no inline invocations checked");
    }
}
