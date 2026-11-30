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
        let temp = tempfile::tempdir().unwrap();
        let binary = temp
            .path()
            .join(format!("due{}", std::env::consts::EXE_SUFFIX));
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

#[test]
fn relocated_dry_run_is_write_free_and_starts_no_host() {
    let f = Fixture::new();
    let value = report(&f.run(&["--dry-run"]), 0, "planned");
    assert_eq!(value["plan"]["ready"], true);
    assert_eq!(value["plan"]["commands"].as_array().unwrap().len(), 8);
    assert_eq!(value["plan"]["files"].as_array().unwrap().len(), 10);
    assert!(
        value["plan"]["files"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                f.install.join("plugin/due/skills/recall/SKILL.md")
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
    assert_eq!(value["files_written"].as_array().unwrap().len(), 10);
    let plugin = f.install.join("plugin/due");
    assert_eq!(
        fs::read(plugin.join("plugin.json")).unwrap(),
        include_bytes!("../../../plugin/due/plugin.json")
    );
    assert_eq!(
        fs::read(plugin.join("skills/delegate/SKILL.md")).unwrap(),
        include_bytes!("../../../plugin/due/skills/delegate/SKILL.md")
    );
    assert_eq!(
        fs::read(plugin.join("skills/work-loop/SKILL.md")).unwrap(),
        include_bytes!("../../../plugin/due/skills/work-loop/SKILL.md")
    );
    assert_eq!(
        fs::read(plugin.join("skills/recall/SKILL.md")).unwrap(),
        include_bytes!("../../../plugin/due/skills/recall/SKILL.md")
    );
    for file in [
        "plugin.json",
        ".claude-plugin/plugin.json",
        ".codex-plugin/plugin.json",
    ] {
        let manifest: Value =
            serde_json::from_slice(&fs::read(plugin.join(file)).unwrap()).unwrap();
        assert_eq!(manifest["name"], "due");
        assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
    }
    let portable: Value =
        serde_json::from_slice(&fs::read(plugin.join("plugin.json")).unwrap()).unwrap();
    let codex: Value =
        serde_json::from_slice(&fs::read(plugin.join(".codex-plugin/plugin.json")).unwrap())
            .unwrap();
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
    assert_eq!(value["files_written"].as_array().unwrap().len(), 10);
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
    // Updating from the one-shot package must refresh all portable/native
    // metadata without reinstalling or replacing the marketplace identity.
    let marker = f.install.join(".due-install.json");
    fs::write(
        &marker,
        r#"{"format_version":1,"managed_by":"due","cli_version":"0.1.0"}"#,
    )
    .unwrap();
    for name in [
        "plugin/due/plugin.json",
        "plugin/due/.claude-plugin/plugin.json",
        "plugin/due/.codex-plugin/plugin.json",
    ] {
        let path = f.install.join(name);
        let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        manifest["version"] = Value::String("0.1.0".into());
        fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }
    let again = report(&f.run(&[]), 0, "installed");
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
        "plugin/due/plugin.json",
        "plugin/due/.claude-plugin/plugin.json",
        "plugin/due/.codex-plugin/plugin.json",
    ] {
        let manifest: Value =
            serde_json::from_slice(&fs::read(f.install.join(name)).unwrap()).unwrap();
        assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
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
        Some("{\"format_version\":2,\"managed_by\":\"due\",\"cli_version\":\"0.1.0\"}"),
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
            "no model work",
        ];
        if subcommand != "status" {
            words.push("--dry-run");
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
    // Status changes nothing, so it has no preview mode.
    assert_eq!(f.status(&["--dry-run"]).status.code(), Some(2));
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
    assert_eq!(value["files_written"].as_array().unwrap().len(), 10);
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
    assert_eq!(value["plan"]["files"].as_array().unwrap().len(), 10);
    assert!(
        value["plan"]["files"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                f.install.join("plugin/due/skills/recall/SKILL.md")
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
    let skill_dir = f.install.join("plugin/due/skills/recall");
    fs::remove_file(skill_dir.join("SKILL.md")).unwrap();
    fs::remove_dir(skill_dir).unwrap();
    f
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
fn install_upgrades_a_two_skill_package_to_all_three_skills() {
    let f = previous_two_skill_package();
    report(&f.run(&[]), 0, "installed");
    let skills = f.install.join("plugin/due/skills");
    for name in ["delegate", "work-loop", "recall"] {
        assert!(skills.join(name).join("SKILL.md").is_file(), "{name}");
    }
    assert_eq!(fs::read_dir(skills).unwrap().count(), 3);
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
    assert_eq!(value["files_removed"].as_array().unwrap().len(), 10);
    assert!(
        value["files_removed"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                f.install.join("plugin/due/skills/recall/SKILL.md")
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
    assert_eq!(value["package"]["version"], env!("CARGO_PKG_VERSION"));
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
    for line in [
        format!("Plugin status: reported (this due bundles plugin {version})"),
        format!("claude: installed {version}, enabled; marketplace registered"),
        format!("codex: installed {version}, disabled; marketplace registered"),
        format!("plugin {version}, written by due {version}"),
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
