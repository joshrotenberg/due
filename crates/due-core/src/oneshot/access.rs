use std::{borrow::Cow, collections::BTreeMap, ffi::OsString, path::Path, process::Command};

use due_session::redact::redact_str;
use serde::Serialize;

use crate::{
    Access, Provider,
    result::{CloudAuthHint, InvocationEnv, RunError},
};

const CLAUDE_ENV_SET: &[(&str, &str)] = &[
    ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
];
const CLAUDE_MODEL_ENV: &[&str] = &["ANTHROPIC_MODEL", "CLAUDE_CODE_EFFORT_LEVEL"];
const TMUX_ENV: &[&str] = &["TMUX", "TMUX_PANE"];
const CLOUD_AUTH: &[(&str, &[&str])] = &[
    (
        "CLAUDE_CODE_USE_BEDROCK",
        &[
            "AWS_ACCESS_KEY_ID",
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SECURITY_TOKEN",
            "AWS_SESSION_TOKEN",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
        ],
    ),
    (
        "CLAUDE_CODE_USE_VERTEX",
        &[
            "CLOUDSDK_AUTH_ACCESS_TOKEN",
            "CLOUDSDK_AUTH_ACCESS_TOKEN_FILE",
            "CLOUDSDK_AUTH_AUTHORIZATION_TOKEN_FILE",
            "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "GOOGLE_OAUTH_ACCESS_TOKEN",
        ],
    ),
];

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

fn secret_name(name: &str) -> bool {
    const PARTS: &[&str] = &[
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "PASSPHRASE",
        "CREDENTIAL",
        "COOKIE",
        "AUTH_CONFIG",
        "WEBHOOK",
        "API_KEY",
        "APIKEY",
        "ACCESS_KEY",
        "PRIVATE_KEY",
    ];
    const SUFFIXES: &[&str] = &["_KEY", "_PASS", "_PWD", "_AUTH", "_PAT", "_DSN", "_SESSION"];
    const SAFE_SUFFIXES: &[&str] = &["_FILE", "_PATH", "_DIR", "_TTL_MS"];
    const SAFE_NAMES: &[&str] = &["PWD", "OLDPWD", "GOOGLE_APPLICATION_CREDENTIALS"];
    const SAFE_TOKEN_ENDINGS: &[&str] = &["S", "IZER"];

    let name = name.to_ascii_uppercase();
    if SAFE_NAMES.contains(&name.as_str())
        || SAFE_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
    {
        return false;
    }
    name == "ANTHROPIC_CUSTOM_HEADERS"
        || name.starts_with("OP_SESSION_")
        || SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        || PARTS.iter().any(|part| name.contains(part))
        || name.match_indices("TOKEN").any(|(index, part)| {
            let rest = &name[index + part.len()..];
            !SAFE_TOKEN_ENDINGS
                .iter()
                .any(|ending| rest.starts_with(ending))
        })
}

fn url_has_password(value: &str) -> bool {
    value.match_indices("://").any(|(index, delimiter)| {
        let scheme = value[..index]
            .rsplit(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')))
            .next()
            .unwrap_or_default();
        if !scheme.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
            return false;
        }
        let authority = value[index + delimiter.len()..]
            .split(|ch: char| {
                ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '"' | '\'' | '<' | '>')
            })
            .next()
            .unwrap_or_default();
        authority.rsplit_once('@').is_some_and(|(userinfo, host)| {
            !host.is_empty()
                && userinfo
                    .split_once(':')
                    .is_some_and(|(_, password)| !password.is_empty())
        })
    })
}

fn provider_env(name: &str) -> Option<Provider> {
    match name {
        // Claude wrapper auth detection and the native CLI's gateway configuration.
        "ANTHROPIC_API_KEY"
        | "ANTHROPIC_AUTH_TOKEN"
        | "ANTHROPIC_BASE_URL"
        | "CLAUDE_CODE_OAUTH_TOKEN" => Some(Provider::Claude),
        "OPENAI_BASE_URL" => Some(Provider::Codex),
        name if codex_wrapper::auth::AUTH_ENV_VARS.contains(&name) => Some(Provider::Codex),
        _ => None,
    }
}

fn platform_name(name: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(name.to_ascii_uppercase())
    } else {
        Cow::Borrowed(name)
    }
}

/// Validate the names in a request to pass caller variables through the access policy.
pub fn validate_env_names(names: &[String]) -> Result<(), RunError> {
    for name in names {
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(RunError::invalid(
                "expected a nonempty variable name without '=' or NUL",
            ));
        }
        let name = platform_name(name);
        if calling_session(&name) {
            return Err(RunError::invalid(format!(
                "{name:?} is a calling-session marker"
            )));
        }
        if CLAUDE_ENV_SET.iter().any(|(key, _)| *key == name) {
            return Err(RunError::invalid(format!(
                "{name:?} is managed by Due for the child"
            )));
        }
        if CLAUDE_MODEL_ENV.contains(&name.as_ref()) {
            return Err(RunError::invalid(format!(
                "{name:?} could override the selected Claude model or effort"
            )));
        }
    }
    Ok(())
}

pub(super) fn child_env(
    provider: Provider,
    parent: impl IntoIterator<Item = (OsString, OsString)>,
    names: &[String],
    interactive: bool,
) -> ChildEnv {
    let mut changes = InvocationEnv::default();
    if provider == Provider::Claude {
        changes.set.extend(
            CLAUDE_ENV_SET
                .iter()
                .map(|&(name, value)| (name.to_owned(), value.to_owned())),
        );
    }
    let mut vars = BTreeMap::new();
    let mut cloud_switches = Vec::new();
    let mut not_set: BTreeMap<_, _> = names
        .iter()
        .map(|name| (platform_name(name), name))
        .collect();
    for (key, value) in parent {
        let Ok(key) = key.into_string() else { continue };
        let name = platform_name(&key);
        let requested = not_set.remove(name.as_ref()).is_some();
        if changes.set.contains_key(name.as_ref()) {
            continue;
        }
        let Ok(value) = value.into_string() else {
            changes.removed.push(key);
            continue;
        };
        if provider == Provider::Claude
            && let Some(&(switch, credentials)) =
                CLOUD_AUTH.iter().find(|(switch, _)| *switch == name)
            && matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        {
            cloud_switches.push((switch, credentials));
        }
        if calling_session(&name)
            || ((provider == Provider::Claude || interactive)
                && CLAUDE_MODEL_ENV.contains(&name.as_ref()))
            || (interactive && TMUX_ENV.contains(&name.as_ref()))
            || (!requested && filtered(provider, &name, &value))
        {
            changes.removed.push(key);
            continue;
        }
        if requested {
            changes.passed.push(key.clone());
        }
        vars.insert(key, value);
    }
    changes.removed.sort_unstable();
    changes.passed.sort_unstable();
    changes.not_set = not_set.into_values().cloned().collect();
    changes.not_set.sort_unstable();
    cloud_switches.sort_unstable_by_key(|(switch, _)| *switch);
    changes.cloud_auth = cloud_switches
        .into_iter()
        .filter_map(|(switch, credentials)| {
            let pass: Vec<_> = changes
                .removed
                .iter()
                .filter(|name| credentials.contains(&platform_name(name).as_ref()))
                .cloned()
                .collect();
            (!pass.is_empty()).then_some(CloudAuthHint { switch, pass })
        })
        .collect();
    vars.extend(changes.set.clone());
    ChildEnv { vars, changes }
}

fn filtered(provider: Provider, name: &str, value: &str) -> bool {
    if let Some(owner) = provider_env(name) {
        return owner != provider;
    }
    secret_name(name) || url_has_password(value) || redact_str(value) != value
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
    child_env(provider, parent, &[], true).vars
}

/// Environment and names-only policy report for a new TUI with explicit pass-through names.
pub fn interactive_env_with(
    provider: Provider,
    parent: impl IntoIterator<Item = (OsString, OsString)>,
    names: &[String],
) -> Result<(BTreeMap<String, String>, InvocationEnv), RunError> {
    validate_env_names(names)?;
    if let Some(name) = names
        .iter()
        .find(|name| TMUX_ENV.contains(&platform_name(name).as_ref()))
    {
        return Err(RunError::invalid(format!(
            "{name:?} identifies the caller's tmux session"
        )));
    }
    let ChildEnv { vars, changes } = child_env(provider, parent, names, true);
    Ok((vars, changes))
}

#[cfg(test)]
mod tests;
