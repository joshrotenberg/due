use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use crate::{
    Access, CodexReportedPolicy, NativePolicy, Provider, WorkerLaunchReport, access,
    deny::DenyRules,
    result::{ErrorKind, RunError},
};

const MCP_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MCP_PROBE_OUTPUT: u64 = 1024 * 1024;

pub(crate) struct Launch {
    pub args: Vec<String>,
    pub vars: Option<BTreeMap<String, String>>,
    pub report: Arc<WorkerLaunchReport>,
    pub reported_policy: Option<Arc<CodexReportedPolicy>>,
}

impl Launch {
    pub fn inherited(child_depth: u64) -> Self {
        Self {
            args: Vec::new(),
            vars: None,
            report: Arc::new(WorkerLaunchReport {
                env: access::inherited_env(std::env::vars_os(), child_depth),
                deny_files: Vec::new(),
                native_policy: None,
            }),
            reported_policy: None,
        }
    }

    pub fn resolve(
        provider: Provider,
        mode: Option<Access>,
        cwd: &Path,
        binary: Option<&Path>,
        managed_settings: Option<&Path>,
        child_depth: u64,
    ) -> Result<Self, RunError> {
        let Some(mode) = mode else {
            return Ok(Self::inherited(child_depth));
        };
        let parent: Vec<_> = std::env::vars_os().collect();
        let (mut args, deny_files, mut policy) = match provider {
            Provider::Claude => {
                let denies = DenyRules::for_claude(cwd, &parent, managed_settings)?;
                let (args, sandbox_enabled) =
                    access::resident_claude_args(mode, cwd, &denies.rules)?;
                let policy = NativePolicy::Claude {
                    permission_mode: access::CLAUDE_PERMISSION_MODE,
                    sandbox_enabled,
                };
                (args, denies.files, policy)
            }
            Provider::Codex => (
                access::resident_codex_args(mode),
                Vec::new(),
                NativePolicy::Codex {
                    sandbox_mode: access::codex_sandbox(mode),
                    approval_policy: access::CODEX_APPROVAL_POLICY,
                    mcp_servers_disabled: 0,
                },
            ),
        };
        let child = access::child_env(
            provider,
            parent,
            &[],
            access::ChildEnvMode::Run(crate::types::EnvMode::Filter),
            child_depth,
        );
        if let NativePolicy::Codex {
            mcp_servers_disabled,
            ..
        } = &mut policy
        {
            *mcp_servers_disabled = disable_codex_mcp(binary, cwd, &child.vars, &mut args)?;
        }
        Ok(Self {
            args,
            vars: Some(child.vars),
            report: Arc::new(WorkerLaunchReport {
                env: child.changes,
                deny_files,
                native_policy: Some(policy),
            }),
            reported_policy: None,
        })
    }
}

/// The Codex app server has no flag to ignore user configuration, so it starts
/// every MCP server the user and trusted project layers configure. Ask Codex
/// for its merged list under the same arguments, environment and directory,
/// and turn off each enabled server by name. Naming a server Codex does not
/// know fails its configuration load, so Due never guesses names.
fn disable_codex_mcp(
    binary: Option<&Path>,
    cwd: &Path,
    vars: &BTreeMap<String, String>,
    args: &mut Vec<String>,
) -> Result<usize, RunError> {
    // Mirrors codex-wrapper: without an explicit binary it resolves `codex` on
    // Due's PATH. When that fails nothing starts, so there is nothing to turn off.
    let binary = match binary {
        Some(binary) => binary.to_path_buf(),
        None => match which::which("codex") {
            Ok(binary) => binary,
            Err(_) => return Ok(0),
        },
    };
    let fail = |detail: String| {
        RunError::new(
            ErrorKind::Configuration,
            format!("cannot list the Codex MCP servers to turn off under --access: {detail}"),
        )
    };
    let listed = list_codex_mcp(&binary, cwd, vars, args).map_err(fail)?;
    let names = enabled_mcp_servers(&listed).map_err(fail)?;
    for name in &names {
        args.extend(["-c".to_owned(), format!("mcp_servers.{name}.enabled=false")]);
    }
    Ok(names.len())
}

fn list_codex_mcp(
    binary: &Path,
    cwd: &Path,
    vars: &BTreeMap<String, String>,
    args: &[String],
) -> Result<Vec<u8>, String> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .args(["mcp", "list", "--json"])
        .current_dir(cwd)
        .env_clear()
        .envs(vars)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Like the app server Due starts next, the listing must not outlive Due.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id();
        // SAFETY: prctl, getppid and _exit are async-signal-safe.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    let entry = due_session::spawn::enter();
    let child = command.spawn();
    drop(entry);
    let mut child =
        child.map_err(|error| format!("{} failed to start: {error}", binary.display()))?;
    let read = |pipe: Option<Box<dyn Read + Send>>, limit: u64| {
        let (send, receive) = mpsc::channel();
        if let Some(pipe) = pipe {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.take(limit).read_to_end(&mut bytes);
                let _ = send.send(bytes);
            });
        }
        receive
    };
    let stdout = read(
        child.stdout.take().map(|pipe| Box::new(pipe) as _),
        MCP_PROBE_OUTPUT + 1,
    );
    let stderr = read(child.stderr.take().map(|pipe| Box::new(pipe) as _), 4096);
    let deadline = Instant::now() + MCP_PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "codex mcp list did not finish within {} s",
                    MCP_PROBE_TIMEOUT.as_secs()
                ));
            }
            Err(error) => return Err(format!("codex mcp list could not be waited on: {error}")),
        }
    };
    // A descendant that keeps a pipe open must not hold the launch.
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let output = stdout.recv_timeout(remaining()).unwrap_or_default();
    if !status.success() {
        let detail = stderr.recv_timeout(remaining()).unwrap_or_default();
        return Err(format!(
            "codex mcp list exited with {status}: {}",
            String::from_utf8_lossy(&detail).trim()
        ));
    }
    if output.len() as u64 > MCP_PROBE_OUTPUT {
        return Err(format!(
            "codex mcp list wrote more than {MCP_PROBE_OUTPUT} bytes"
        ));
    }
    Ok(output)
}

fn enabled_mcp_servers(listed: &[u8]) -> Result<Vec<String>, String> {
    let servers: Vec<serde_json::Value> = serde_json::from_slice(listed)
        .map_err(|error| format!("codex mcp list --json did not return an array: {error}"))?;
    let mut names = Vec::new();
    for server in servers {
        let name = server
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or("codex mcp list --json returned a server without a name")?;
        // A server without the field is treated as enabled: turning off a
        // listed server is always accepted.
        if server.get("enabled").and_then(serde_json::Value::as_bool) == Some(false) {
            continue;
        }
        // The name becomes a dotted -c key, which cannot quote other characters.
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(format!(
                "Codex MCP server name {name:?} cannot be turned off with a -c override"
            ));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_servers_skip_disabled_ones() {
        let listed = br#"[{"name":"home-srv","enabled":true},{"name":"off","enabled":false},{"name":"proj_srv"}]"#;
        assert_eq!(
            enabled_mcp_servers(listed).unwrap(),
            ["home-srv", "proj_srv"]
        );
        assert_eq!(enabled_mcp_servers(b"[]").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn listing_fails_closed() {
        for listed in [
            &b"not json"[..],
            br#"{"name":"x"}"#,
            br#"[{"enabled":true}]"#,
            br#"[{"name":"a.b","enabled":true}]"#,
            br#"[{"name":"","enabled":true}]"#,
        ] {
            assert!(enabled_mcp_servers(listed).is_err(), "{listed:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn probe_runs_codex_with_the_launch_arguments_and_environment() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        std::fs::write(
            &codex,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$PROBE_ARGS\"\npwd -P >> \"$PROBE_ARGS\"\nprintf '[{\"name\":\"srv\",\"enabled\":true}]'\n",
        )
        .unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let record = dir.path().join("args");
        let cwd = dir.path().canonicalize().unwrap();
        let vars = BTreeMap::from([(
            "PROBE_ARGS".to_owned(),
            record.to_string_lossy().into_owned(),
        )]);
        let mut args = vec!["--disable".to_owned(), "plugins".to_owned()];
        let disabled = disable_codex_mcp(Some(&codex), &cwd, &vars, &mut args).unwrap();
        assert_eq!(disabled, 1);
        assert_eq!(
            args,
            [
                "--disable",
                "plugins",
                "-c",
                "mcp_servers.srv.enabled=false"
            ]
        );
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            format!("--disable\nplugins\nmcp\nlist\n--json\n{}\n", cwd.display())
        );
    }

    #[cfg(unix)]
    #[test]
    fn probe_failure_refuses_the_launch() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        std::fs::write(&codex, "#!/bin/sh\necho 'no such command' >&2\nexit 2\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut args = Vec::new();
        let error =
            disable_codex_mcp(Some(&codex), dir.path(), &BTreeMap::new(), &mut args).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Configuration);
        assert!(
            error.message.contains("no such command"),
            "{}",
            error.message
        );
        assert!(args.is_empty());
    }
}
