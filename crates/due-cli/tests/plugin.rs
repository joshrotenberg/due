//! Plugin command tests use relocated binaries, empty environments and fake hosts.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

use serde_json::Value;
use tempfile::TempDir;

// A concurrent fork can inherit a writable executable descriptor until exec,
// making Linux reject another launch of that executable with ETXTBSY.
// Serialize fixture writes and spawn only; child execution remains concurrent.
static COPY_OR_SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());

trait FixtureCommandExt {
    fn capture(&mut self) -> std::io::Result<Output>;
    fn spawn_fixture(&mut self) -> std::io::Result<Child>;
}

impl FixtureCommandExt for Command {
    fn capture(&mut self) -> std::io::Result<Output> {
        self.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_fixture()?
            .wait_with_output()
    }

    fn spawn_fixture(&mut self) -> std::io::Result<Child> {
        let _guard = COPY_OR_SPAWN.lock().unwrap();
        self.spawn()
    }
}

struct Fixture {
    temp: TempDir,
    binary: PathBuf,
    host: PathBuf,
    codex_host: PathBuf,
    calls: PathBuf,
    install: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_binary_directory("")
    }

    fn with_binary_directory(directory: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join(directory);
        fs::create_dir_all(&bin).unwrap();
        let binary = bin.join(format!("due{}", std::env::consts::EXE_SUFFIX));
        {
            let _guard = COPY_OR_SPAWN.lock().unwrap();
            fs::copy(env!("CARGO_BIN_EXE_due"), &binary).unwrap();
        }
        let host = temp.path().join("native host ' ; $(literal).claude");
        let codex_host = temp.path().join("native host ' ; $(literal).codex");
        let calls = temp.path().join("calls");
        let install = temp.path().join("managed plugin ' ; $(literal)");
        for dir in ["cwd", "tmp", "home"] {
            fs::create_dir(temp.path().join(dir)).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = r#"#!/bin/sh
printf '%s\n' "$@" >> "$DUE_PLUGIN_CALLS"
printf -- '--step--\n' >> "$DUE_PLUGIN_CALLS"
if [ -n "${DUE_PLUGIN_FAIL:-}" ] && [ "$2" = "$DUE_PLUGIN_FAIL" ]; then printf 'synthetic setup failure\n' >&2; exit 7; fi
if [ -n "${DUE_PLUGIN_BLOCK:-}" ]; then
    printf 'native setup started'
    printf 'native setup awaiting completion' >&2
    printf '%s\n' "$$" > "$DUE_PLUGIN_PIDS"
    /bin/sleep 30 &
    printf '%s\n' "$!" >> "$DUE_PLUGIN_PIDS"
    : > "$DUE_PLUGIN_READY"
    wait
fi
case "$0" in
    *.codex) kind=codex; marker="$DUE_PLUGIN_MARKET_CODEX"; plugin="$DUE_PLUGIN_INSTALLED_CODEX" ;;
    *) kind=claude; marker="$DUE_PLUGIN_MARKET_CLAUDE"; plugin="$DUE_PLUGIN_INSTALLED_CLAUDE" ;;
esac
if [ "$2" = marketplace ]; then
    if [ "$3" = list ]; then
        if [ -n "${DUE_PLUGIN_BAD_LIST:-}" ]; then printf '{}\n'
        elif [ -f "$marker" ] || [ -n "${DUE_PLUGIN_CONFLICT:-}" ]; then
            root="$DUE_PLUGIN_ROOT_JSON"
            if [ -n "${DUE_PLUGIN_CONFLICT:-}" ]; then root='"/different/native/marketplace"'; fi
            if [ "$kind" = claude ]; then printf '[{"name":"due-local","source":"directory","path":%s}]\n' "$root"
            else printf '{"marketplaces":[{"name":"due-local","root":%s}]}\n' "$root"; fi
        elif [ "$kind" = claude ]; then printf '[]\n'; else printf '{"marketplaces":[]}\n'; fi
    elif [ "$3" = remove ]; then
        if [ ! -f "$marker" ]; then printf 'not registered\n' >&2; exit 9; fi
        /bin/rm "$marker"
        printf '{"native_removal":true}\n'
    else
        if [ -f "$marker" ]; then printf 'already registered\n' >&2; exit 9; fi
        : > "$marker"
        printf '{"native_setup":true}\n'
    fi
elif [ "$2" = list ]; then
    if [ -n "${DUE_PLUGIN_BAD_PLUGINS:-}" ]; then printf 'not json\n'
    elif [ "$kind" = claude ]; then
        if [ -f "$plugin" ]; then printf '[{"id":"due@due-local","version":"%s","scope":"user","enabled":true}]\n' "$DUE_PLUGIN_VERSION"; else printf '[]\n'; fi
    elif [ -f "$plugin" ]; then printf '{"installed":[{"pluginId":"due@due-local","version":"%s","installed":true,"enabled":false}],"available":[]}\n' "$DUE_PLUGIN_VERSION"
    else printf '{"installed":[],"available":[]}\n'; fi
elif [ "$2" = install ] || [ "$2" = add ]; then
    if [ "$kind" = claude ] && [ -f "$plugin" ]; then printf 'already installed\n' >&2; exit 9; fi
    : > "$plugin"
    printf '{"native_setup":true}\n'
elif [ "$2" = update ]; then
    [ -f "$plugin" ] || exit 9
    printf '{"updated":true}\n'
elif [ "$2" = uninstall ] || [ "$2" = remove ]; then
    if [ ! -f "$plugin" ]; then printf 'not installed\n' >&2; exit 9; fi
    /bin/rm "$plugin"
    printf '{"native_removal":true}\n'
else printf 'unexpected native command\n' >&2; exit 64
fi
"#;
            let _guard = COPY_OR_SPAWN.lock().unwrap();
            for path in [&host, &codex_host] {
                fs::write(path, script).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        Self {
            temp,
            binary,
            host,
            codex_host,
            calls,
            install,
        }
    }

    fn command(&self) -> Command {
        self.command_with(&self.host, &self.codex_host)
    }

    fn command_with(&self, claude: &Path, codex: &Path) -> Command {
        self.plugin_command("install", "json", claude, codex)
    }

    /// One `due plugin` subcommand against the fake hosts and temporary directory.
    fn plugin(&self, subcommand: &str) -> Command {
        self.plugin_command(subcommand, "json", &self.host, &self.codex_host)
    }

    fn plugin_command(
        &self,
        subcommand: &str,
        output: &str,
        claude: &Path,
        codex: &Path,
    ) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.current_dir(self.temp.path().join("cwd"))
            .env_clear()
            .env("PATH", "")
            .env("HOME", self.temp.path().join("home"))
            .env("TMPDIR", self.temp.path().join("tmp"))
            .env("DUE_PLUGIN_CALLS", &self.calls)
            .env(
                "DUE_PLUGIN_MARKET_CLAUDE",
                self.temp.path().join("market-claude"),
            )
            .env(
                "DUE_PLUGIN_MARKET_CODEX",
                self.temp.path().join("market-codex"),
            )
            .env(
                "DUE_PLUGIN_INSTALLED_CLAUDE",
                self.temp.path().join("installed-claude"),
            )
            .env(
                "DUE_PLUGIN_INSTALLED_CODEX",
                self.temp.path().join("installed-codex"),
            )
            .env("DUE_PLUGIN_VERSION", env!("CARGO_PKG_VERSION"))
            .env(
                "DUE_PLUGIN_ROOT_JSON",
                serde_json::to_string(&self.install).unwrap(),
            )
            .args(["plugin", subcommand, "--output", output, "--install-dir"])
            .arg(&self.install)
            .arg("--claude-bin")
            .arg(claude)
            .arg("--codex-bin")
            .arg(codex);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).capture().unwrap()
    }

    fn uninstall(&self, args: &[&str]) -> Output {
        self.plugin("uninstall").args(args).capture().unwrap()
    }

    fn status(&self, args: &[&str]) -> Output {
        self.plugin("status").args(args).capture().unwrap()
    }

    #[cfg(all(unix, feature = "recall"))]
    fn create_codex_home(&self) -> PathBuf {
        let home = self.temp.path().canonicalize().unwrap().join("home/.codex");
        fs::create_dir(&home).unwrap();
        home
    }

    /// Recorded native invocations, one argument list for each host process.
    fn calls(&self) -> Vec<Vec<String>> {
        let text = fs::read_to_string(&self.calls).unwrap_or_default();
        text.split("--step--\n")
            .filter(|step| !step.is_empty())
            .map(|step| step.lines().map(str::to_owned).collect())
            .collect()
    }

    /// Hosts recorded in the managed directory's metadata.
    fn recorded_hosts(&self) -> Value {
        let marker = fs::read(self.install.join(".due-install.json")).unwrap();
        serde_json::from_slice::<Value>(&marker).unwrap()["hosts"].clone()
    }

    fn native_state(&self, name: &str) -> bool {
        self.temp.path().join(name).exists()
    }
}

fn report(output: &Output, exit: i32, status: &str) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["cli_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["status"], status);
    value
}

fn assert_package_version(version: &Value) {
    let hash = version
        .as_str()
        .unwrap()
        .strip_prefix(concat!(env!("CARGO_PKG_VERSION"), "+due."))
        .unwrap();
    assert_eq!(hash.len(), 16);
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn relocated_dry_run_is_write_free_and_starts_no_host() {
    let f = Fixture::new();
    let value = report(&f.run(&["--dry-run"]), 0, "planned");
    assert_eq!(value["plan"]["ready"], true);
    assert_eq!(value["plan"]["commands"].as_array().unwrap().len(), 8);
    assert_eq!(
        value["plan"]["files"].as_array().unwrap().len(),
        due_skills::files().count() + 6
    );
    assert!(
        value["plan"]["files"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                f.install.join("plugin/due/skills/sessions/SKILL.md")
            ))
    );
    assert!(!f.install.exists());
    assert!(!f.calls.exists());
    assert_eq!(fs::read_dir(f.temp.path().join("tmp")).unwrap().count(), 0);
    assert!(value["files_written"].as_array().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn standalone_apply_materializes_both_formats_and_only_native_plugin_commands() {
    let f = Fixture::new();
    let value = report(&f.run(&[]), 0, "installed");
    assert_eq!(value["completed_steps"].as_array().unwrap().len(), 7);
    assert_eq!(
        value["files_written"].as_array().unwrap().len(),
        due_skills::files().count() + 6
    );
    let plugin = f.install.join("plugin/due");
    assert!(!plugin.join("plugin.json").exists());
    for file in due_skills::files() {
        assert_eq!(
            fs::read(f.install.join(file.package_path)).unwrap(),
            file.content().as_bytes(),
            "{}",
            file.path()
        );
    }
    for path in due_skills::disabled_paths() {
        assert!(!f.install.join(path).exists(), "{path}");
    }
    let codex = read_json(&plugin.join(".codex-plugin/plugin.json"));
    let claude = read_json(&plugin.join(".claude-plugin/plugin.json"));
    assert_eq!(claude["name"], "due");
    assert_eq!(codex["name"], "due");
    assert_package_version(&codex["version"]);
    assert_eq!(claude["version"], codex["version"]);
    let portable: Value =
        serde_json::from_str(include_str!("../../../plugin/due/plugin.json")).unwrap();
    assert_eq!(
        portable["$schema"],
        "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json"
    );
    assert_eq!(
        codex["interface"],
        portable["extensions"]["com.openai"]["interface"]
    );
    assert!(
        codex["interface"]["shortDescription"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            <= 30
    );
    for path in [
        ".agents/plugins/marketplace.json",
        ".claude-plugin/marketplace.json",
    ] {
        let market: Value =
            serde_json::from_slice(&fs::read(f.install.join(path)).unwrap()).unwrap();
        if path == ".claude-plugin/marketplace.json" {
            assert_eq!(market["plugins"][0]["version"], codex["version"]);
        } else {
            assert!(market["plugins"][0].get("version").is_none());
        }
        assert_eq!(market["name"], "due-local");
        assert_eq!(market["plugins"][0]["name"], "due");
    }
    let commands: Vec<_> = value["completed_steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["command"]["args"].clone())
        .collect();
    assert_eq!(commands[0][0], "plugin");
    assert_eq!(commands[0][1], "marketplace");
    assert_eq!(commands[1][3], f.install.to_str().unwrap());
    assert_eq!(commands[3][1], "install");
    assert_eq!(commands[3][2], "due@due-local");
    assert_eq!(commands[6][1], "add");
    assert!(!f.install.join("bin").exists());
    assert!(!f.install.join(".due-init.lock").exists());
    assert!(!f.temp.path().join("cwd/literal").exists());
    assert_eq!(f.recorded_hosts(), serde_json::json!(["claude", "codex"]));
}

#[cfg(unix)]
#[test]
fn selected_host_does_not_require_or_call_the_other_host() {
    let f = Fixture::new();
    let output = f
        .command_with(&f.host, Path::new("/missing/codex"))
        .args(["--host", "claude"])
        .capture()
        .unwrap();
    let value = report(&output, 0, "installed");
    assert_eq!(value["completed_steps"].as_array().unwrap().len(), 4);
    assert!(
        value["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["command"]["host"] == "claude")
    );
}

#[test]
fn missing_host_reports_not_ready_without_files_or_processes() {
    let f = Fixture::new();
    for dry in [false, true] {
        let mut cmd = f.command_with(&f.host, Path::new("/missing/codex"));
        cmd.args(["--host", "codex"]);
        if dry {
            cmd.arg("--dry-run");
        }
        let value = report(&cmd.capture().unwrap(), 1, "not_ready");
        assert_eq!(value["plan"]["ready"], false);
        assert!(
            value["plan"]["issues"][0]
                .as_str()
                .unwrap()
                .contains("unavailable")
        );
        assert!(!f.install.exists());
        assert!(!f.calls.exists());
    }
}

#[cfg(unix)]
#[test]
fn failed_native_step_preserves_local_package_and_stops_before_later_hosts() {
    let f = Fixture::new();
    let value = report(
        &f.command()
            .env("DUE_PLUGIN_FAIL", "install")
            .capture()
            .unwrap(),
        1,
        "partial_install",
    );
    assert_eq!(value["completed_steps"].as_array().unwrap().len(), 3);
    assert_eq!(value["failed_step"]["exit_code"], 7);
    assert!(
        value["failed_step"]["stderr"]
            .as_str()
            .unwrap()
            .contains("synthetic setup failure")
    );
    assert_eq!(
        value["files_written"].as_array().unwrap().len(),
        due_skills::files().count() + 6
    );
    // The host whose registration failed is not recorded as using the directory.
    assert_eq!(f.recorded_hosts(), serde_json::json!([]));
    assert!(
        f.install
            .join("plugin/due/skills/delegate/SKILL.md")
            .exists()
    );
    assert_eq!(
        fs::read_to_string(&f.calls)
            .unwrap()
            .matches("--step--")
            .count(),
        4
    );
    assert!(!f.install.join(".due-init.lock").exists());
    report(&f.run(&[]), 0, "installed");
}

#[cfg(unix)]
#[test]
fn rerun_refreshes_only_owned_package_and_lock_is_exclusive() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let skill = f.install.join("plugin/due/skills/delegate/SKILL.md");
    fs::write(&skill, "old managed bytes").unwrap();
    // Recreate an older installation that wrote the portable manifest.
    let marker = f.install.join(".due-install.json");
    fs::write(
        &marker,
        r#"{"format_version":1,"managed_by":"due","cli_version":"0.1.0"}"#,
    )
    .unwrap();
    let legacy = f.install.join("plugin/due/plugin.json");
    fs::write(&legacy, include_bytes!("../../../plugin/due/plugin.json")).unwrap();
    let preview = report(&f.run(&["--dry-run"]), 0, "planned");
    assert_eq!(
        preview["plan"]["files_removed"],
        serde_json::json!([legacy])
    );
    assert!(legacy.exists());
    for name in [
        "plugin/due/.claude-plugin/plugin.json",
        "plugin/due/.codex-plugin/plugin.json",
    ] {
        let path = f.install.join(name);
        let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        manifest["version"] = Value::String("0.1.0".into());
        fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }
    let stale = report(&f.status(&["--dry-run"]), 0, "planned");
    assert_eq!(stale["package"]["version"], "0.1.0");
    assert_package_version(&stale["expected_version"]);
    assert_eq!(stale["package"]["update_available"], true);
    let again = report(&f.run(&[]), 0, "installed");
    assert!(!legacy.exists());
    assert_eq!(again["files_removed"], serde_json::json!([legacy]));
    assert_eq!(again["completed_steps"].as_array().unwrap().len(), 5);
    assert_eq!(again["skipped_steps"].as_array().unwrap().len(), 3);
    assert!(
        again["completed_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["command"]["action"] == "update")
    );
    assert_eq!(
        fs::read(skill).unwrap(),
        include_bytes!("../../../plugin/due/skills/delegate/SKILL.md")
    );
    let metadata: Value = serde_json::from_slice(&fs::read(marker).unwrap()).unwrap();
    assert_eq!(metadata["cli_version"], env!("CARGO_PKG_VERSION"));
    // Metadata written before host tracking learns its hosts from a full install.
    assert_eq!(metadata["hosts"], serde_json::json!(["claude", "codex"]));
    for name in [
        "plugin/due/.claude-plugin/plugin.json",
        "plugin/due/.codex-plugin/plugin.json",
    ] {
        let manifest: Value =
            serde_json::from_slice(&fs::read(f.install.join(name)).unwrap()).unwrap();
        assert_package_version(&manifest["version"]);
    }
    let calls = fs::read(&f.calls).unwrap();
    fs::write(
        f.install.join(".due-init.lock"),
        "active or interrupted installer",
    )
    .unwrap();
    let value = report(&f.run(&[]), 1, "partial_install");
    assert!(value["error"].as_str().unwrap().contains("lock"));
    assert_eq!(fs::read(&f.calls).unwrap(), calls);
    assert!(f.install.join(".due-init.lock").exists());
}

#[test]
fn refuses_unmanaged_directories_and_bad_metadata_without_changes() {
    let f = Fixture::new();
    fs::create_dir(&f.install).unwrap();
    let canary = f.install.join("personal.txt");
    fs::write(&canary, "keep").unwrap();
    for marker in [
        None,
        Some("{}"),
        Some("{\"format_version\":3,\"managed_by\":\"due\",\"cli_version\":\"0.1.0\"}"),
    ] {
        if let Some(bytes) = marker {
            fs::write(f.install.join(".due-install.json"), bytes).unwrap();
        }
        report(&f.run(&[]), 1, "not_ready");
        assert_eq!(fs::read_to_string(&canary).unwrap(), "keep");
        assert!(!f.calls.exists());
    }
}

#[cfg(unix)]
#[test]
fn symlinked_roots_and_nested_assets_are_never_followed() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let outside = f.temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, &f.install).unwrap();
    report(&f.run(&[]), 1, "not_ready");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    fs::remove_file(&f.install).unwrap();
    report(&f.run(&[]), 0, "installed");
    let calls = fs::read(&f.calls).unwrap();
    let asset = f.install.join("plugin/due/skills/delegate/SKILL.md");
    let canary = outside.join("canary");
    fs::write(&canary, "keep").unwrap();
    fs::remove_file(&asset).unwrap();
    symlink(&canary, &asset).unwrap();
    report(&f.run(&[]), 1, "not_ready");
    assert_eq!(fs::read_to_string(&canary).unwrap(), "keep");
    assert_eq!(fs::read(&f.calls).unwrap(), calls);
}

#[test]
fn default_directory_uses_data_home_then_home_and_rejects_root() {
    let f = Fixture::new();
    let run = |extra: &[&str], data: Option<&Path>| {
        let mut cmd = Command::new(&f.binary);
        cmd.env_clear()
            .env("PATH", "")
            .env("HOME", f.temp.path().join("home"))
            .args([
                "plugin",
                "install",
                "--dry-run",
                "--output",
                "json",
                "--host",
                "claude",
                "--claude-bin",
            ])
            .arg(&f.host)
            .args(extra);
        if let Some(path) = data {
            cmd.env("XDG_DATA_HOME", path);
        }
        cmd.capture().unwrap()
    };
    let value = report(&run(&[], None), 0, "planned");
    assert_eq!(
        value["plan"]["install_dir"],
        f.temp
            .path()
            .join("home/.local/share/due")
            .to_str()
            .unwrap()
    );
    let data = f.temp.path().join("data");
    let value = report(&run(&[], Some(&data)), 0, "planned");
    assert_eq!(
        value["plan"]["install_dir"],
        data.join("due").to_str().unwrap()
    );
    report(&run(&[], Some(Path::new("relative-data"))), 1, "not_ready");
    report(&run(&["--install-dir", "/"], None), 1, "not_ready");
    assert!(!data.exists());
}

#[test]
fn plugin_help_explains_scope_and_rejects_invalid_host() {
    let f = Fixture::new();
    let help = |args: &[&str]| {
        let output = Command::new(&f.binary).args(args).capture().unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let group = help(&["plugin", "--help"]);
    for word in ["install", "uninstall", "status", "start a model turn"] {
        assert!(group.contains(word), "plugin help is missing {word}");
    }
    for subcommand in ["install", "uninstall", "status"] {
        let text = help(&["plugin", subcommand, "--help"]);
        let mut words = vec![
            "--host",
            "--install-dir",
            "--claude-bin",
            "--codex-bin",
            "--output",
            "--dry-run",
            "no model work",
        ];
        if matches!(subcommand, "install" | "status") {
            words.extend(["/hooks", "[mcp_servers.due]", "takes precedence"]);
        }
        if subcommand == "install" {
            words.extend(["--mcp", "--hook", "both hosts", "hooks.SessionStart"]);
        }
        for word in words {
            assert!(text.contains(word), "{subcommand} help is missing {word}");
        }
        assert_eq!(
            f.plugin(subcommand)
                .args(["--host", "unsupported"])
                .capture()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    report(&f.status(&["--dry-run"]), 0, "planned");
    assert!(!f.calls.exists());
    // The former command is gone, not aliased.
    let removed = Command::new(&f.binary).arg("init").capture().unwrap();
    assert_eq!(removed.status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn conflicting_marketplace_or_bad_native_json_stops_before_registration() {
    for setting in ["DUE_PLUGIN_CONFLICT", "DUE_PLUGIN_BAD_LIST"] {
        let f = Fixture::new();
        let value = report(
            &f.command().env(setting, "1").capture().unwrap(),
            1,
            "partial_install",
        );
        assert_eq!(
            value["failed_step"]["command"]["action"],
            "inspect_marketplace"
        );
        assert_eq!(value["failed_step"]["exit_code"], 0);
        assert!(value["completed_steps"].as_array().unwrap().is_empty());
        assert!(!f.temp.path().join("market-claude").exists());
        assert!(!f.temp.path().join("market-codex").exists());
        assert_eq!(
            fs::read_to_string(&f.calls)
                .unwrap()
                .matches("--step--")
                .count(),
            1
        );
    }
}

/// Starts a plugin command whose first native command blocks, interrupts it
/// once that command is running, and checks that its processes are gone.
#[cfg(unix)]
fn interrupt_blocked(f: &Fixture, mut command: Command) -> Output {
    use std::time::{Duration, Instant};
    let ready = f.temp.path().join("ready");
    let pids = f.temp.path().join("pids");
    // An earlier interruption in the same fixture leaves its readiness file.
    let _ = fs::remove_file(&ready);
    let mut child = command
        .env("DUE_PLUGIN_BLOCK", "1")
        .env("DUE_PLUGIN_READY", &ready)
        .env("DUE_PLUGIN_PIDS", &pids)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_fixture()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() {
        if child.try_wait().unwrap().is_some() {
            panic!("plugin command exited before native readiness");
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("native command was not ready");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("plugin command did not settle cancellation");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    for pid in fs::read_to_string(pids).unwrap().lines() {
        let output = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", pid])
            .capture()
            .unwrap();
        assert!(
            output.stderr.is_empty()
                && (output.status.success() || output.status.code() == Some(1)),
            "process inspection failed: {:?}",
            output
        );
        let state = String::from_utf8_lossy(&output.stdout);
        assert!(
            state.trim().is_empty() || state.trim().starts_with('Z'),
            "process {pid} still running: {state}"
        );
    }
    output
}

#[cfg(unix)]
#[test]
fn cancellation_reports_partial_setup_and_settles_its_native_processes() {
    let f = Fixture::new();
    let value = report(&interrupt_blocked(&f, f.command()), 130, "cancelled");
    assert_eq!(value["failed_step"]["cancelled"], true);
    assert_eq!(value["failed_step"]["stdout"], "native setup started");
    assert_eq!(
        value["failed_step"]["stderr"],
        "native setup awaiting completion"
    );
    assert_eq!(
        value["files_written"].as_array().unwrap().len(),
        due_skills::files().count() + 6
    );
    assert!(!f.install.join(".due-init.lock").exists());
}

#[cfg(unix)]
#[test]
fn cancelled_uninstall_and_status_stop_before_later_hosts() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let before = f.calls().len();
    let value = report(
        &interrupt_blocked(&f, f.plugin("uninstall")),
        130,
        "cancelled",
    );
    let failed = value["failed_steps"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["cancelled"], true);
    assert_eq!(failed[0]["stdout"], "native setup started");
    for name in ["claude", "codex"] {
        assert_eq!(host(&value, name)["plugin"], "not_attempted");
        assert_eq!(host(&value, name)["marketplace"], "not_attempted");
    }
    assert!(
        host(&value, "claude")["error"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    assert_eq!(value["directory"]["status"], "kept");
    assert_eq!(f.calls().len(), before + 1);
    assert!(f.install.join(".due-install.json").exists());
    assert!(!f.install.join(".due-init.lock").exists());
    assert_eq!(f.recorded_hosts(), serde_json::json!(["claude", "codex"]));

    let value = report(&interrupt_blocked(&f, f.plugin("status")), 130, "cancelled");
    assert_eq!(host(&value, "claude")["state"], "unknown");
    assert!(
        host(&value, "claude")["error"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    assert_eq!(host(&value, "codex")["state"], "unknown");
    assert_eq!(f.calls().len(), before + 2);
}

#[cfg(unix)]
#[test]
fn invalid_utf8_paths_are_rejected_before_effects() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let f = Fixture::new();
    let invalid = PathBuf::from(OsString::from_vec(b"/invalid-\xff".to_vec()));
    let value = report(
        &f.command_with(&invalid, &f.codex_host).capture().unwrap(),
        1,
        "not_ready",
    );
    assert!(value["error"].as_str().unwrap().contains("UTF-8"));
    assert!(!f.install.exists());
    assert!(!f.calls.exists());
}

fn host<'a>(value: &'a Value, name: &str) -> &'a Value {
    value["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["host"] == name)
        .unwrap_or_else(|| panic!("no {name} result in {value}"))
}

#[cfg(all(unix, feature = "mcp-stdio"))]
#[test]
fn status_checks_only_the_due_table_in_the_selected_codex_home() {
    let f = Fixture::new();
    let home = f.temp.path().join("custom-codex");
    fs::create_dir(&home).unwrap();
    let config = home.join("config.toml");
    let check = |mcp: bool, expected: Option<&str>, detail: Option<&str>| {
        let execute = |format| {
            f.plugin_command("status", format, &f.host, &f.codex_host)
                .env("CODEX_HOME", &home)
                .capture()
                .unwrap()
        };
        let status = report(&execute("json"), 0, "reported");
        let codex = host(&status, "codex");
        assert_eq!(codex["mcp"], mcp);
        assert_eq!(codex.get("mcp_config"), expected.map(Value::from).as_ref());
        assert!(host(&status, "claude").get("mcp_config").is_none());
        let output = execute("text");
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        if let Some(detail) = detail {
            assert!(text.contains(detail), "{text}");
        } else {
            assert!(!text.contains("config.toml"), "{text}");
        }
    };

    fs::write(&config, "[mcp_servers.due]").unwrap();
    check(false, None, None);
    report(&f.run(&[]), 0, "installed");
    check(false, None, None);

    report(&f.run(&["--mcp"]), 0, "installed");
    for table in [
        "[mcp_servers.due]\ncommand = 'x'",
        "[mcp_servers.\"due\"]\ncommand = 'x'",
        r#"mcp_servers.due.command = "x""#,
        r#"mcp_servers = { due = { command = "x" } }"#,
    ] {
        fs::write(&config, table).unwrap();
        check(
            true,
            Some("overrides_plugin"),
            Some("[mcp_servers.due] in Codex config.toml takes precedence"),
        );
    }
    fs::write(
        &config,
        "[mcp_servers.other]\ncommand = '[mcp_servers.due]'",
    )
    .unwrap();
    check(true, None, None);
    for invalid in [b"[mcp_servers.due".as_slice(), &[0xff]] {
        fs::write(&config, invalid).unwrap();
        check(
            true,
            Some("invalid"),
            Some("Could not parse Codex config.toml"),
        );
    }
    fs::remove_file(&config).unwrap();
    check(true, None, None);
    fs::create_dir(&config).unwrap();
    check(
        true,
        Some("unreadable"),
        Some("Could not read Codex config.toml"),
    );
}

#[cfg(all(unix, feature = "mcp-stdio"))]
#[test]
fn codex_mcp_status_requires_an_unshadowed_typed_native_server() {
    let f = Fixture::new();
    report(&f.run(&["--mcp"]), 0, "installed");
    let plugin = f.install.join("plugin/due");
    let installed = || {
        host(&report(&f.status(&[]), 0, "reported"), "codex")["mcp"]
            .as_bool()
            .unwrap()
    };
    assert!(installed());
    let legacy = plugin.join("plugin.json");
    fs::write(&legacy, include_bytes!("../../../plugin/due/plugin.json")).unwrap();
    let status = report(&f.status(&[]), 0, "reported");
    assert_eq!(host(&status, "codex")["mcp"], false);
    assert_eq!(status["package"]["update_available"], true);
    fs::remove_file(legacy).unwrap();
    let status = report(&f.status(&[]), 0, "reported");
    assert_eq!(host(&status, "codex")["mcp"], true);
    assert_eq!(status["package"]["update_available"], false);
    let server_path = plugin.join(".mcp.json");
    let servers = read_json(&server_path);
    for field in ["type", "command"] {
        let mut invalid = servers.clone();
        invalid["mcpServers"]["due"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        fs::write(&server_path, invalid.to_string()).unwrap();
        assert!(!installed());
    }
    fs::write(&server_path, servers.to_string()).unwrap();
    fs::write(plugin.join(".codex-plugin/plugin.json"), "{}").unwrap();
    assert!(!installed());
}

#[cfg(all(unix, feature = "mcp-stdio", feature = "recall"))]
#[test]
fn codex_integration_notes_require_a_successful_install_or_plan() {
    let f = Fixture::new();
    f.create_codex_home();
    for (codex, expected) in [
        (Path::new("/missing/codex"), "not_ready"),
        (f.codex_host.as_path(), "partial_install"),
    ] {
        let output = f
            .plugin_command("install", "text", &f.host, codex)
            .args(["--host", "codex", "--mcp", "--hook"])
            .env("DUE_PLUGIN_FAIL", "add")
            .capture()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains(&format!("Plugin setup: {expected}")),
            "{text}"
        );
        assert!(!text.contains("[mcp_servers.due]"), "{text}");
        assert!(!text.contains("/hooks in Codex before it runs"), "{text}");
    }

    let output = f
        .plugin_command("install", "text", &f.host, &f.codex_host)
        .args(["--host", "codex", "--mcp", "--hook"])
        .capture()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("[mcp_servers.due]"));
    assert!(text.contains("/hooks in Codex before it runs"));
}

#[cfg(all(unix, feature = "mcp-stdio", feature = "recall"))]
#[test]
fn optional_integrations_matrix() {
    for flags in [&[][..], &["--mcp"], &["--hook"], &["--mcp", "--hook"]] {
        let f = Fixture::with_binary_directory("due bin ' ; $(literal)");
        let plugin = f.install.join("plugin/due");
        let mcp_file = plugin.join(".mcp.json");
        let claude_hooks = plugin.join("hooks/hooks.json");
        let codex_hooks = f.create_codex_home().join("hooks.json");
        let mcp = flags.contains(&"--mcp");
        let hook = flags.contains(&"--hook");
        let dry_flags = [flags, &["--dry-run"]].concat();
        let preview = report(&f.run(&dry_flags), 0, "planned");
        assert_eq!(
            preview["plan"]["files"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(mcp_file)),
            mcp
        );
        assert_eq!(
            preview["plan"]["files"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(claude_hooks)),
            hook
        );
        if hook {
            assert_eq!(
                preview["plan"]["codex_hooks"]["path"],
                serde_json::json!(codex_hooks)
            );
            assert_eq!(preview["plan"]["codex_hooks"]["action"], "create");
        } else {
            assert!(preview["plan"]["codex_hooks"].is_null());
        }
        assert!(!f.install.exists() && !f.calls.exists());
        assert!(!codex_hooks.exists());

        report(&f.run(flags), 0, "installed");
        assert!(!plugin.join("plugin.json").exists());
        let marker = read_json(&f.install.join(".due-install.json"));
        assert_eq!(marker["format_version"], if mcp || hook { 2 } else { 1 });
        let expected_mcp = if mcp {
            serde_json::json!("./.mcp.json")
        } else {
            Value::Null
        };
        for name in ["claude", "codex"] {
            let manifest = read_json(&plugin.join(format!(".{name}-plugin/plugin.json")));
            assert_eq!(manifest["mcpServers"], expected_mcp);
            assert!(manifest.get("hooks").is_none());
        }
        assert_eq!(mcp_file.is_file(), mcp);
        assert_eq!(claude_hooks.is_file(), hook);
        assert_eq!(codex_hooks.is_file(), hook);
        if mcp {
            let binary = Path::new(preview["plan"]["binary"].as_str().unwrap());
            assert!(binary.is_absolute());
            assert_eq!(
                binary.canonicalize().unwrap(),
                f.binary.canonicalize().unwrap()
            );
            assert_eq!(
                read_json(&mcp_file),
                serde_json::json!({
                    "mcpServers": {"due": {
                        "type": "stdio", "command": binary, "args": ["mcp"]
                    }}
                })
            );
        }
        if hook {
            for (provider, path) in [("claude", &claude_hooks), ("codex", &codex_hooks)] {
                let config = read_json(path);
                let start = config["hooks"]["SessionStart"].as_array().unwrap();
                assert_eq!(start.len(), 1);
                let entry = &start[0]["hooks"][0];
                assert_eq!(entry["type"], "command");
                assert_eq!(entry["timeout"], 5);
                let command = entry["command"].as_str().unwrap();
                assert!(command.ends_with(&format!(
                    " recall hook session-start --provider {provider} || true"
                )));
                // Invoke only the generated Due hook with synthetic input.
                let mut child = Command::new("/bin/sh")
                    .args(["-c", command])
                    .current_dir(f.temp.path().join("cwd"))
                    .env_clear()
                    .env("HOME", f.temp.path().join("home"))
                    .env("PATH", "")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn_fixture()
                    .unwrap();
                use std::io::Write;
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(br#"{"session_id":"fixture-id"}"#)
                    .unwrap();
                let output = child.wait_with_output().unwrap();
                let context: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert!(
                    context["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("{provider} session fixture-id"))
                );
                assert!(!f.temp.path().join("cwd/literal").exists());
            }
        }

        let status = report(&f.status(&[]), 0, "reported");
        assert_eq!(status["package"]["update_available"], false);
        assert_eq!(status["package"]["version"], status["expected_version"]);
        for name in ["claude", "codex"] {
            assert_eq!(host(&status, name)["mcp"], mcp);
            assert_eq!(host(&status, name)["hook"], hook);
        }
        let output = f
            .plugin_command("status", "text", &f.host, &f.codex_host)
            .capture()
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        let word = |installed| if installed { "installed" } else { "absent" };
        assert_eq!(
            text.matches(&format!("MCP {}, hook {}", word(mcp), word(hook)))
                .count(),
            2
        );

        assert_eq!(
            host(&status, "codex")["hook_trust"].as_str(),
            hook.then_some("not_checked")
        );
        assert!(host(&status, "claude").get("hook_trust").is_none());
        assert_eq!(text.contains("only after you trust it with /hooks"), hook);
        assert_eq!(text.contains("Due does not read hook trust"), hook);

        let install = f
            .plugin_command("install", "text", &f.host, &f.codex_host)
            .arg("--dry-run")
            .args(flags)
            .capture()
            .unwrap();
        assert!(install.status.success());
        let install = String::from_utf8(install.stdout).unwrap();
        assert_eq!(install.contains("/hooks in Codex before it runs"), hook);
        assert_eq!(install.contains("[mcp_servers.due]"), mcp);

        let calls = fs::read(&f.calls).unwrap();
        let hooks = fs::read(&codex_hooks).ok();
        let preview = report(&f.uninstall(&["--dry-run"]), 0, "planned");
        assert_eq!(
            preview["plan"]["files"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(mcp_file)),
            mcp
        );
        assert_eq!(
            preview["plan"]["files"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(claude_hooks)),
            hook
        );
        assert_eq!(
            preview["plan"]["codex_hooks"]["action"].as_str(),
            hook.then_some("delete")
        );
        assert_eq!(fs::read(&f.calls).unwrap(), calls);
        assert_eq!(fs::read(&codex_hooks).ok(), hooks);
        assert!(f.install.exists());
        report(&f.uninstall(&[]), 0, "uninstalled");
        assert!(!f.install.exists() && !codex_hooks.exists());
    }
}

#[cfg(unix)]
fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[cfg(all(unix, feature = "mcp-stdio", feature = "recall"))]
#[test]
fn single_host_install_preserves_other_options_and_guards_shared_mcp() {
    let f = Fixture::new();
    let codex = f.create_codex_home().join("hooks.json");
    let claude = f.install.join("plugin/due/hooks/hooks.json");
    let mcp = f.install.join("plugin/due/.mcp.json");
    report(&f.run(&["--mcp", "--hook"]), 0, "installed");
    let before = [&claude, &codex, &mcp].map(|path| fs::read(path).unwrap());
    let calls = fs::read(&f.calls).unwrap();
    let preview = report(&f.status(&["--dry-run"]), 0, "planned");
    let claude_preview = host(&preview, "claude");
    assert_eq!(claude_preview["state"], "unknown");
    assert_eq!(claude_preview["marketplace"], "unknown");
    assert!(claude_preview["version"].is_null() && claude_preview["enabled"].is_null());
    assert_eq!(claude_preview["mcp"], true);
    assert_eq!(claude_preview["hook"], true);
    assert_eq!(fs::read(&f.calls).unwrap(), calls);
    for preview in [&[][..], &["--dry-run"]] {
        let flags = [&["--host", "codex", "--hook"], preview].concat();
        let rejected = report(&f.run(&flags), 1, "not_ready");
        assert!(
            rejected["plan"]["issues"][0]
                .as_str()
                .unwrap()
                .contains("--host both")
        );
        assert_eq!(
            [&claude, &codex, &mcp].map(|path| fs::read(path).unwrap()),
            before
        );
        assert_eq!(fs::read(&f.calls).unwrap(), calls);
    }
    let preview = report(
        &f.run(&["--host", "codex", "--mcp", "--hook", "--dry-run"]),
        0,
        "planned",
    );
    assert!(
        !preview["plan"]["files"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(claude))
    );
    let installed = report(&f.run(&["--host", "codex", "--mcp"]), 0, "installed");
    assert!(
        !installed["files_written"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(claude))
    );
    assert_eq!(fs::read(&claude).unwrap(), before[0]);
    assert_eq!(fs::read(&mcp).unwrap(), before[2]);
    assert!(!codex.exists());
    let status = report(&f.status(&[]), 0, "reported");
    assert_eq!(host(&status, "claude")["hook"], true);
    assert_eq!(host(&status, "codex")["hook"], false);
    assert_eq!(host(&status, "codex")["mcp"], true);

    report(
        &f.run(&["--host", "codex", "--mcp", "--hook"]),
        0,
        "installed",
    );
    report(&f.run(&["--host", "claude", "--mcp"]), 0, "installed");
    assert_eq!(fs::read(&codex).unwrap(), before[1]);
    assert!(!claude.exists());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn matching_user_hook_is_reported_and_never_adopted() {
    let f = Fixture::with_binary_directory("Cellar/due/1.2.3/bin");
    let skills_only = report(&f.status(&["--host", "claude", "--dry-run"]), 0, "planned");
    let path = f.create_codex_home().join("hooks.json");
    let preview = report(
        &f.run(&["--host", "codex", "--hook", "--dry-run"]),
        0,
        "planned",
    );
    let entry = &preview["plan"]["codex_hooks"]["add"];
    let original =
        serde_json::to_vec(&serde_json::json!({"hooks": {"SessionStart": [entry]}})).unwrap();
    fs::write(&path, &original).unwrap();

    let installed = report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    assert_eq!(
        installed["plan"]["codex_hook_unmanaged"],
        serde_json::json!(path)
    );
    assert!(installed["plan"]["codex_hooks"].is_null());
    assert!(installed["plan"].get("binary_warning").is_none());
    let marker = read_json(&f.install.join(".due-install.json"));
    assert!(marker["codex_hook"].is_null());
    assert_eq!(marker["format_version"], 1);
    let status = report(&f.status(&["--host", "codex"]), 0, "reported");
    assert_eq!(host(&status, "codex")["hook"], true);
    assert_eq!(host(&status, "codex")["hook_managed"], false);
    assert_eq!(
        status["package"]["version"],
        skills_only["expected_version"]
    );
    assert!(status["package"].get("binary_warning").is_none());
    let output = f
        .plugin_command("status", "text", &f.host, &f.codex_host)
        .args(["--host", "codex"])
        .capture()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("hook present (user-managed)")
    );
    report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn reinstall_preserves_a_users_replacement_hooks_file() {
    for copy_original in [false, true] {
        let f = Fixture::new();
        let path = f.create_codex_home().join("hooks.json");
        let install = || report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
        install();

        let replacement = path.with_file_name("replacement.json");
        let expected = if copy_original {
            // Identical bytes in a distinct file exercise the identity check.
            fs::copy(&path, &replacement).unwrap();
            serde_json::json!({"hooks": {"SessionStart": []}})
        } else {
            fs::write(&replacement, b"{}").unwrap();
            serde_json::json!({})
        };
        fs::rename(replacement, &path).unwrap();
        install();
        let marker = read_json(&f.install.join(".due-install.json"));
        assert_eq!(
            marker["codex_hook"]["created"],
            if copy_original { "nothing" } else { "hooks" }
        );
        report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
        assert_eq!(read_json(&path), expected);
    }
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn reinstall_requires_exact_hook_bytes_with_and_without_evidence() {
    for (legacy, reformat) in [(false, true), (true, false), (true, true)] {
        let f = Fixture::new();
        let path = f.create_codex_home().join("hooks.json");
        let install = || report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
        let marker = f.install.join(".due-install.json");
        install();
        if legacy {
            let mut metadata = read_json(&marker);
            assert!(
                metadata["codex_hook"]
                    .as_object_mut()
                    .unwrap()
                    .remove("file_evidence")
                    .is_some()
            );
            fs::write(&marker, serde_json::to_vec(&metadata).unwrap()).unwrap();
        }
        if reformat {
            // Keep the inode and the recorded group, changing only formatting.
            fs::write(&path, serde_json::to_vec(&read_json(&path)).unwrap()).unwrap();
        }
        install();
        let record = &read_json(&marker)["codex_hook"];
        assert_eq!(record["created"], if reformat { "nothing" } else { "file" });
        assert_eq!(record["file_evidence"].is_object(), !reformat);
        report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
        if reformat {
            assert_eq!(
                read_json(&path),
                serde_json::json!({"hooks": {"SessionStart": []}})
            );
        } else {
            assert!(!path.exists());
        }
    }
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn reinstall_updates_evidence_after_rewriting_an_owned_hook() {
    use std::os::unix::fs::MetadataExt;

    let mut f = Fixture::new();
    let path = f.create_codex_home().join("hooks.json");
    let marker = f.install.join(".due-install.json");
    let flags = ["--host", "codex", "--hook"];
    report(&f.run(&flags), 0, "installed");
    let mut previous = read_json(&marker);
    let old = previous["codex_hook"].clone();
    let inode = fs::metadata(&path).unwrap().ino();
    assert_eq!(
        old["file_evidence"]["identity"],
        serde_json::json!({"index": inode})
    );
    // A marker from a version that stored a device number still works after a remount.
    previous["codex_hook"]["file_evidence"]["identity"]["device"] = serde_json::json!(u64::MAX);
    fs::write(&marker, serde_json::to_vec(&previous).unwrap()).unwrap();
    let relocated = f.binary.with_file_name("relocated-due");
    fs::rename(&f.binary, &relocated).unwrap();
    f.binary = relocated;
    report(&f.run(&flags), 0, "installed");
    let new = &read_json(&marker)["codex_hook"];
    let new_inode = fs::metadata(&path).unwrap().ino();
    assert_ne!(new_inode, inode);
    assert_ne!(new["entry"], old["entry"]);
    assert_ne!(
        new["file_evidence"]["sha256"],
        old["file_evidence"]["sha256"]
    );
    assert_eq!(
        new["file_evidence"]["identity"],
        serde_json::json!({"index": new_inode})
    );
    assert_eq!(new["created"], "file");
    report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
    assert!(!path.exists());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn changed_birth_time_alone_relinquishes_hook_file_ownership() {
    let f = Fixture::new();
    let path = f.create_codex_home().join("hooks.json");
    let flags = ["--host", "codex", "--hook"];
    report(&f.run(&flags), 0, "installed");
    let marker = f.install.join(".due-install.json");
    let mut metadata = read_json(&marker);
    metadata["codex_hook"]["file_evidence"]["birth_time"] =
        serde_json::json!({"secs": 1, "nanos": 0});
    fs::write(&marker, serde_json::to_vec(&metadata).unwrap()).unwrap();

    report(&f.run(&flags), 0, "installed");
    assert_eq!(read_json(&marker)["codex_hook"]["created"], "nothing");
    report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
    assert_eq!(
        read_json(&path),
        serde_json::json!({"hooks": {"SessionStart": []}})
    );
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn codex_hook_preserves_mode_and_recreated_file_is_owned() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let path = f.create_codex_home().join("hooks.json");
    fs::write(&path, b"{}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    assert_eq!(mode(), 0o644);
    report(&f.run(&["--host", "codex"]), 0, "installed");
    assert_eq!(mode(), 0o644);
    assert_eq!(read_json(&path), serde_json::json!({}));

    report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    fs::remove_file(&path).unwrap();
    let normal = f.temp.path().join("regular-file");
    fs::write(&normal, b"").unwrap();
    let normal_mode = fs::metadata(normal).unwrap().permissions().mode() & 0o777;
    report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    assert_eq!(mode(), normal_mode);
    assert_eq!(
        read_json(&f.install.join(".due-install.json"))["codex_hook"]["created"],
        "file"
    );
    report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
    assert!(!path.exists());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn codex_hook_refuses_a_missing_home_and_linked_file() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let args = ["--host", "codex", "--hook"];
    let rejected = report(&f.run(&args), 1, "not_ready");
    assert!(
        rejected["plan"]["issues"][0]
            .as_str()
            .unwrap()
            .contains("Codex home directory must exist")
    );
    assert!(!f.temp.path().join("home/.codex").exists());
    let path = f.create_codex_home().join("hooks.json");
    let canary = f.temp.path().join("other.json");
    fs::write(&canary, b"{}").unwrap();
    symlink(&canary, &path).unwrap();
    let rejected = report(&f.run(&args), 1, "not_ready");
    assert!(
        rejected["plan"]["issues"][0]
            .as_str()
            .unwrap()
            .contains("not a regular file")
    );
    assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&canary, &path).unwrap();
    let rejected = report(&f.run(&args), 1, "not_ready");
    assert!(
        rejected["plan"]["issues"][0]
            .as_str()
            .unwrap()
            .contains("hard-linked hooks file")
    );
    assert_eq!(fs::read(&canary).unwrap(), b"{}");
    assert!(!f.install.exists() && !f.calls.exists());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn codex_home_mismatch_is_unknown_in_status_and_stops_uninstall() {
    let f = Fixture::new();
    let path = f.create_codex_home().join("hooks.json");
    report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    let different = f.temp.path().canonicalize().unwrap().join("other-codex");
    fs::create_dir(&different).unwrap();
    let other_file = different.join("hooks.json");
    fs::write(&other_file, b"{}").unwrap();
    let run = |subcommand, flags: &[&str]| {
        f.plugin(subcommand)
            .args(["--host", "codex"])
            .args(flags)
            .env("CODEX_HOME", &different)
            .capture()
            .unwrap()
    };
    for (flags, exit, outcome) in [
        (&[][..], 1, "incomplete"),
        (&["--dry-run"][..], 0, "planned"),
    ] {
        let status = report(&run("status", flags), exit, outcome);
        let codex = host(&status, "codex");
        assert!(codex["hook"].is_null());
        assert!(codex["hook_managed"].is_null());
        let diagnostic = codex["hook_error"].as_str().unwrap();
        assert!(
            diagnostic.contains(path.to_str().unwrap())
                && diagnostic.contains(other_file.to_str().unwrap())
        );
    }
    let calls = fs::read(&f.calls).unwrap();
    let uninstall = report(&run("uninstall", &[]), 1, "not_ready");
    let issue = uninstall["plan"]["issues"][0].as_str().unwrap();
    assert!(issue.contains(path.to_str().unwrap()) && issue.contains(other_file.to_str().unwrap()));
    assert_eq!(fs::read(&f.calls).unwrap(), calls);
    assert_eq!(fs::read(&other_file).unwrap(), b"{}");
    assert!(path.is_file());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn missing_codex_cli_still_clears_hook_and_ownership() {
    for manually_removed in [false, true] {
        let f = Fixture::new();
        let path = f.create_codex_home().join("hooks.json");
        fs::write(&path, br#"{"other":1}"#).unwrap();
        report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
        let marker = f.install.join(".due-install.json");
        assert_eq!(read_json(&marker)["format_version"], 2);
        if manually_removed {
            fs::write(&path, br#"{"other":1}"#).unwrap();
            let status = report(&f.status(&["--host", "codex"]), 0, "reported");
            assert_eq!(host(&status, "codex")["hook"], false);
        }
        let calls = fs::read(&f.calls).unwrap();
        let run = |flags: &[&str]| {
            f.plugin_command("uninstall", "json", &f.host, Path::new("/missing/codex"))
                .args(["--host", "codex"])
                .args(flags)
                .capture()
                .unwrap()
        };
        let preview = report(&run(&["--dry-run"]), 0, "planned");
        assert_eq!(preview["directory"]["status"], "would_keep");
        assert_eq!(preview["plan"]["marker_update"], serde_json::json!(marker));
        let output = report(&run(&[]), 1, "partial_uninstall");
        assert_eq!(
            host(&output, "codex")["hook"],
            if manually_removed {
                "absent"
            } else {
                "removed"
            }
        );
        assert_eq!(host(&output, "codex")["plugin"], "not_attempted");
        assert_eq!(read_json(&path), serde_json::json!({"other": 1}));
        assert_eq!(
            output["files_written"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(path)),
            !manually_removed
        );
        assert_eq!(read_json(&marker)["format_version"], 1);
        assert!(read_json(&marker)["codex_hook"].is_null());
        assert_eq!(fs::read(&f.calls).unwrap(), calls);
        assert!(f.native_state("installed-codex"));
    }
}

#[cfg(all(unix, any(not(feature = "mcp-stdio"), not(feature = "recall"))))]
#[test]
#[ignore = "requires a separately built full Due binary in DUE_PLUGIN_TEST_FULL_BINARY"]
fn reduced_build_inspects_and_removes_a_full_build_package() {
    let mut f = Fixture::new();
    let codex_home = f.temp.path().join("home/.codex");
    fs::create_dir(&codex_home).unwrap();
    let reduced = f.binary.clone();
    f.binary = f.temp.path().join("full-due");
    {
        let _guard = COPY_OR_SPAWN.lock().unwrap();
        fs::copy(
            std::env::var_os("DUE_PLUGIN_TEST_FULL_BINARY").unwrap(),
            &f.binary,
        )
        .unwrap();
    }
    report(&f.run(&["--mcp", "--hook"]), 0, "installed");
    assert_eq!(
        read_json(&f.install.join(".due-install.json"))["format_version"],
        2
    );
    f.binary = reduced;
    let status = report(&f.status(&[]), 0, "reported");
    for name in ["claude", "codex"] {
        assert_eq!(host(&status, name)["mcp"], true);
        assert_eq!(host(&status, name)["hook"], true);
    }
    report(&f.uninstall(&[]), 0, "uninstalled");
    assert!(!f.install.exists() && !codex_home.join("hooks.json").exists());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
#[ignore = "requires an older version-1-only Due binary in DUE_PLUGIN_TEST_V1_BINARY"]
fn version_one_only_build_refuses_a_managed_codex_hook_package() {
    let mut f = Fixture::new();
    let hooks = f.create_codex_home().join("hooks.json");
    report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    f.binary = f.temp.path().join("old-due");
    {
        let _guard = COPY_OR_SPAWN.lock().unwrap();
        fs::copy(
            std::env::var_os("DUE_PLUGIN_TEST_V1_BINARY").unwrap(),
            &f.binary,
        )
        .unwrap();
    }
    let old = report(&f.uninstall(&["--host", "codex"]), 1, "not_ready");
    assert_eq!(
        old["plan"]["issues"][0],
        "unrecognized Due install metadata"
    );
    assert!(hooks.exists());
}

#[cfg(all(unix, feature = "mcp-stdio", feature = "recall"))]
#[test]
fn reinstall_reconciles_options_and_preserves_other_codex_hooks() {
    let f = Fixture::new();
    let codex_home = f.temp.path().canonicalize().unwrap().join("custom-codex");
    fs::create_dir(&codex_home).unwrap();
    let path = codex_home.join("hooks.json");
    let other = serde_json::json!({
        "hooks": {
            "SessionStart": [{"matcher": "startup", "hooks": [
                {"type": "command", "command": "other-hook session-start --provider codex", "timeout": 5}
            ]}],
            "Stop": [{"hooks": [{"type": "command", "command": "some-stop-hook"}]}]
        },
        "other": {"enabled": true}
    });
    fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
    let run = |subcommand, flags: &[&str]| {
        f.plugin(subcommand)
            .env("CODEX_HOME", &codex_home)
            .args(flags)
            .capture()
            .unwrap()
    };

    report(&run("install", &["--mcp"]), 0, "installed");
    assert_eq!(read_json(&path), other);
    let dry = report(&run("install", &["--hook", "--dry-run"]), 0, "planned");
    assert_eq!(
        dry["plan"]["files_removed"],
        serde_json::json!([f.install.join("plugin/due/.mcp.json")])
    );
    assert_eq!(dry["plan"]["codex_hooks"]["action"], "update");
    assert_eq!(read_json(&path), other);
    assert!(f.install.join("plugin/due/.mcp.json").is_file());
    report(&run("install", &["--hook"]), 0, "installed");
    assert!(!f.install.join("plugin/due/.mcp.json").exists());
    let installed = read_json(&path);
    let mut without_due = installed.clone();
    let entries = without_due["hooks"]["SessionStart"].as_array_mut().unwrap();
    assert_eq!(entries.len(), 2);
    let due = entries.pop().unwrap();
    assert_eq!(without_due, other);

    let bytes = fs::read(&path).unwrap();
    let preview = report(&run("install", &["--hook", "--dry-run"]), 0, "planned");
    assert!(preview["plan"]["codex_hooks"].is_null());
    report(&run("install", &["--hook"]), 0, "installed");
    assert_eq!(fs::read(&path).unwrap(), bytes);

    let dry = report(&run("install", &["--dry-run"]), 0, "planned");
    assert_eq!(dry["plan"]["codex_hooks"]["remove"], due);
    assert_eq!(dry["plan"]["codex_hooks"]["action"], "update");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    report(&run("install", &[]), 0, "installed");
    assert_eq!(read_json(&path), other);
    assert!(!f.install.join("plugin/due/hooks").exists());

    report(&run("install", &["--mcp", "--hook"]), 0, "installed");
    let preview = report(
        &run("uninstall", &["--host", "codex", "--dry-run"]),
        0,
        "planned",
    );
    assert_eq!(preview["directory"]["status"], "would_keep");
    assert_eq!(
        preview["plan"]["marker_update"],
        serde_json::json!(f.install.join(".due-install.json"))
    );
    assert_eq!(preview["plan"]["codex_hooks"]["remove"], due);
    report(&run("uninstall", &["--host", "codex"]), 0, "uninstalled");
    assert_eq!(read_json(&path), other);
    let status = report(&run("status", &[]), 0, "reported");
    assert_eq!(host(&status, "claude")["hook"], true);
    assert_eq!(host(&status, "codex")["hook"], false);
    assert_eq!(host(&status, "codex")["mcp"], false);
    report(&run("uninstall", &[]), 0, "uninstalled");
    assert_eq!(read_json(&path), other);
}

#[cfg(all(unix, feature = "mcp-stdio", feature = "recall"))]
#[test]
fn invalid_codex_hooks_are_refused_before_package_or_host_changes() {
    let f = Fixture::new();
    let hooks = f.temp.path().join("home/.codex/hooks.json");
    fs::create_dir(hooks.parent().unwrap()).unwrap();
    for bad in [
        "{broken",
        "null",
        r#"{"hooks":[]}"#,
        r#"{"hooks":{"SessionStart":{}}}"#,
        r#"{"hooks":{"SessionStart":[{"hooks":"broken"}]}}"#,
    ] {
        fs::write(&hooks, bad).unwrap();
        let result = report(&f.run(&["--mcp", "--hook"]), 1, "not_ready");
        assert!(
            result["plan"]["issues"][0]
                .as_str()
                .unwrap()
                .contains("hooks.json")
        );
        assert!(!f.install.exists() && !f.calls.exists());
        assert_eq!(fs::read_to_string(&hooks).unwrap(), bad);
    }
    fs::remove_file(&hooks).unwrap();
    report(&f.run(&["--mcp", "--hook"]), 0, "installed");
    fs::write(&hooks, "{broken").unwrap();
    let calls = fs::read(&f.calls).unwrap();
    let marker_path = f.install.join(".due-install.json");
    let marker = fs::read(&marker_path).unwrap();
    report(&f.run(&[]), 1, "not_ready");
    report(&f.uninstall(&[]), 1, "not_ready");
    assert_eq!(fs::read_to_string(&hooks).unwrap(), "{broken");
    assert_eq!(fs::read(&marker_path).unwrap(), marker);
    assert_eq!(fs::read(&f.calls).unwrap(), calls);
    assert!(f.install.join("plugin/due/.mcp.json").is_file());
}

#[cfg(all(unix, feature = "mcp-stdio", feature = "recall"))]
#[test]
fn existing_hook_structure_and_edited_groups_survive_uninstall() {
    for original in [
        serde_json::json!({"unknown": 1}),
        serde_json::json!({"hooks": {}}),
        serde_json::json!({"hooks": {"SessionStart": []}}),
    ] {
        let f = Fixture::new();
        let path = f.create_codex_home().join("hooks.json");
        fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
        assert!(!f.install.join("plugin/due/hooks").exists());
        report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
        assert_eq!(read_json(&path), original);
    }

    let f = Fixture::new();
    let path = f.create_codex_home().join("hooks.json");
    report(&f.run(&["--hook"]), 0, "installed");
    let mut edited = read_json(&path);
    edited["hooks"]["SessionStart"][0]["matcher"] = serde_json::json!("resume");
    let bytes = serde_json::to_vec(&edited).unwrap();
    fs::write(&path, &bytes).unwrap();
    let status = report(&f.status(&[]), 0, "reported");
    assert_eq!(host(&status, "codex")["hook"], false);
    report(&f.uninstall(&[]), 0, "uninstalled");
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn unrecorded_optional_package_files_are_refused() {
    for name in ["plugin/due/.mcp.json", "plugin/due/hooks/hooks.json"] {
        let f = Fixture::new();
        report(&f.run(&[]), 0, "installed");
        let marker = f.install.join(".due-install.json");
        let mut previous: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        previous.as_object_mut().unwrap().remove("bundle");
        fs::write(marker, serde_json::to_vec(&previous).unwrap()).unwrap();
        let status = report(&f.status(&[]), 0, "reported");
        for name in ["claude", "codex"] {
            assert_eq!(host(&status, name)["mcp"], false);
            assert_eq!(host(&status, name)["hook"], false);
        }
        let unrecorded = f.install.join(name);
        fs::create_dir_all(unrecorded.parent().unwrap()).unwrap();
        fs::write(&unrecorded, "{}").unwrap();
        let calls = fs::read(&f.calls).unwrap();
        report(&f.run(&[]), 1, "not_ready");
        report(&f.uninstall(&[]), 1, "not_ready");
        assert_eq!(fs::read(&f.calls).unwrap(), calls);
        assert_eq!(fs::read_to_string(&unrecorded).unwrap(), "{}");
    }
}

#[cfg(any(not(feature = "mcp-stdio"), not(feature = "recall")))]
#[test]
fn optional_integrations_require_their_cli_features() {
    let f = Fixture::new();
    for (flag, command, available) in [
        ("--mcp", "due mcp", cfg!(feature = "mcp-stdio")),
        ("--hook", "due recall", cfg!(feature = "recall")),
    ] {
        if available {
            continue;
        }
        for flags in [vec![flag], vec![flag, "--dry-run"]] {
            let value = report(&f.run(&flags), 1, "not_ready");
            assert!(
                value["error"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("This build has no {command}"))
            );
            assert!(value["plan"].is_null());
            assert!(!f.install.exists() && !f.calls.exists());
            assert!(!f.temp.path().join("home/.codex").exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn uninstall_dry_run_changes_nothing_and_starts_no_host() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let calls = fs::read(&f.calls).unwrap();
    let value = report(&f.uninstall(&["--dry-run"]), 0, "planned");
    assert_eq!(value["plan"]["ready"], true);
    assert!(value["plan"].get("binary").is_none());
    let commands = value["plan"]["commands"].as_array().unwrap();
    let actions: Vec<_> = commands
        .iter()
        .map(|command| {
            format!(
                "{}:{}",
                command["host"].as_str().unwrap(),
                command["action"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        actions,
        [
            "claude:inspect_marketplace",
            "claude:inspect_plugins",
            "claude:uninstall",
            "claude:remove_marketplace",
            "codex:inspect_marketplace",
            "codex:inspect_plugins",
            "codex:uninstall",
            "codex:remove_marketplace",
        ]
    );
    assert_eq!(
        commands[2]["args"],
        serde_json::json!([
            "plugin",
            "uninstall",
            "due@due-local",
            "--json",
            "--scope",
            "user"
        ])
    );
    assert_eq!(
        commands[3]["args"],
        serde_json::json!([
            "plugin",
            "marketplace",
            "remove",
            "due-local",
            "--json",
            "--scope",
            "user"
        ])
    );
    assert_eq!(
        commands[5]["args"],
        serde_json::json!(["plugin", "list", "--marketplace", "due-local", "--json"])
    );
    assert_eq!(
        commands[6]["args"],
        serde_json::json!(["plugin", "remove", "due@due-local", "--json"])
    );
    assert_eq!(
        commands[7]["args"],
        serde_json::json!(["plugin", "marketplace", "remove", "due-local", "--json"])
    );
    assert_eq!(
        value["plan"]["files"].as_array().unwrap().len(),
        due_skills::files().count() + 6
    );
    assert!(
        value["plan"]["files"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                f.install.join("plugin/due/skills/sessions/SKILL.md")
            ))
    );
    for name in ["claude", "codex"] {
        assert_eq!(host(&value, name)["plugin"], "planned");
        assert_eq!(host(&value, name)["marketplace"], "planned");
    }
    assert_eq!(value["directory"]["status"], "would_remove");
    assert!(value["files_removed"].as_array().unwrap().is_empty());
    assert_eq!(fs::read(&f.calls).unwrap(), calls);
    assert!(f.install.join(".due-install.json").exists());
    assert!(f.native_state("installed-claude") && f.native_state("market-codex"));

    // A single host is previewed against the hosts the directory records.
    let value = report(
        &f.uninstall(&["--dry-run", "--host", "codex"]),
        0,
        "planned",
    );
    assert_eq!(value["plan"]["commands"].as_array().unwrap().len(), 4);
    assert!(value["plan"]["files"].as_array().unwrap().is_empty());
    assert_eq!(value["directory"]["status"], "would_keep");
    assert!(
        value["directory"]["reason"]
            .as_str()
            .unwrap()
            .contains("claude")
    );
    assert_eq!(fs::read(&f.calls).unwrap(), calls);
}

#[cfg(unix)]
fn previous_two_skill_package() -> Fixture {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    fs::write(
        f.install.join("plugin/due/plugin.json"),
        include_bytes!("../../../plugin/due/plugin.json"),
    )
    .unwrap();
    let skills = f.install.join("plugin/due/skills");
    for entry in fs::read_dir(skills).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "delegate" {
            fs::remove_dir_all(entry.path().join("references")).unwrap();
        } else if entry.file_name() != "work-loop" {
            fs::remove_dir_all(entry.path()).unwrap();
        }
    }
    f
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    all(
        feature = "mcp-stdio",
        feature = "recall",
        feature = "pilot",
        feature = "rpc"
    ),
    ignore = "this build includes every skill file, so there is no larger package to downgrade"
)]
fn reinstall_removes_skill_files_from_a_larger_build() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let paths: Vec<_> = due_skills::disabled_paths()
        .map(|p| f.install.join(p))
        .collect();
    for path in &paths {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "previously installed").unwrap();
    }
    let plan = report(&f.run(&["--dry-run"]), 0, "planned");
    assert_eq!(plan["plan"]["files_removed"], serde_json::json!(paths));
    report(&f.run(&[]), 0, "installed");
    for path in paths {
        assert!(!path.exists());
        if path.ends_with("SKILL.md") {
            assert!(!path.parent().unwrap().exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn previous_two_skill_package_is_reported_as_an_update_and_can_be_removed() {
    let f = previous_two_skill_package();
    let status = report(&f.status(&[]), 0, "reported");
    assert_eq!(status["package"]["state"], "present");
    assert_eq!(status["package"]["update_available"], true);
    assert!(status["package"]["error"].is_null());
    let text = f
        .plugin_command("status", "text", &f.host, &f.codex_host)
        .capture()
        .unwrap();
    assert!(text.status.success());
    assert!(String::from_utf8(text.stdout).unwrap().lines().any(|line| {
        line.starts_with("Package: present at ") && line.ends_with(", update available")
    }));
    let preview = report(&f.uninstall(&["--dry-run"]), 0, "planned");
    assert_eq!(preview["update_available"], true);
    assert!(
        preview["plan"]["files"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(f.install.join("plugin/due/plugin.json")))
    );
    assert_eq!(preview["plan"]["files"].as_array().unwrap().len(), 9);
    let text = f
        .plugin_command("uninstall", "text", &f.host, &f.codex_host)
        .arg("--dry-run")
        .capture()
        .unwrap();
    assert!(text.status.success());
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .lines()
            .any(|line| line == "This package predates some of the bundled files.")
    );
    let removed = report(&f.uninstall(&[]), 0, "uninstalled");
    assert_eq!(removed["update_available"], true);
    assert_eq!(removed["files_removed"].as_array().unwrap().len(), 9);
    assert_eq!(removed["directory"]["status"], "removed");
    assert!(!f.install.exists());
}

#[cfg(unix)]
#[test]
fn install_upgrades_a_two_skill_package_to_the_current_tree() {
    let f = previous_two_skill_package();
    report(&f.run(&[]), 0, "installed");
    for file in due_skills::files() {
        assert!(
            f.install.join(file.package_path).is_file(),
            "{}",
            file.path()
        );
    }
    let status = report(&f.status(&[]), 0, "reported");
    assert_eq!(status["package"]["update_available"], false);
}

#[cfg(unix)]
#[test]
fn uninstall_removes_both_hosts_and_the_managed_directory_and_is_repeatable() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let before = f.calls().len();
    let value = report(&f.uninstall(&[]), 0, "uninstalled");
    for name in ["claude", "codex"] {
        assert_eq!(host(&value, name)["plugin"], "removed");
        assert_eq!(host(&value, name)["marketplace"], "removed");
        assert!(host(&value, name)["error"].is_null());
    }
    assert_eq!(value["completed_steps"].as_array().unwrap().len(), 8);
    assert!(value["skipped_steps"].as_array().unwrap().is_empty());
    assert!(value["failed_steps"].as_array().unwrap().is_empty());
    assert_eq!(value["directory"]["status"], "removed");
    assert_eq!(
        value["files_removed"].as_array().unwrap().len(),
        due_skills::files().count() + 6
    );
    assert!(
        value["files_removed"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                f.install.join("plugin/due/skills/sessions/SKILL.md")
            ))
    );
    assert!(!f.install.exists());
    for state in [
        "installed-claude",
        "installed-codex",
        "market-claude",
        "market-codex",
    ] {
        assert!(!f.native_state(state), "{state} remains");
    }
    // Only native plugin commands ran, with the planned arguments.
    let calls = f.calls();
    let removal = &calls[before..];
    assert_eq!(removal.len(), 8);
    assert!(removal.iter().all(|call| call[0] == "plugin"));
    assert_eq!(removal[2][1], "uninstall");
    assert_eq!(removal[6][1], "remove");

    // With nothing left, the hosts are inspected and no removal command runs.
    let again = report(&f.uninstall(&[]), 0, "uninstalled");
    for name in ["claude", "codex"] {
        assert_eq!(host(&again, name)["plugin"], "absent");
        assert_eq!(host(&again, name)["marketplace"], "absent");
    }
    assert_eq!(again["skipped_steps"].as_array().unwrap().len(), 4);
    assert_eq!(again["directory"]["status"], "absent");
    assert!(
        f.calls()[before + 8..]
            .iter()
            .all(|call| call.contains(&"list".to_owned()))
    );
    assert!(!f.install.exists());
}

#[cfg(unix)]
#[test]
fn single_host_uninstall_keeps_the_directory_while_another_host_uses_it() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let value = report(&f.uninstall(&["--host", "claude"]), 0, "uninstalled");
    assert_eq!(value["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(host(&value, "claude")["plugin"], "removed");
    assert_eq!(value["directory"]["status"], "kept");
    assert!(
        value["directory"]["reason"]
            .as_str()
            .unwrap()
            .contains("codex")
    );
    assert_eq!(f.recorded_hosts(), serde_json::json!(["codex"]));
    assert!(
        f.install
            .join("plugin/due/skills/delegate/SKILL.md")
            .exists()
    );
    assert!(!f.native_state("installed-claude") && !f.native_state("market-claude"));
    assert!(f.native_state("installed-codex") && f.native_state("market-codex"));
    assert!(!f.install.join(".due-init.lock").exists());

    // The last recorded host takes the directory with it.
    let value = report(&f.uninstall(&["--host", "codex"]), 0, "uninstalled");
    assert_eq!(value["directory"]["status"], "removed");
    assert!(!f.install.exists());

    // A directory installed for one host is removed with that host.
    let f = Fixture::new();
    let output = f
        .command_with(&f.host, Path::new("/missing/codex"))
        .args(["--host", "claude"])
        .capture()
        .unwrap();
    report(&output, 0, "installed");
    assert_eq!(f.recorded_hosts(), serde_json::json!(["claude"]));
    let output = f
        .plugin_command("uninstall", "json", &f.host, Path::new("/missing/codex"))
        .args(["--host", "claude"])
        .capture()
        .unwrap();
    let value = report(&output, 0, "uninstalled");
    assert_eq!(value["directory"]["status"], "removed");
    assert!(!f.install.exists());

    // Metadata written before host tracking cannot justify a single-host removal.
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    fs::write(
        f.install.join(".due-install.json"),
        r#"{"format_version":1,"managed_by":"due","cli_version":"0.1.0"}"#,
    )
    .unwrap();
    let value = report(&f.uninstall(&["--host", "claude"]), 0, "uninstalled");
    assert_eq!(value["directory"]["status"], "kept");
    assert!(
        value["directory"]["reason"]
            .as_str()
            .unwrap()
            .contains("uninstall both hosts")
    );
    assert!(f.recorded_hosts().is_null());
    let value = report(&f.uninstall(&[]), 0, "uninstalled");
    assert_eq!(host(&value, "claude")["plugin"], "absent");
    assert_eq!(host(&value, "codex")["plugin"], "removed");
    assert_eq!(value["directory"]["status"], "removed");
    assert!(!f.install.exists());
}

#[cfg(unix)]
#[test]
fn failing_host_is_reported_and_does_not_stop_the_other_host() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let value = report(
        &f.plugin("uninstall")
            .env("DUE_PLUGIN_FAIL", "uninstall")
            .capture()
            .unwrap(),
        1,
        "partial_uninstall",
    );
    let claude = host(&value, "claude");
    assert_eq!(claude["plugin"], "failed");
    assert_eq!(claude["marketplace"], "not_attempted");
    assert!(claude["error"].as_str().unwrap().contains("failed"));
    let codex = host(&value, "codex");
    assert_eq!(codex["plugin"], "removed");
    assert_eq!(codex["marketplace"], "removed");
    assert!(codex["error"].is_null());
    let failed = value["failed_steps"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["command"]["host"], "claude");
    assert_eq!(failed[0]["command"]["action"], "uninstall");
    assert_eq!(failed[0]["exit_code"], 7);
    assert!(
        failed[0]["stderr"]
            .as_str()
            .unwrap()
            .contains("synthetic setup failure")
    );
    assert!(value["error"].as_str().unwrap().contains("re-running"));
    // The failed host keeps its registration and the package it points at.
    assert_eq!(value["directory"]["status"], "kept");
    assert!(value["files_removed"].as_array().unwrap().is_empty());
    assert!(
        f.install
            .join("plugin/due/skills/delegate/SKILL.md")
            .exists()
    );
    assert_eq!(f.recorded_hosts(), serde_json::json!(["claude"]));
    assert!(f.native_state("installed-claude") && f.native_state("market-claude"));
    assert!(!f.native_state("installed-codex") && !f.native_state("market-codex"));
    assert!(!f.install.join(".due-init.lock").exists());

    let text = f
        .plugin_command("uninstall", "text", &f.host, &f.codex_host)
        .env("DUE_PLUGIN_FAIL", "uninstall")
        .capture()
        .unwrap();
    assert_eq!(text.status.code(), Some(1));
    let text = String::from_utf8(text.stdout).unwrap();
    for line in [
        "Plugin removal: partial_uninstall",
        "claude: plugin failed, marketplace not_attempted",
        "codex: plugin absent, marketplace absent",
        "Directory: kept (a selected host was not fully uninstalled)",
        "synthetic setup failure",
    ] {
        assert!(text.contains(line), "missing {line:?} in {text}");
    }

    let value = report(&f.uninstall(&[]), 0, "uninstalled");
    assert_eq!(host(&value, "claude")["plugin"], "removed");
    assert_eq!(value["directory"]["status"], "removed");
    assert!(!f.install.exists());
}

#[cfg(unix)]
#[test]
fn uninstall_leaves_foreign_marketplaces_and_unmanaged_directories_alone() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let before = f.calls().len();
    let value = report(
        &f.plugin("uninstall")
            .env("DUE_PLUGIN_CONFLICT", "1")
            .capture()
            .unwrap(),
        1,
        "partial_uninstall",
    );
    for name in ["claude", "codex"] {
        let result = host(&value, name);
        assert_eq!(result["plugin"], "not_attempted");
        assert_eq!(result["marketplace"], "not_attempted");
        let error = result["error"].as_str().unwrap();
        assert!(error.contains("another location"), "{error}");
        assert!(error.contains("/different/native/marketplace"), "{error}");
    }
    // Each host stopped at its first read-only listing.
    assert_eq!(f.calls().len(), before + 2);
    assert_eq!(value["directory"]["status"], "kept");
    assert!(f.native_state("installed-claude") && f.native_state("market-codex"));
    assert!(f.install.join(".due-install.json").exists());

    // A lock held by another plugin command stops removal before any host starts.
    fs::write(f.install.join(".due-init.lock"), "active installer").unwrap();
    let value = report(&f.uninstall(&[]), 1, "not_ready");
    assert!(value["error"].as_str().unwrap().contains("lock"));
    assert_eq!(f.calls().len(), before + 2);
    assert!(f.install.join(".due-init.lock").exists());

    let f = Fixture::new();
    fs::create_dir(&f.install).unwrap();
    let canary = f.install.join("personal.txt");
    fs::write(&canary, "keep").unwrap();
    for dry in [false, true] {
        let args: &[&str] = if dry { &["--dry-run"] } else { &[] };
        let value = report(&f.uninstall(args), 1, "not_ready");
        assert_eq!(value["plan"]["ready"], false);
        assert!(
            value["plan"]["issues"][0]
                .as_str()
                .unwrap()
                .contains("unmanaged")
        );
        assert_eq!(fs::read_to_string(&canary).unwrap(), "keep");
        assert!(!f.calls.exists());
    }

    // An entry Due did not write stops removal of an otherwise managed directory.
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    let before = f.calls().len();
    let note = f.install.join("plugin/due/notes.txt");
    fs::write(&note, "keep").unwrap();
    report(&f.uninstall(&[]), 1, "not_ready");
    assert_eq!(fs::read_to_string(&note).unwrap(), "keep");
    assert_eq!(f.calls().len(), before);
}

#[test]
fn uninstall_missing_host_reports_not_ready_without_processes() {
    let f = Fixture::new();
    for dry in [false, true] {
        let mut cmd = f.plugin_command("uninstall", "json", &f.host, Path::new("/missing/codex"));
        if dry {
            cmd.arg("--dry-run");
        }
        let value = report(&cmd.capture().unwrap(), 1, "not_ready");
        assert_eq!(value["plan"]["ready"], false);
        assert!(
            value["plan"]["issues"][0]
                .as_str()
                .unwrap()
                .contains("codex CLI is unavailable")
        );
        assert!(value["hosts"].as_array().unwrap().is_empty());
        assert!(!f.calls.exists());
    }
}

#[cfg(unix)]
#[test]
fn status_reports_each_host_and_the_package_without_changes() {
    let f = Fixture::new();
    let value = report(&f.status(&[]), 0, "reported");
    assert_eq!(value["bundled_version"], env!("CARGO_PKG_VERSION"));
    assert_package_version(&value["expected_version"]);
    for name in ["claude", "codex"] {
        let result = host(&value, name);
        assert_eq!(result["state"], "not_installed");
        assert!(result["version"].is_null());
        assert_eq!(result["marketplace"], "absent");
    }
    assert_eq!(value["package"]["state"], "absent");
    assert_eq!(value["package"]["install_dir"], f.install.to_str().unwrap());
    assert!(!f.install.exists());
    assert_eq!(fs::read_dir(f.temp.path().join("tmp")).unwrap().count(), 0);

    report(&f.run(&[]), 0, "installed");
    let before = f.calls().len();
    let value = report(&f.status(&[]), 0, "reported");
    let claude = host(&value, "claude");
    assert_eq!(claude["state"], "installed");
    assert_eq!(claude["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(claude["enabled"], true);
    assert_eq!(claude["marketplace"], "registered");
    assert_eq!(claude["marketplace_path"], f.install.to_str().unwrap());
    let codex = host(&value, "codex");
    assert_eq!(codex["state"], "installed");
    assert_eq!(codex["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(codex["enabled"], false);
    assert_eq!(codex["marketplace"], "registered");
    assert_eq!(value["package"]["state"], "present");
    assert_eq!(value["package"]["update_available"], false);
    assert_eq!(value["package"]["version"], value["expected_version"]);
    assert_eq!(value["package"]["cli_version"], env!("CARGO_PKG_VERSION"));
    // Status starts only the hosts' listing commands.
    let calls = f.calls();
    assert_eq!(calls.len(), before + 4);
    for call in &calls[before..] {
        assert!(
            call.ends_with(&["list".into(), "--json".into()])
                || call.ends_with(&[
                    "list".into(),
                    "--marketplace".into(),
                    "due-local".into(),
                    "--json".into()
                ]),
            "{call:?}"
        );
    }
    assert!(!f.install.join(".due-init.lock").exists());

    let text = f
        .plugin_command("status", "text", &f.host, &f.codex_host)
        .capture()
        .unwrap();
    assert_eq!(text.status.code(), Some(0));
    let text = String::from_utf8(text.stdout).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let expected = value["expected_version"].as_str().unwrap();
    for line in [
        format!("Plugin status: reported (this due bundles plugin {version})"),
        format!("claude: installed {version}, enabled; marketplace registered"),
        format!("codex: installed {version}, disabled; marketplace registered"),
        format!("plugin {expected}, written by due {version}"),
    ] {
        assert!(text.contains(&line), "missing {line:?} in {text}");
    }

    // One host selected: the other is neither required nor started.
    let before = f.calls().len();
    let output = f
        .plugin_command(
            "status",
            "json",
            Path::new("/missing/claude"),
            &f.codex_host,
        )
        .args(["--host", "codex"])
        .capture()
        .unwrap();
    let value = report(&output, 0, "reported");
    assert_eq!(value["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(host(&value, "codex")["state"], "installed");
    assert_eq!(f.calls().len(), before + 2);
}

#[cfg(unix)]
#[test]
fn skills_only_install_ignores_the_executable_path() {
    let mut f = Fixture::with_binary_directory("Cellar/due/1.2.3/bin");
    let setup = report(&f.run(&[]), 0, "installed");
    assert!(setup["plan"].get("binary_warning").is_none());
    let status = report(&f.status(&["--dry-run"]), 0, "planned");
    assert!(status["package"].get("binary_warning").is_none());
    let stable = f.temp.path().join("due");
    fs::rename(&f.binary, &stable).unwrap();
    f.binary = stable;
    let moved = report(&f.status(&["--dry-run"]), 0, "planned");
    assert_eq!(moved["expected_version"], status["package"]["version"]);
    assert_eq!(moved["package"]["update_available"], false);
}

#[cfg(all(unix, feature = "mcp-stdio"))]
#[test]
fn status_compares_versions_after_relocation_and_warns_about_the_installed_path() {
    let mut f = Fixture::with_binary_directory("Cellar/due/1.2.3/bin");
    let setup = report(&f.run(&["--mcp"]), 0, "installed");
    let warning = &setup["plan"]["binary_warning"];
    assert!(warning.as_str().unwrap().contains("Cellar/due/1.2.3"));
    let status = report(&f.status(&["--dry-run"]), 0, "planned");
    let installed = &status["package"]["version"];
    assert_package_version(installed);
    assert_eq!(status["package"]["update_available"], false);
    let stable = f.temp.path().join("due");
    fs::rename(&f.binary, &stable).unwrap();
    f.binary = stable;
    let moved = report(&f.status(&["--dry-run"]), 0, "planned");
    assert_eq!(moved["package"]["version"], *installed);
    assert_package_version(&moved["expected_version"]);
    assert_ne!(moved["expected_version"], *installed);
    assert_eq!(moved["package"]["update_available"], true);
    assert_eq!(moved["package"]["binary_warning"], *warning);
    let setup = report(&f.run(&["--mcp"]), 0, "installed");
    assert!(setup["plan"].get("binary_warning").is_none());
    let updated = report(&f.status(&["--dry-run"]), 0, "planned");
    assert_eq!(updated["package"]["version"], moved["expected_version"]);
    assert_eq!(updated["package"]["update_available"], false);
    assert!(updated["package"].get("binary_warning").is_none());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn status_recognizes_the_versioned_binary_in_legacy_hook_only_installs() {
    for host in ["claude", "codex"] {
        let f = Fixture::with_binary_directory("Cellar/due/1.2.3/due bin '");
        f.create_codex_home();
        let setup = report(&f.run(&["--host", host, "--hook"]), 0, "installed");
        let marker = f.install.join(".due-install.json");
        let mut legacy = read_json(&marker);
        legacy
            .as_object_mut()
            .unwrap()
            .remove("claude_hook_version");
        if let Some(record) = legacy["codex_hook"].as_object_mut() {
            record.remove("cli_version");
        }
        fs::write(&marker, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let status = report(&f.status(&["--host", host, "--dry-run"]), 0, "planned");
        assert_eq!(
            status["package"]["binary_warning"],
            setup["plan"]["binary_warning"]
        );
    }
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn codex_only_reinstall_hashes_and_checks_the_retained_claude_hook() {
    let mut f = Fixture::with_binary_directory("Cellar/due/1.2.3/bin");
    f.create_codex_home();
    let setup = report(&f.run(&["--hook"]), 0, "installed");
    let stable = f.temp.path().join("due");
    fs::rename(&f.binary, &stable).unwrap();
    f.binary = stable;
    report(&f.run(&["--host", "codex", "--hook"]), 0, "installed");
    let partial = report(&f.status(&["--dry-run"]), 0, "planned");
    assert_eq!(
        partial["package"]["binary_warning"],
        setup["plan"]["binary_warning"]
    );
    assert_ne!(partial["package"]["version"], partial["expected_version"]);
    assert_eq!(partial["package"]["update_available"], true);
    report(&f.run(&["--hook"]), 0, "installed");
    let complete = report(&f.status(&["--dry-run"]), 0, "planned");
    assert_eq!(complete["package"]["version"], partial["expected_version"]);
    assert_eq!(complete["package"]["update_available"], false);
    assert!(complete["package"].get("binary_warning").is_none());
}

#[cfg(all(unix, feature = "recall"))]
#[test]
fn single_host_reinstalls_remember_the_other_hooks_writing_version() {
    for host in ["claude", "codex"] {
        let mut f = Fixture::with_binary_directory("tools/due-0.1.9/bin");
        f.create_codex_home();
        report(&f.run(&["--hook"]), 0, "installed");
        // Model a legacy marker where cli_version was the only version field.
        let marker = f.install.join(".due-install.json");
        let mut old = read_json(&marker);
        old["cli_version"] = "0.1.9".into();
        old.as_object_mut().unwrap().remove("claude_hook_version");
        old["codex_hook"]
            .as_object_mut()
            .unwrap()
            .remove("cli_version");
        fs::write(&marker, serde_json::to_vec(&old).unwrap()).unwrap();

        let stable = f.temp.path().join("due");
        fs::rename(&f.binary, &stable).unwrap();
        f.binary = stable;
        for _ in 0..2 {
            let setup = report(&f.run(&["--host", host, "--hook"]), 0, "installed");
            let warning = &setup["plan"]["binary_warning"];
            assert!(warning.as_str().unwrap().contains("tools/due-0.1.9/bin"));
            let status = report(&f.status(&["--dry-run"]), 0, "planned");
            assert_eq!(status["package"]["binary_warning"], *warning);
            assert_eq!(status["package"]["update_available"], true);
        }
        report(&f.run(&["--hook"]), 0, "installed");
        let status = report(&f.status(&["--dry-run"]), 0, "planned");
        assert!(status["package"].get("binary_warning").is_none());
        assert_eq!(status["package"]["update_available"], false);
    }
}

#[cfg(unix)]
#[test]
fn status_reports_unavailable_hosts_foreign_marketplaces_and_failed_inspection() {
    let f = Fixture::new();
    report(&f.run(&[]), 0, "installed");
    // A host CLI that is not installed is a state, not a failure.
    let output = f
        .plugin_command("status", "json", &f.host, Path::new("/missing/codex"))
        .capture()
        .unwrap();
    let value = report(&output, 0, "reported");
    assert_eq!(host(&value, "claude")["state"], "installed");
    let codex = host(&value, "codex");
    assert_eq!(codex["state"], "unavailable");
    assert_eq!(codex["executable"], "/missing/codex");
    assert_eq!(codex["marketplace"], "unknown");

    let value = report(
        &f.plugin("status")
            .env("DUE_PLUGIN_CONFLICT", "1")
            .capture()
            .unwrap(),
        0,
        "reported",
    );
    for name in ["claude", "codex"] {
        let result = host(&value, name);
        assert_eq!(result["state"], "installed");
        assert_eq!(result["marketplace"], "elsewhere");
        assert_eq!(result["marketplace_path"], "/different/native/marketplace");
    }

    for (setting, value) in [
        ("DUE_PLUGIN_BAD_PLUGINS", "1"),
        ("DUE_PLUGIN_BAD_LIST", "1"),
        ("DUE_PLUGIN_FAIL", "list"),
    ] {
        let value = report(
            &f.plugin("status").env(setting, value).capture().unwrap(),
            1,
            "incomplete",
        );
        for name in ["claude", "codex"] {
            let result = host(&value, name);
            assert!(!result["error"].as_str().unwrap().is_empty(), "{setting}");
            if setting == "DUE_PLUGIN_BAD_LIST" {
                assert_eq!(result["state"], "installed");
                assert_eq!(result["marketplace"], "unknown");
            } else {
                assert_eq!(result["state"], "unknown");
            }
        }
        if setting == "DUE_PLUGIN_FAIL" {
            assert!(
                host(&value, "claude")["error"]
                    .as_str()
                    .unwrap()
                    .contains("synthetic setup failure")
            );
        }
    }

    // A directory Due does not manage is reported, not rejected.
    let f = Fixture::new();
    fs::create_dir(&f.install).unwrap();
    fs::write(f.install.join("personal.txt"), "keep").unwrap();
    let value = report(&f.status(&[]), 0, "reported");
    assert_eq!(value["package"]["state"], "unmanaged");
    assert!(
        value["package"]["error"]
            .as_str()
            .unwrap()
            .contains("unmanaged")
    );
    let output = Command::new(&f.binary)
        .env_clear()
        .env("PATH", "")
        .args(["plugin", "status", "--output", "json", "--install-dir", "/"])
        .capture()
        .unwrap();
    let value = report(&output, 1, "not_ready");
    assert!(value["hosts"].as_array().unwrap().is_empty());
    assert!(value["package"].is_null());
}
