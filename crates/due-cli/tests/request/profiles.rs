use super::*;

fn profile_command(fixture: &Fixture) -> Command {
    let mut command = profile_catalog_command(fixture);
    command.args(["--binary", "bin/fake-provider"]);
    command
}

fn profile_catalog_command(fixture: &Fixture) -> Command {
    let root = fixture.root.path();
    let mut command = fixture.run_command("success");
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
            &format!("--profile={name}"),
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
    let sources = ["DUE_PROFILES_DIR", "XDG_CONFIG_HOME", "HOME"];
    for (index, key) in sources.into_iter().enumerate() {
        for value in ["relative", ""] {
            for args in [&["--profile", "review"][..], &["--list-profiles"][..]] {
                let mut command = profile_catalog_command(&fixture);
                for earlier in &sources[..index] {
                    command.env_remove(earlier);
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
fn nonexistent_override_directory_does_not_fall_back_to_xdg() {
    let fixture = Fixture::new("codex");
    let root = fixture.root.path();
    write_profile(
        &root.join("config/due/profiles"),
        "review",
        json!({"schema_version": 1, "provider": "codex", "prompt": "Review"}),
    );

    let output = run(profile_command(&fixture).args([
        "--profile",
        "review",
        "--dry-run",
        "--output",
        "json",
    ]));
    let error = profile_error(&output);
    assert!(error.contains(&root.join("profiles/review.json").display().to_string()));
    assert!(error.contains("available profiles: none"));
    assert!(!root.join("profiles").exists());
    assert!(!fixture.was_spawned());
}

#[test]
fn missing_directory_configuration_suggests_due_profiles_dir() {
    let fixture = Fixture::new("codex");
    for args in [&["--profile", "review"][..], &["--list-profiles"][..]] {
        let output = run(profile_catalog_command(&fixture)
            .env_remove("DUE_PROFILES_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .args(args)
            .args(["--output", "json"]));
        assert!(profile_error(&output).contains("set DUE_PROFILES_DIR"));
    }
    assert!(!fixture.was_spawned());
}

#[test]
fn profile_lookup_rejects_special_files_and_follows_regular_symlinks() {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };

    let fixture = Fixture::new("codex");
    let dir = fixture.root.path().join("profiles");
    write_profile(
        &dir,
        "review",
        json!({"schema_version": 1, "provider": "codex", "prompt": "Review"}),
    );
    let fifo = dir.join("pipe.json");
    let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    fs::create_dir(dir.join("directory.json")).unwrap();
    symlink("pipe.json", dir.join("pipe-link.json")).unwrap();
    symlink("review.json", dir.join("review-link.json")).unwrap();

    for name in ["pipe", "directory", "pipe-link"] {
        let output = run(profile_command(&fixture).args(["--profile", name, "--output", "json"]));
        let error = profile_error(&output);
        assert!(error.contains("regular file"));
        assert!(error.contains(&dir.join(format!("{name}.json")).display().to_string()));
    }
    let output = run(profile_command(&fixture).args([
        "--profile",
        "review-link",
        "--dry-run",
        "--output",
        "json",
    ]));
    assert_eq!(
        result(&output, 0, "planned")["invocation"]["profile"],
        "review-link"
    );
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
fn profile_missing_value_is_a_usage_error() {
    let fixture = Fixture::new("codex");
    let output =
        run(profile_command(&fixture).args(["--output", "json", "--profile", "--dry-run"]));
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("a value is required") && stderr.contains("--profile"));
    assert!(!fixture.was_spawned());
}

#[test]
fn list_profiles_conflicts_with_execution_options() {
    let fixture = Fixture::new("codex");
    for args in [
        &["--prompt", "Review"][..],
        &["--", "--native-option"],
        &["--no-instructions"],
    ] {
        let output = run(profile_catalog_command(&fixture)
            .args(["--list-profiles", "--output", "json"])
            .args(args));
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("cannot be used with") && stderr.contains("--list-profiles"));
    }
    assert!(!fixture.was_spawned());
}

#[test]
fn list_profiles_reports_directory_and_sorted_names_in_both_output_modes() {
    let fixture = Fixture::new("codex");
    let dir = fixture.root.path().join("profiles");
    let listing = |names: &[&str]| {
        let output = run(profile_catalog_command(&fixture).arg("--list-profiles"));
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), dir.to_str());
        assert_eq!(lines.collect::<Vec<_>>(), names);
        let output =
            run(profile_catalog_command(&fixture).args(["--list-profiles", "--output", "json"]));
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
        "instructions": "Private instructions: café",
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
    let instructions = request["instructions"].as_str().unwrap();
    let bytes = instructions.len();
    let combined_bytes = bytes + 2 + "New prompt".len();
    assert_eq!(actual["invocation"]["stdin_bytes"], combined_bytes);
    assert_eq!(actual["invocation"]["instructions_bytes"], bytes);
    assert!(!String::from_utf8_lossy(&output.stdout).contains(instructions));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(instructions));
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
    let ready = records.next().unwrap();
    assert_eq!(ready["event"], "prompt_ready");
    assert_eq!(ready["prompt_bytes"], combined_bytes);
    assert_eq!(ready["instructions_bytes"], bytes);
    assert!(!trace.contains(instructions));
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

    let output = run(profile_command(&fixture).args([
        "--profile",
        "review",
        "--no-instructions",
        "--dry-run",
        "--output",
        "json",
    ]));
    let cleared = result(&output, 0, "planned");
    assert_eq!(cleared["invocation"]["stdin_bytes"], "default prompt".len());
    assert!(cleared["invocation"].get("instructions_bytes").is_none());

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
        json!({
            "schema_version": 1, "provider": "codex", "prompt": "Review",
            "model": "fixture-model", "instructions": "Use the local docs."
        }),
    );
    let output = run(profile_command(&fixture).args(["--profile", "review", "--output", "json"]));
    let settled = result(&output, 0, "succeeded");
    assert_eq!(settled["provenance"]["requested"]["model"], "fixture-model");
    assert!(settled.get("invocation").is_none());
    assert!(settled.get("profile").is_none());
    assert_eq!(fixture.capture("stdin"), b"Use the local docs.\n\nReview");
}
