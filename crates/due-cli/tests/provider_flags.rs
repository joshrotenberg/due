//! Compare planned provider options with the corresponding native help.
#![cfg(unix)]

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::Value;

fn matrix() -> impl Iterator<Item = Vec<&'static str>> {
    let access: &[&[&str]] = &[
        &[],
        &["--access", "read"],
        &["--access", "edit"],
        &["--access", "read", "--net"],
        &["--access", "edit", "--net"],
    ];
    let runs: &[&[&str]] = &[
        &[],
        &["--ephemeral"],
        &[
            "--resume",
            "00000000-0000-4000-8000-000000000000",
            "--no-resume-check",
        ],
    ];
    access.iter().flat_map(|access| {
        runs.iter().map(move |run| {
            [
                &[
                    "--model",
                    "flag-check",
                    "--effort",
                    "high",
                    "--schema",
                    "schema.json",
                ][..],
                access,
                run,
            ]
            .concat()
        })
    })
}

fn long_option(arg: &str) -> Option<&str> {
    let name = arg.split('=').next()?;
    name.strip_prefix("--")
        .filter(|suffix| !suffix.is_empty())?;
    Some(name)
}

fn help_command(provider: &str, args: &[String]) -> &'static [&'static str] {
    if provider == "claude" {
        &[]
    } else if args.first().is_some_and(|arg| arg == "exec")
        && args.get(1).is_some_and(|arg| arg == "resume")
    {
        &["exec", "resume"]
    } else {
        &["exec"]
    }
}

fn advertised_options(help: &str) -> BTreeSet<String> {
    // Option rows start with a flag. A gap separates the synopsis from its description.
    help.lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('-'))
        .filter_map(|line| line.split("  ").next())
        .flat_map(|synopsis| synopsis.split(|ch: char| ch.is_ascii_whitespace() || ch == ','))
        .filter_map(long_option)
        .map(str::to_owned)
        .collect()
}

fn provider_command(binary: &Path, root: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("HOME", root)
        .env("TMPDIR", root)
        .current_dir(root);
    command
}

fn lookup_help(
    binary: &Path,
    root: &Path,
    subcommand: &[&str],
    label: &str,
) -> Result<BTreeSet<String>, String> {
    let help = command_output(
        provider_command(binary, root)
            .args(subcommand)
            .arg("--help"),
        label,
    )?;
    Ok(advertised_options(&help))
}

fn command_output(command: &mut Command, label: &str) -> Result<String, String> {
    let output = command.output().map_err(|err| format!("{label}: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "{label} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|err| format!("{label}: {err}"))
}

fn planned_args(
    provider: &str,
    binary: &Path,
    root: &Path,
    case: &[&str],
) -> Result<Vec<String>, String> {
    // Use an empty PATH so Claude's optional Git discovery stays out of this check.
    let label = format!("due run --dry-run --provider {provider} {}", case.join(" "));
    let output = command_output(
        Command::new(env!("CARGO_BIN_EXE_due"))
            .env_clear()
            .env("PATH", "")
            .env("HOME", root)
            .env("TMPDIR", root)
            .current_dir(root)
            .args([
                "run",
                "--dry-run",
                "--output",
                "json",
                "--provider",
                provider,
                "--binary",
            ])
            .arg(binary)
            .args(["--prompt", "Provider option check"])
            .args(case),
        &label,
    )?;
    let result: Value = serde_json::from_str(&output).map_err(|err| format!("{label}: {err}"))?;
    serde_json::from_value(result["invocation"]["args"].clone())
        .map_err(|err| format!("{label}: invalid invocation.args: {err}"))
}

/// Returns a summary of the checked options on success.
fn check_flags(provider: &str, binary: &Path) -> Result<String, String> {
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .map_err(|err| format!("create flag check directory: {err}"))?;
    let root = root.path();
    fs::write(root.join("schema.json"), r#"{"type":"object"}"#)
        .map_err(|err| format!("write flag check schema: {err}"))?;
    let version = command_output(
        provider_command(binary, root).arg("--version"),
        &format!("{provider} --version ({})", binary.display()),
    )?;
    let mut help_cache = BTreeMap::new();
    let mut missing = BTreeSet::new();
    let mut checked = BTreeSet::new();
    for case in matrix() {
        let args = planned_args(provider, binary, root, &case)?;
        let subcommand = help_command(provider, &args);
        let label = [provider]
            .into_iter()
            .chain(subcommand.iter().copied())
            .chain(["--help"])
            .collect::<Vec<_>>()
            .join(" ");
        let advertised = match help_cache.entry(subcommand) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(lookup_help(binary, root, subcommand, &label)?),
        };
        for option in args
            .iter()
            .take_while(|arg| *arg != "--")
            .filter_map(|arg| long_option(arg))
        {
            checked.insert(format!("{label} {option}"));
            if !advertised.contains(option) {
                missing.insert(format!(
                    "{label} ({}) does not list {option}",
                    version.trim()
                ));
            }
        }
    }
    if missing.is_empty() {
        Ok(format!(
            "{provider} ({}): {} planned options found in native help",
            version.trim(),
            checked.len()
        ))
    } else {
        Err(missing.into_iter().collect::<Vec<_>>().join("\n"))
    }
}

fn find_binary(provider: &str, override_var: &str) -> Option<PathBuf> {
    let requested = env::var_os(override_var).unwrap_or_else(|| provider.into());
    let executable = |path: &Path| {
        fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    let path = if requested.as_encoded_bytes().contains(&b'/') {
        let path = PathBuf::from(requested);
        executable(&path).then_some(path)?
    } else {
        env::split_paths(&env::var_os("PATH")?)
            .map(|dir| dir.join(&requested))
            .find(|path| executable(path))?
    };
    std::path::absolute(path).ok()
}

#[test]
#[ignore = "requires installed Claude Code and Codex binaries"]
fn installed_provider_flags() {
    let required = env::var("DUE_FLAGS_REQUIRE").as_deref() == Ok("1");
    let mut errors = Vec::new();
    for (provider, override_var) in [("claude", "DUE_FLAGS_CLAUDE"), ("codex", "DUE_FLAGS_CODEX")] {
        if let Some(binary) = find_binary(provider, override_var) {
            match check_flags(provider, &binary) {
                Ok(summary) => eprintln!("{summary}"),
                Err(err) => errors.push(err),
            }
        } else {
            let message =
                format!("{provider} executable not found (set {override_var} or check PATH)");
            if required {
                errors.push(message);
            } else {
                eprintln!("skipping {provider}: {message}");
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn fake_provider_flags() {
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let fixture = include_str!("fixtures/provider-flags.sh");
    let script = |name, contents: &str| {
        let path = root.path().join(name);
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    };
    for provider in ["claude", "codex"] {
        check_flags(provider, &script(provider, fixture)).unwrap();
    }

    // Keep this flag in exec help and leave a similarly named flag in resume help.
    let incomplete = fixture.replace(
        "  --output-schema=<FILE>\n",
        "  --output-schema-extra=<FILE>\n",
    );
    let error = check_flags("codex", &script("codex", &incomplete)).unwrap_err();
    assert_eq!(
        error,
        "codex exec resume --help (fake codex 1.0) does not list --output-schema"
    );
}
