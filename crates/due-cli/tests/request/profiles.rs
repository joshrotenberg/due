use super::*;

fn profile_command(fixture: &Fixture) -> Command {
    let root = fixture.root.path();
    let mut command = fixture.command("success");
    command
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("DUE_PROFILES_DIR", root.join("profiles"));
    command
}

fn write_profile(dir: &std::path::Path, name: &str, value: Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(format!("{name}.json")), value.to_string()).unwrap();
}

#[test]
fn profile_directory_precedence_selects_one_directory() {
    let fixture = Fixture::new("codex");
    let root = fixture.root.path();
    let sources = [
        ("override", "profiles"),
        ("xdg", "config/due/profiles"),
        ("home", "home/.config/due/profiles"),
    ];
    for (model, dir) in sources {
        write_profile(
            &root.join(dir),
            "Review_1-fast",
            json!({"schema_version": 1, "provider": "codex", "prompt": "Review", "model": model}),
        );
    }
    write_profile(
        &root.join(sources[1].1),
        "xdg-only",
        json!({"schema_version": 1, "provider": "codex", "prompt": "Review"}),
    );

    let mut command = profile_command(&fixture);
    command.args([
        "--profile",
        "Review_1-fast",
        "--dry-run",
        "--output",
        "json",
    ]);
    for ((model, _), remove) in
        sources
            .into_iter()
            .zip(["DUE_PROFILES_DIR", "XDG_CONFIG_HOME", "HOME"])
    {
        let plan = result(&run(&mut command), 0, "planned");
        assert_eq!(plan["provenance"]["requested"]["model"], model);
        assert_eq!(plan["invocation"]["profile"], "Review_1-fast");
        command.env_remove(remove);
    }

    let output = run(profile_command(&fixture).args(["--profile", "xdg-only", "--output", "json"]));
    let error = profile_error(&output);
    assert!(error.contains(&root.join("profiles/xdg-only.json").display().to_string()));
    assert!(!fixture.was_spawned());
}

fn profile_error(output: &Output) -> String {
    let rejected = result(output, 2, "failed");
    assert_eq!(rejected["error"]["kind"], "invalid_input");
    rejected["error"]["message"].as_str().unwrap().to_owned()
}

#[test]
fn profile_rejects_invalid_names_and_accepts_length_boundaries() {
    let fixture = Fixture::new("codex");
    for name in ["../x", "a/b", "", &"a".repeat(65), "café", "name.json"] {
        let output = run(profile_command(&fixture).args(["--profile", name, "--output", "json"]));
        assert!(profile_error(&output).contains("1 to 64 ASCII"));
    }
    for name in ["a", &"a".repeat(64), "-review"] {
        write_profile(
            &fixture.root.path().join("profiles"),
            name,
            json!({"schema_version": 1, "provider": "codex", "prompt": "Review"}),
        );
        let output = run(profile_command(&fixture).args([
            "--profile",
            name,
            "--dry-run",
            "--output",
            "json",
        ]));
        assert_eq!(result(&output, 0, "planned")["invocation"]["profile"], name);
    }
    assert!(!fixture.was_spawned());
}

#[test]
fn profile_rejects_relative_or_empty_configured_directory() {
    let fixture = Fixture::new("codex");
    for key in ["DUE_PROFILES_DIR", "XDG_CONFIG_HOME"] {
        for value in ["relative", ""] {
            for args in [&["--profile", "review"][..], &["--list-profiles"][..]] {
                let mut command = profile_command(&fixture);
                if key == "XDG_CONFIG_HOME" {
                    command.env_remove("DUE_PROFILES_DIR");
                }
                let output = run(command
                    .env(key, value)
                    .args(args)
                    .args(["--output", "json"]));
                assert!(profile_error(&output).contains(&format!("{key} must be absolute")));
            }
        }
    }
    assert!(!fixture.was_spawned());
}

#[test]
fn missing_profile_lists_up_to_twenty_names() {
    let fixture = Fixture::new("codex");
    let dir = fixture.root.path().join("profiles");
    for n in (0..22).rev() {
        write_profile(&dir, &format!("tier-{n:02}"), json!({"schema_version": 1}));
    }
    let output = run(profile_command(&fixture).args(["--profile", "missing", "--output", "json"]));
    let error = profile_error(&output);
    assert!(error.contains(&dir.join("missing.json").display().to_string()));
    let (_, names) = error.split_once("available profiles: ").unwrap();
    let expected = (0..20).map(|n| format!("tier-{n:02}")).collect::<Vec<_>>();
    assert_eq!(names.split(", ").collect::<Vec<_>>(), expected);
    assert!(!fixture.was_spawned());
}

#[test]
fn profile_and_request_conflict_at_argument_parsing() {
    let fixture = Fixture::new("codex");
    let output = run(profile_command(&fixture).args([
        "--profile",
        "review",
        "--request",
        "worker.json",
        "--output",
        "json",
    ]));
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--profile") && stderr.contains("--request"));
    assert!(!fixture.was_spawned());
}

#[test]
fn list_profiles_reports_directory_and_sorted_names_in_both_output_modes() {
    let fixture = Fixture::new("codex");
    let dir = fixture.root.path().join("profiles");
    let listing = |names: &[&str]| {
        let output = run(profile_command(&fixture).arg("--list-profiles"));
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), dir.to_str());
        assert_eq!(lines.collect::<Vec<_>>(), names);
        let output = run(profile_command(&fixture).args(["--list-profiles", "--output", "json"]));
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({"dir": dir, "profiles": names})
        );
    };

    listing(&[]);
    assert!(!dir.exists());
    fs::create_dir(&dir).unwrap();
    listing(&[]);
    write_profile(&dir, "review", json!({"schema_version": 1}));
    write_profile(&dir, "Plan_1", json!({"schema_version": 1}));
    write_profile(&dir, "bad.name", json!({"schema_version": 1}));
    fs::write(dir.join("notes.txt"), "").unwrap();
    fs::create_dir(dir.join("directory.json")).unwrap();
    listing(&["Plan_1", "review"]);
    assert!(!fixture.was_spawned());
}

#[test]
fn profile_shares_request_paths_overrides_and_validation() {
    let fixture = Fixture::new("claude");
    let root = fixture.root.path();
    let schema = r#"{"type":"object","additionalProperties":false}"#;
    fs::write(root.join("answer.json"), schema).unwrap();
    let dir = root.join("profiles");
    let request = json!({
        "schema_version": 1, "provider": "claude", "prompt": "default prompt",
        "model": "default-model", "effort": "low", "cwd": "project", "schema": "answer.json"
    });
    write_profile(&dir, "review", request.clone());
    let preview = [
        "--model",
        "override",
        "-p",
        "New prompt",
        "--dry-run",
        "--output",
        "json",
    ];
    let trace_path = root.join("run.jsonl");
    let output = run(profile_command(&fixture)
        .args(["--profile", "review", "--trace-file"])
        .arg(&trace_path)
        .args(preview));
    let mut actual = stable_result(result(&output, 0, "planned"));
    assert_eq!(actual["invocation"]["profile"], "review");
    assert_eq!(
        actual["invocation"]["cwd"],
        json!(root.join("project").canonicalize().unwrap())
    );
    assert_eq!(actual["invocation"]["stdin_bytes"], "New prompt".len());
    assert_eq!(actual["provenance"]["requested"]["model"], "override");
    assert_eq!(actual["provenance"]["requested"]["effort"], "low");
    assert!(
        actual["invocation"]["args"]
            .as_array()
            .unwrap()
            .contains(&json!(schema))
    );
    let trace = fs::read_to_string(trace_path).unwrap();
    let mut records = trace
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let start = records.next().unwrap();
    assert_eq!(start["event"], "run_started");
    assert_eq!(start["profile"], "review");
    assert!(records.all(|record| record.get("profile").is_none()));

    for key in ["run_id", "trace"] {
        actual.as_object_mut().unwrap().remove(key);
    }
    actual["invocation"]
        .as_object_mut()
        .unwrap()
        .remove("profile");
    let output = run(profile_command(&fixture)
        .arg("--request")
        .arg(fixture.request(&request))
        .arg("--trace-file")
        .arg(root.join("request.jsonl"))
        .args(preview));
    let mut expected = stable_result(result(&output, 0, "planned"));
    for key in ["run_id", "trace"] {
        expected.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(actual, expected);

    let output = run(profile_command(&fixture).args(["--profile", "review", "--dry-run"]));
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .any(|line| line == "profile: review")
    );
    assert!(!fixture.was_spawned());

    write_profile(
        &dir,
        "review",
        json!({"schema_version": 1, "unexpected": true}),
    );
    let output = run(profile_command(&fixture).args(["--profile", "review", "--output", "json"]));
    assert!(profile_error(&output).contains("unknown field"));
    assert!(!fixture.was_spawned());
}

#[test]
fn profile_name_is_omitted_from_execution_result() {
    let fixture = Fixture::new("codex");
    write_profile(
        &fixture.root.path().join("profiles"),
        "review",
        json!({"schema_version": 1, "provider": "codex", "prompt": "Review", "model": "fixture-model"}),
    );
    let output = run(profile_command(&fixture).args(["--profile", "review", "--output", "json"]));
    let settled = result(&output, 0, "succeeded");
    assert_eq!(settled["provenance"]["requested"]["model"], "fixture-model");
    assert!(settled.get("invocation").is_none());
    assert!(settled.get("profile").is_none());
    assert!(fixture.was_spawned());
}
