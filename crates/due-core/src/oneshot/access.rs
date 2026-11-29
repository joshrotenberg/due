use std::{collections::BTreeMap, ffi::OsString, path::Path, process::Command};

use serde::Serialize;

use crate::{
    Access, Provider,
    result::{InvocationEnv, RunError},
};

fn calling_session(name: &str) -> bool {
    matches!(
        name,
        "AI_AGENT"
            | "CLAUDECODE"
            | "CLAUDE_CODE_CHILD_SESSION"
            | "CLAUDE_CODE_ENTRYPOINT"
            | "CLAUDE_CODE_EXECPATH"
            | "CLAUDE_CODE_SESSION_ATTENDED"
            | "CLAUDE_CODE_SESSION_ID"
            | "CLAUDE_EFFORT"
            | "CLAUDE_PID"
            | "CLAUDE_CODE_MESSAGING_SOCKET"
            | "CODEX_SANDBOX"
            | "CODEX_SANDBOX_NETWORK_DISABLED"
            | "CODEX_SESSION_ID"
            | "CODEX_THREAD_ID"
            | "CODEX_TOOL_CALL_ID"
            | "CODEX_CI"
            | "CODEX_VERSION"
    ) || (name.starts_with("CLAUDE_CODE_")
        && (["SESSION", "MESSAGING", "BRIDGE"]
            .iter()
            .any(|part| name.contains(part))
            || name.split('_').any(|part| part == "SSE")
            || ["_PORT", "_SOCKET", "_PID"]
                .iter()
                .any(|suffix| name.ends_with(suffix))))
}

pub(super) struct ChildEnv {
    pub vars: BTreeMap<String, String>,
    pub changes: InvocationEnv,
}

pub(super) fn child_env(
    provider: Provider,
    parent: impl IntoIterator<Item = (OsString, OsString)>,
) -> ChildEnv {
    let mut set = BTreeMap::new();
    if provider == Provider::Claude {
        for name in [
            "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CLAUDE_CODE_DISABLE_CLAUDE_MDS",
        ] {
            set.insert(name.to_owned(), "1".to_owned());
        }
    }
    let mut vars = BTreeMap::new();
    let mut removed = Vec::new();
    for (key, value) in parent {
        let Ok(key) = key.into_string() else { continue };
        if set.contains_key(&key) {
            continue;
        }
        if calling_session(&key)
            || (provider == Provider::Claude
                && matches!(key.as_str(), "ANTHROPIC_MODEL" | "CLAUDE_CODE_EFFORT_LEVEL"))
        {
            removed.push(key);
        } else if let Ok(value) = value.into_string() {
            vars.insert(key, value);
        } else {
            removed.push(key);
        }
    }
    removed.sort_unstable();
    vars.extend(set.clone());
    ChildEnv {
        vars,
        changes: InvocationEnv { set, removed },
    }
}

fn claude_directory_pattern(path: &str) -> Result<String, RunError> {
    if path.contains(['*', '?', '[', ']', '{', '}', '\\', '(', ')']) {
        return Err(RunError::invalid(format!(
            "--access cannot protect {path} because it contains Claude pattern or rule characters"
        )));
    }
    Ok(format!("/{path}/**"))
}

fn git_deny_patterns(cwd: &Path, output: Option<Vec<u8>>) -> Result<Vec<String>, RunError> {
    let mut patterns = vec![format!("/{}/**", cwd.join(".git").display())];
    if let Some(output) = output {
        let paths = std::str::from_utf8(&output)
            .map_err(|_| RunError::invalid("Git directory paths must contain valid UTF-8"))?;
        for path in paths.lines() {
            let pattern = claude_directory_pattern(path)?;
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
    }
    Ok(patterns)
}

#[cfg(target_os = "macos")]
fn user_temp_dir() -> Option<String> {
    // SAFETY: A null pointer with size zero queries the required buffer size.
    let size = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0; size];
    // SAFETY: buf is writable for size bytes. confstr counts the trailing NUL.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            size,
        )
    };
    if len == 0 || len > size {
        return None;
    }
    buf.truncate(len - 1);
    String::from_utf8(buf).ok()
}

#[cfg(not(target_os = "macos"))]
fn user_temp_dir() -> Option<String> {
    None
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    disable_all_hooks: bool,
    cross_session_inbound: &'static str,
    sandbox: Sandbox,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Sandbox {
    enabled: bool,
    fail_if_unavailable: bool,
    allow_unsandboxed_commands: bool,
    auto_allow_bash_if_sandboxed: bool,
    filesystem: Filesystem,
    #[serde(skip_serializing_if = "Option::is_none")]
    network: Option<Network>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_weaker_network_isolation: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Network {
    allowed_domains: [&'static str; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Filesystem {
    deny_write: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_write: Option<[String; 2]>,
}

#[cfg(unix)]
fn user_id() -> Result<u32, RunError> {
    // SAFETY: getuid takes no arguments and cannot fail.
    Ok(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn user_id() -> Result<u32, RunError> {
    Err(RunError::new(
        crate::result::ErrorKind::Unsupported,
        "Claude --access requires a Unix user ID",
    ))
}

type GitProbe<'a> = &'a dyn Fn(&Path, &[&str]) -> Option<Vec<u8>>;

const GIT_DIRS: &[&str] = &[
    "rev-parse",
    "--path-format=absolute",
    "--git-dir",
    "--git-common-dir",
];

pub(super) fn claude_args(mode: Access, cwd: &Path) -> Result<Vec<String>, RunError> {
    claude_policy(mode, cwd, "dontAsk", true, false, &git_output)
}

fn git_output(cwd: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// Claude access policy for a TUI. `git` probes for linked Git directories
/// and returns stdout on success.
pub fn interactive_claude_args(
    mode: Access,
    cwd: &Path,
    manual: bool,
    net: bool,
    git: GitProbe<'_>,
) -> Result<Vec<String>, RunError> {
    let permission = if manual { "manual" } else { "dontAsk" };
    claude_policy(mode, cwd, permission, false, net, git)
}

fn claude_policy(
    mode: Access,
    cwd: &Path,
    permission: &str,
    headless: bool,
    net: bool,
    git: GitProbe<'_>,
) -> Result<Vec<String>, RunError> {
    let uid = user_id()?;
    let scope = claude_directory_pattern(&cwd.to_string_lossy())?;
    let git = git_deny_patterns(cwd, git(cwd, GIT_DIRS))?;
    let mut deny_write = vec![
        format!("//tmp/claude-{uid}/-*"),
        format!("//private/tmp/claude-{uid}/-*"),
    ];
    deny_write.extend(git.iter().cloned());
    let allow_write = match mode {
        Access::Read => {
            deny_write.push(scope.clone());
            None
        }
        Access::Edit => user_temp_dir()
            .filter(|tmp| tmp.starts_with("/var/folders/"))
            .map(|tmp| [format!("/{tmp}"), format!("//private{tmp}")]),
    };
    let settings = Settings {
        disable_all_hooks: true,
        cross_session_inbound: "refuse",
        sandbox: Sandbox {
            enabled: true,
            fail_if_unavailable: true,
            allow_unsandboxed_commands: false,
            auto_allow_bash_if_sandboxed: true,
            filesystem: Filesystem {
                deny_write,
                allow_write,
            },
            network: net.then_some(Network {
                allowed_domains: ["*"],
            }),
            enable_weaker_network_isolation: net.then_some(true),
        },
    };
    let settings = serde_json::to_string(&settings).expect("settings contain only JSON values");
    let name = format!(
        "due-child:{}",
        cwd.file_name().unwrap_or_default().to_string_lossy()
    );
    let tools = match mode {
        Access::Read => "Read,Glob,Grep,Bash",
        Access::Edit => "Read,Glob,Grep,Edit,Write,Bash",
    };
    let mut args = vec!["--permission-mode".to_owned(), permission.to_owned()];
    if headless {
        args.extend(["--permission-prompts".to_owned(), "none".to_owned()]);
    }
    args.extend(
        [
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--setting-sources",
            "",
            "--settings",
            &settings,
            "--disable-slash-commands",
            "--no-chrome",
            "--name",
            &name,
            "--tools",
            tools,
            "--allowedTools",
            "Bash",
            "Read",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    if mode == Access::Edit {
        args.push(format!("Edit({scope})"));
        args.push("--disallowedTools".into());
        args.extend(git.iter().map(|path| format!("Edit({path})")));
    }
    Ok(args)
}

pub(super) fn codex_args(mode: Option<Access>, native: &[String]) -> impl Iterator<Item = &str> {
    let policy = mode.into_iter().flat_map(|mode| {
        codex_policy(mode, false).into_iter().chain([
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
        ])
    });
    policy.chain(
        native
            .iter()
            .map(String::as_str)
            .filter(move |arg| mode.is_none() || *arg != "--skip-git-repo-check"),
    )
}

fn codex_policy(mode: Access, net: bool) -> [&'static str; 20] {
    let sandbox = match mode {
        Access::Read => r#"sandbox_mode="read-only""#,
        Access::Edit => r#"sandbox_mode="workspace-write""#,
    };
    let network = if net && mode == Access::Edit {
        "sandbox_workspace_write.network_access=true"
    } else {
        "sandbox_workspace_write.network_access=false"
    };
    [
        "--disable",
        "plugins",
        "--disable",
        "apps",
        "--disable",
        "hooks",
        "--disable",
        "multi_agent",
        "-c",
        r#"approval_policy="never""#,
        "-c",
        sandbox,
        "-c",
        network,
        "-c",
        "sandbox_workspace_write.exclude_slash_tmp=true",
        "-c",
        "allow_login_shell=false",
        "-c",
        "project_doc_max_bytes=0",
    ]
}

/// Codex access policy for a TUI. The interactive CLI has no flags to
/// ignore user configuration or allow rules. A matching allow rule can run
/// a command outside the sandbox.
pub fn interactive_codex_args(mode: Access, net: bool) -> Vec<String> {
    let mut args: Vec<_> = codex_policy(mode, net)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if net && mode == Access::Read {
        // Keep sandbox_mode so a CLI that prioritizes it keeps read-only access.
        args.extend(
            [
                "-c",
                r#"default_permissions="pilot-net""#,
                "-c",
                r#"permissions.pilot-net={extends=":read-only",network={enabled=true}}"#,
            ]
            .map(str::to_owned),
        );
    }
    args
}

/// Environment for a new TUI and its tmux server.
pub fn interactive_env(
    provider: Provider,
    parent: impl IntoIterator<Item = (OsString, OsString)>,
) -> BTreeMap<String, String> {
    let mut vars = child_env(provider, parent).vars;
    for name in [
        "ANTHROPIC_MODEL",
        "CLAUDE_CODE_EFFORT_LEVEL",
        "TMUX",
        "TMUX_PANE",
    ] {
        vars.remove(name);
    }
    vars
}

#[cfg(test)]
mod tests;
