use super::*;
use crate::{
    Effort,
    oneshot::{RunObserver, RunOptions, execute_turn},
    result::{ErrorKind, Invocation, RunResult, Status},
};
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn child_environment_filters_session_names_and_preserves_provider_inputs() {
    let markers = [
        "AI_AGENT",
        "CLAUDECODE",
        "CLAUDE_CODE_CHILD_SESSION",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_EXECPATH",
        "CLAUDE_CODE_SESSION_ATTENDED",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_EFFORT",
        "CLAUDE_PID",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CODEX_SANDBOX",
        "CODEX_SANDBOX_NETWORK_DISABLED",
        "CODEX_SESSION_ID",
        "CODEX_THREAD_ID",
        "CODEX_TOOL_CALL_ID",
        "CODEX_CI",
        "CODEX_VERSION",
        "CLAUDE_CODE_INTERSESSION",
        "CLAUDE_CODE_MESSAGING_ENABLED",
        "CLAUDE_CODE_USE_BRIDGE",
        "CLAUDE_CODE_SSE_PORT",
        "CLAUDE_CODE_SSE_ENABLED",
        "CLAUDE_CODE_OTHER_PORT",
        "CLAUDE_CODE_OTHER_SOCKET",
        "CLAUDE_CODE_OTHER_PID",
    ];
    let keep = [
        "HOME",
        "CODEX_HOME",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_SSE2",
        "CLAUDE_CODE_PID_FILE",
        "OTHER_SESSION_LABEL",
        "CLAUDE_CODE_ASSETS",
    ];
    let claude_omit = ["ANTHROPIC_MODEL", "CLAUDE_CODE_EFFORT_LEVEL"];
    let claude_set = [
        "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
        "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS",
        "CLAUDE_CODE_DISABLE_CLAUDE_MDS",
    ];
    for provider in [Provider::Codex, Provider::Claude] {
        let env = child_env(
            provider,
            markers
                .into_iter()
                .chain(keep)
                .chain(claude_omit)
                .chain(["CLAUDE_CODE_DISABLE_AUTO_MEMORY"])
                .map(|key| (key.into(), "original".into())),
            &[],
            ChildEnvMode::Run(EnvMode::Filter),
            1,
        );
        let mut removed = markers.to_vec();
        for name in keep {
            assert_eq!(env.vars[name], "original");
        }
        match provider {
            Provider::Claude => {
                removed.extend(claude_omit);
                assert_eq!(env.changes.set.len(), 4);
                for name in claude_set {
                    assert_eq!(env.changes.set[name], "1");
                    assert_eq!(env.vars[name], "1");
                }
            }
            Provider::Codex => {
                assert_eq!(env.changes.set[WORKER_DEPTH], "1");
                for name in claude_omit
                    .into_iter()
                    .chain(["CLAUDE_CODE_DISABLE_AUTO_MEMORY"])
                {
                    assert_eq!(env.vars[name], "original");
                }
            }
        }
        removed.sort_unstable();
        assert_eq!(env.changes.removed, removed);
        assert!(removed.iter().all(|name| !env.vars.contains_key(*name)));
    }
}

#[cfg(unix)]
#[test]
fn child_environment_drops_non_utf8_entries() {
    use std::os::unix::ffi::OsStringExt;
    let invalid = OsString::from_vec(vec![0xff]);
    let env = child_env(
        Provider::Codex,
        [
            (invalid.clone(), "value".into()),
            ("BAD_VALUE".into(), invalid),
        ],
        &["BAD_VALUE".into()],
        ChildEnvMode::Run(EnvMode::Filter),
        1,
    );
    assert_eq!(
        env.vars,
        BTreeMap::from([(WORKER_DEPTH.into(), "1".into())])
    );
    assert_eq!(env.changes.removed, ["BAD_VALUE"]);
    assert!(env.changes.passed.is_empty() && env.changes.not_set.is_empty());
}

#[test]
fn secret_names_match_each_rule_case_insensitively() {
    for name in [
        "client_Token_label",
        "client_Secret_label",
        "client_Password_label",
        "client_Passwd_label",
        "client_Passphrase_label",
        "client_Credential_label",
        "client_Cookie_label",
        "client_Auth_Config_label",
        "client_Webhook_label",
        "client_Api_Key_label",
        "client_ApiKey_label",
        "client_Access_Key_label",
        "client_Private_Key_label",
        "Starship_Session_Key",
        "client_Pass",
        "client_Pwd",
        "client_Auth",
        "client_Pat",
        "client_Dsn",
        "client_Session",
        "op_session_cli",
        "anthropic_custom_headers",
        "TOKENIZERS_PARALLELISM_TOKEN_VALUE",
    ] {
        assert!(secret_name(name), "{name}");
    }
    for name in [
        "KEY",
        "KEYBOARD_LAYOUT",
        "SSH_AUTH_SOCK",
        "KEY_PATH",
        "OAUTH",
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
        "MAX_THINKING_TOKENS",
        "TOKENIZERS_PARALLELISM",
        "PWD",
        "OLDPWD",
        "SECRET_FILE",
        "SECRET_PATH",
        "SECRET_DIR",
        "SECRET_TTL_MS",
        "GOOGLE_APPLICATION_CREDENTIALS",
    ] {
        assert!(!secret_name(name), "{name}");
    }
}

#[test]
fn userinfo_passwords_and_recognized_values_are_filtered_even_for_exempt_names() {
    for value in [
        "postgresql://test:opaque@db.invalid:5432/db",
        "redis://:opaque@cache.invalid",
        "mongodb+srv://test:opaque@database.invalid",
        r#"proxy="https://test:abc%40123@proxy.invalid:8080""#,
    ] {
        assert!(url_has_password(value));
        assert!(filtered(
            Provider::Codex,
            "SECRET_PATH",
            value,
            EnvMode::Filter
        ));
    }
    for value in [
        "https://test@host.invalid",
        "https://host.invalid:8080",
        "https://[::1]:8080",
        "https://host.invalid:8080/path@host.invalid",
        "https://test:@host.invalid",
    ] {
        assert!(!url_has_password(value));
        assert!(!filtered(
            Provider::Codex,
            "SECRET_FILE",
            value,
            EnvMode::Filter
        ));
    }
    assert!(filtered(
        Provider::Codex,
        "GOOGLE_APPLICATION_CREDENTIALS",
        "sk-abcdefghijklmnopqrstuvwxyz",
        EnvMode::Filter,
    ));
    assert!(!filtered(
        Provider::Codex,
        "OPENAI_BASE_URL",
        "https://test:opaque@proxy.invalid:8080",
        EnvMode::Filter,
    ));
}

#[test]
fn url_password_check_skips_extra_authority_slashes_in_both_modes() {
    for (value, has_password) in [
        ("http:///user:opaque@proxy.invalid", true),
        (r"http://\/\user:opaque@proxy.invalid", true),
        ("http:////user@proxy.invalid", false),
        ("file:///path", false),
    ] {
        assert_eq!(url_has_password(value), has_password, "{value}");
        for mode in [EnvMode::Filter, EnvMode::Allowlist] {
            assert_eq!(
                filtered(Provider::Codex, "HTTPS_PROXY", value, mode),
                has_password,
                "{mode:?}: {value}",
            );
        }
    }
}

#[test]
fn allowlist_requires_explicit_pass_through_for_provider_urls_with_passwords() {
    for (provider, name) in [
        (Provider::Claude, "ANTHROPIC_BASE_URL"),
        (Provider::Codex, "OPENAI_BASE_URL"),
    ] {
        let value = "https://user:opaque@gateway.invalid";
        let parent = || [(name.into(), value.into())];
        let filter = child_env(
            provider,
            parent(),
            &[],
            ChildEnvMode::Run(EnvMode::Filter),
            1,
        );
        assert_eq!(filter.vars[name], value);

        let allowlist = ChildEnvMode::Run(EnvMode::Allowlist);
        let removed = child_env(provider, parent(), &[], allowlist, 1);
        assert!(!removed.vars.contains_key(name));
        assert_eq!(removed.changes.removed, [name]);

        let passed = child_env(provider, parent(), &[name.into()], allowlist, 1);
        assert_eq!(passed.vars[name], value);
        assert_eq!(passed.changes.passed, [name]);
    }
}

#[test]
fn allowlist_keeps_baseline_names_and_checks_their_values() {
    let baseline = [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TMPDIR",
        "TZ",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "LC_COLLATE",
        "LC_MESSAGES",
        "LC_MONETARY",
        "LC_NUMERIC",
        "LC_TIME",
        "LC_ADDRESS",
        "LC_IDENTIFICATION",
        "LC_MEASUREMENT",
        "LC_NAME",
        "LC_PAPER",
        "LC_TELEPHONE",
        "TERM",
        "COLORTERM",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "HTTP_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ];
    let parent = || {
        baseline
            .into_iter()
            .map(|name| (name, "fixture"))
            .chain([
                ("CUSTOM_SETTING", "ordinary"),
                ("CODEX_THREAD_ID", "caller"),
                ("SOME_SECRET_FILE", "/fixture/secret"),
                ("LCUSTOM", "ordinary"),
                ("LC_API_TOKEN", "opaque"),
                ("HTTPS_PROXY", "https://test:opaque@proxy.invalid:8080"),
                ("NODE_EXTRA_CA_CERTS", "sk-abcdefghijklmnopqrstuvwxyz"),
                ("DUE_WORKER_DEPTH", "42"),
            ])
            .map(|(name, value)| (name.into(), value.into()))
    };
    let launch = ChildEnvMode::Run(EnvMode::Allowlist);
    let env = child_env(Provider::Codex, parent(), &[], launch, 1);
    for name in baseline {
        assert_eq!(env.vars[name], "fixture");
    }
    assert_eq!(env.vars[WORKER_DEPTH], "1");
    assert_eq!(
        env.changes.removed,
        [
            "CODEX_THREAD_ID",
            "CUSTOM_SETTING",
            "HTTPS_PROXY",
            "LCUSTOM",
            "LC_API_TOKEN",
            "NODE_EXTRA_CA_CERTS",
            "SOME_SECRET_FILE",
        ]
    );
    assert!(
        env.changes
            .removed
            .iter()
            .all(|name| !env.vars.contains_key(name))
    );

    let env = child_env(
        Provider::Codex,
        parent(),
        &["CUSTOM_SETTING".into(), "HTTPS_PROXY".into()],
        launch,
        1,
    );
    assert_eq!(env.changes.passed, ["CUSTOM_SETTING", "HTTPS_PROXY"]);
    assert_eq!(env.vars["CUSTOM_SETTING"], "ordinary");
    assert_eq!(
        env.vars["HTTPS_PROXY"],
        "https://test:opaque@proxy.invalid:8080"
    );
}

#[test]
fn allowlist_keeps_only_the_selected_providers_settings_and_hints_at_cloud_credentials() {
    let claude = [
        ("ANTHROPIC_API_KEY", "sk-abcdefghijklmnopqrstuvwxyz"),
        ("ANTHROPIC_AUTH_TOKEN", "fixture"),
        ("ANTHROPIC_BASE_URL", "https://gateway.invalid"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "fixture"),
        ("CLAUDE_CONFIG_DIR", "/fixture/claude"),
        ("CLAUDE_CODE_USE_BEDROCK", "1"),
        ("CLAUDE_CODE_USE_VERTEX", "yes"),
        ("AWS_REGION", "us-east-1"),
        ("AWS_DEFAULT_REGION", "us-east-1"),
        ("AWS_PROFILE", "fixture"),
        ("AWS_CONFIG_FILE", "/fixture/aws-config"),
        ("CLOUD_ML_REGION", "us-central1"),
        ("ANTHROPIC_VERTEX_PROJECT_ID", "fixture"),
    ];
    let codex = [
        ("OPENAI_API_KEY", "sk-abcdefghijklmnopqrstuvwxyz"),
        ("CODEX_API_KEY", "fixture"),
        ("CODEX_ACCESS_TOKEN", "fixture"),
        ("OPENAI_BASE_URL", "https://gateway.invalid"),
        ("CODEX_HOME", "/fixture/codex"),
        ("CODEX_CA_CERTIFICATE", "/fixture/codex-cert.pem"),
    ];
    for (provider, kept, excluded) in [
        (Provider::Claude, &claude[..], &codex[..]),
        (Provider::Codex, &codex[..], &claude[..]),
    ] {
        let env = child_env(
            provider,
            kept.iter()
                .chain(excluded)
                .copied()
                .chain([
                    ("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/fixture"),
                    ("CLAUDE_CODE_USE_FOUNDRY", "1"),
                    ("GOOGLE_APPLICATION_CREDENTIALS", "/fixture/adc.json"),
                ])
                .map(|(name, value)| (name.into(), value.into())),
            &[],
            ChildEnvMode::Run(EnvMode::Allowlist),
            1,
        );
        for &(name, value) in kept {
            assert_eq!(env.vars[name], value);
        }
        for &(name, _) in excluded {
            assert!(!env.vars.contains_key(name));
        }
        for name in [
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "CLAUDE_CODE_USE_FOUNDRY",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ] {
            assert!(!env.vars.contains_key(name));
            assert!(env.changes.removed.iter().any(|removed| removed == name));
        }
        if provider == Provider::Claude {
            let hints = &env.changes.cloud_auth;
            assert_eq!(hints.len(), 2);
            assert_eq!(hints[0].switch, "CLAUDE_CODE_USE_BEDROCK");
            assert_eq!(hints[0].pass, ["AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"]);
            assert_eq!(hints[1].switch, "CLAUDE_CODE_USE_VERTEX");
            assert_eq!(hints[1].pass, ["GOOGLE_APPLICATION_CREDENTIALS"]);
        } else {
            assert!(env.changes.cloud_auth.is_empty());
        }
    }
}

#[test]
fn cloud_hints_list_only_removed_credentials_for_enabled_claude_routes() {
    let parent = || {
        [
            ("CLAUDE_CODE_USE_BEDROCK", " TRUE "),
            ("CLAUDE_CODE_USE_VERTEX", "1"),
            ("AWS_ACCESS_KEY_ID", "opaque"),
            ("AWS_SECRET_ACCESS_KEY", "opaque"),
            ("AWS_BEARER_TOKEN_BEDROCK", "opaque"),
            ("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/fixture"),
            ("GOOGLE_OAUTH_ACCESS_TOKEN", "opaque"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/fixture/adc.json"),
            ("UNRELATED_TOKEN", "opaque"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
    };
    let names = ["AWS_SECRET_ACCESS_KEY".into()];
    let env = child_env(
        Provider::Claude,
        parent(),
        &names,
        ChildEnvMode::Run(EnvMode::Filter),
        1,
    );
    let hints = &env.changes.cloud_auth;
    assert_eq!(hints.len(), 2);
    assert_eq!(hints[0].switch, "CLAUDE_CODE_USE_BEDROCK");
    assert_eq!(
        hints[0].pass,
        [
            "AWS_ACCESS_KEY_ID",
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"
        ]
    );
    assert_eq!(hints[1].switch, "CLAUDE_CODE_USE_VERTEX");
    assert_eq!(hints[1].pass, ["GOOGLE_OAUTH_ACCESS_TOKEN"]);
    assert!(env.vars.contains_key("GOOGLE_APPLICATION_CREDENTIALS"));
    assert!(
        child_env(
            Provider::Codex,
            parent(),
            &[],
            ChildEnvMode::Run(EnvMode::Filter),
            1
        )
        .changes
        .cloud_auth
        .is_empty()
    );
    let disabled = [
        ("CLAUDE_CODE_USE_BEDROCK".into(), "false".into()),
        ("AWS_SESSION_TOKEN".into(), "opaque".into()),
    ];
    assert!(
        child_env(
            Provider::Claude,
            disabled,
            &[],
            ChildEnvMode::Run(EnvMode::Filter),
            1
        )
        .changes
        .cloud_auth
        .is_empty()
    );
}

#[test]
fn environment_pass_through_cannot_override_correctness_settings() {
    for &(name, _) in CLAUDE_ENV_SET {
        let error = validate_env_names(&[name.into()]).unwrap_err();
        assert!(error.message.contains("managed by Due"));
    }
    for &name in CLAUDE_MODEL_ENV {
        let error = validate_env_names(&[name.into()]).unwrap_err();
        assert!(error.message.contains("model or effort"));
    }
    for &name in TMUX_ENV {
        let names = [name.into()];
        assert!(validate_env_names(&names).is_ok());
        let error = interactive_env_with(Provider::Codex, [], &names).unwrap_err();
        assert!(error.message.contains("tmux session"));
    }
}

#[test]
fn recognized_values_are_filtered_and_provider_inputs_are_scoped() {
    const CLAUDE: &[&str] = &[
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ];
    const CODEX: &[&str] = &[
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "CODEX_ACCESS_TOKEN",
        "OPENAI_BASE_URL",
    ];
    for (provider, kept, excluded) in [
        (Provider::Claude, CLAUDE, CODEX),
        (Provider::Codex, CODEX, CLAUDE),
    ] {
        let parent = kept
            .iter()
            .map(|&name| (name, "sk-abcdefghijklmnopqrstuvwxyz"))
            .chain(excluded.iter().map(|&name| (name, "opaque")))
            .chain([
                (
                    "OTHER_SETTING",
                    "prefix sk-abcdefghijklmnopqrstuvwxyz suffix",
                ),
                ("FORMAT", "TOKEN_COUNT=123456"),
                ("SSH_AUTH_SOCK", "/tmp/caller-agent"),
            ]);
        let env = child_env(
            provider,
            parent.map(|(name, value)| (name.into(), value.into())),
            &[],
            ChildEnvMode::Run(EnvMode::Filter),
            1,
        );
        for name in kept.iter().copied().chain(["FORMAT", "SSH_AUTH_SOCK"]) {
            assert!(env.vars.contains_key(name), "{name}");
        }
        let mut removed = [excluded, &["OTHER_SETTING"]].concat();
        removed.sort_unstable();
        assert_eq!(env.changes.removed, removed);
    }
}

#[test]
fn pilot_sets_child_depth_in_its_filtered_environment() {
    for provider in [Provider::Claude, Provider::Codex] {
        let parent = [(WORKER_DEPTH.into(), "2".into())];
        let (vars, changes) = interactive_env_with(provider, parent, &[]).unwrap();
        assert_eq!(vars[WORKER_DEPTH], "3");
        assert_eq!(changes.set[WORKER_DEPTH], "3");
        assert!(validate_env_names(&[WORKER_DEPTH.into()]).is_err());
    }
}

#[test]
fn explicit_names_are_reported_and_never_restore_calling_session_markers() {
    let parent = || {
        [
            ("OTHER_TOKEN".into(), "synthetic token".into()),
            ("CLAUDE_CODE_OTHER_SOCKET".into(), "synthetic socket".into()),
            ("FORMAT".into(), "plain".into()),
        ]
    };
    let names = ["OTHER_TOKEN", "FORMAT", "MISSING", "OTHER_TOKEN"].map(str::to_owned);
    let (vars, report) = interactive_env_with(Provider::Codex, parent(), &names).unwrap();
    assert_eq!(vars["OTHER_TOKEN"], "synthetic token");
    assert_eq!(report.passed, ["FORMAT", "OTHER_TOKEN"]);
    assert_eq!(report.not_set, ["MISSING"]);
    assert_eq!(report.removed, ["CLAUDE_CODE_OTHER_SOCKET"]);

    for name in [
        "",
        "NAME=literal",
        "NAME\0",
        "CLAUDE_CODE_OTHER_SOCKET",
        "CODEX_THREAD_ID",
    ] {
        assert!(interactive_env_with(Provider::Codex, parent(), &[name.to_owned()]).is_err());
    }
    let env = child_env(
        Provider::Codex,
        parent(),
        &["CLAUDE_CODE_OTHER_SOCKET".into()],
        ChildEnvMode::Run(EnvMode::Filter),
        1,
    );
    assert!(!env.vars.contains_key("CLAUDE_CODE_OTHER_SOCKET"));
    assert!(env.changes.passed.is_empty());
}

fn dry_run(options: &RunOptions) -> RunResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let progress: Arc<dyn RunObserver> = Arc::new(());
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut options = options.clone();
    options.cwd.get_or_insert_with(|| work.path().to_owned());
    options.managed_settings = Some(home.path().join("managed-settings.json"));
    runtime.block_on(execute_turn(
        &options,
        "hi",
        &progress,
        std::future::pending(),
        || [("HOME".into(), home.path().into())],
    ))
}

fn plan(options: &RunOptions) -> Invocation {
    let result = dry_run(options);
    assert!(
        matches!(result.status, Status::Planned),
        "{:?}",
        result.error
    );
    result.invocation.unwrap()
}

fn options(provider: Provider, mode: Option<Access>, resumed: bool) -> RunOptions {
    let mut options = RunOptions::new(provider);
    options.dry_run = true;
    options.binary = Some("/bin/echo".into());
    options.access = mode;
    options.model = Some("fixture".into());
    options.effort = Some(Effort::High);
    options.resume = resumed.then(|| "saved".into());
    options
}

#[cfg(unix)]
fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Due test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn claude_access_rejects_pattern_characters_in_cwd_and_git_paths() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let check = |cwd: &Path, invalid_path: &Path| {
        for mode in [Access::Read, Access::Edit] {
            let mut run = options(Provider::Claude, Some(mode), false);
            run.cwd = Some(cwd.to_owned());
            let result = dry_run(&run);
            let error = result.error.unwrap();
            assert_eq!(error.kind, ErrorKind::InvalidInput);
            assert!(
                error.message.contains("--access cannot protect"),
                "{error:?}"
            );
            assert!(
                error.message.contains(invalid_path.to_str().unwrap()),
                "{error:?}"
            );
            assert!(result.invocation.is_none());
        }
    };
    for ch in r"*?[]{}\()".chars() {
        let cwd = root.join(format!("app{ch}"));
        std::fs::create_dir(&cwd).unwrap();
        check(&cwd, &cwd);
    }
    let cwd = root.join("work");
    let metadata = root.join("metadata[linked]");
    git(
        &root,
        &[
            "init",
            "-q",
            "--separate-git-dir",
            metadata.to_str().unwrap(),
            "work",
        ],
    );
    check(&cwd, &metadata);

    let mut codex = options(Provider::Codex, Some(Access::Read), false);
    codex.cwd = Some(metadata.clone());
    plan(&codex);
    let mut claude = options(Provider::Claude, None, false);
    claude.cwd = Some(metadata);
    plan(&claude);
}

#[cfg(unix)]
#[test]
fn claude_plans_scope_tools_and_filesystem_for_fresh_and_resumed_turns() {
    let root = tempfile::tempdir().unwrap();
    let main = root.path().canonicalize().unwrap().join("main");
    let cwd = main.with_file_name("linked");
    git(root.path(), &["init", "-q", "main"]);
    git(
        &main,
        &["commit", "--allow-empty", "-qm", "Initialize test"],
    );
    git(
        &main,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            cwd.to_str().unwrap(),
            "HEAD",
        ],
    );
    let scope = format!("/{}/**", cwd.display());
    let git = [
        format!("/{}/.git/**", cwd.display()),
        format!("/{}/.git/worktrees/linked/**", main.display()),
        format!("/{}/.git/**", main.display()),
    ];
    let uid = user_id().unwrap();
    for mode in [Access::Read, Access::Edit] {
        for resumed in [false, true] {
            let mut options = options(Provider::Claude, Some(mode), resumed);
            options.cwd = Some(cwd.clone());
            options.native_args = vec!["--max-turns=3".into()];
            let invocation = plan(&options);
            assert_eq!(invocation.env.unwrap().set.len(), 4);
            let mut args = invocation.args;
            let i = args.iter().position(|arg| arg == "--settings").unwrap() + 1;
            let settings: Value = serde_json::from_str(&args[i]).unwrap();
            args[i] = "<settings>".into();
            let mut expected = vec![
                "--print",
                "--output-format",
                "json",
                "--verbose",
                "--model",
                "fixture",
                "--effort",
                "high",
            ];
            if resumed {
                expected.extend(["--resume", "saved"]);
            }
            expected.extend([
                "--permission-mode",
                "dontAsk",
                "--permission-prompts",
                "none",
                "--strict-mcp-config",
                "--mcp-config",
                r#"{"mcpServers":{}}"#,
                "--setting-sources",
                "",
                "--settings",
                "<settings>",
                "--disable-slash-commands",
                "--no-chrome",
                "--name",
                "due-child:linked",
                "--tools",
            ]);
            let mut deny = vec![
                format!("//tmp/claude-{uid}/-*"),
                format!("//private/tmp/claude-{uid}/-*"),
            ];
            deny.extend(git.iter().cloned());
            let edit_scope = format!("Edit({scope})");
            let git_tools = git.each_ref().map(|path| format!("Edit({path})"));
            match mode {
                Access::Read => {
                    expected.extend(["Read,Glob,Grep,Bash", "--allowedTools", "Bash", "Read"]);
                    deny.push(scope.clone());
                }
                Access::Edit => {
                    expected.extend([
                        "Read,Glob,Grep,Edit,Write,Bash",
                        "--allowedTools",
                        "Bash",
                        "Read",
                        &edit_scope,
                        "--disallowedTools",
                    ]);
                    expected.extend(git_tools.iter().map(String::as_str));
                }
            }
            expected.push("--max-turns=3");
            assert_eq!(args, expected);
            let mut filesystem = json!({"denyWrite":deny});
            if mode == Access::Edit
                && let Some(tmp) = user_temp_dir().filter(|path| path.starts_with("/var/folders/"))
            {
                assert!(tmp.ends_with('/'));
                filesystem["allowWrite"] = json!([format!("/{tmp}"), format!("//private{tmp}")]);
            }
            assert_eq!(
                settings,
                json!({"disableAllHooks":true, "crossSessionInbound":"refuse",
                "sandbox":{"enabled":true,"failIfUnavailable":true,"allowUnsandboxedCommands":false,
                    "autoAllowBashIfSandboxed":true,"filesystem":filesystem}})
            );
        }
    }
    // An ordinary checkout needs one distinct deny pattern.
    assert_eq!(
        git_deny_patterns(&main, git_output(&main, GIT_DIRS)).unwrap(),
        [git[2].clone()]
    );
}

fn normalize_output_path(args: &mut [String]) {
    let i = args
        .iter()
        .position(|arg| arg == "--output-last-message")
        .unwrap()
        + 1;
    assert!(Path::new(&args[i]).ends_with("final-message.txt"));
    args[i] = "<output>".into();
}

#[cfg(unix)]
#[test]
fn claude_net_changes_only_network_settings_in_both_modes() {
    let cwd = tempfile::tempdir().unwrap();
    for mode in [Access::Read, Access::Edit] {
        let baseline = claude_args(mode, cwd.path(), false, &[]).unwrap();
        let mut enabled = claude_args(mode, cwd.path(), true, &[]).unwrap();
        let index = baseline.iter().position(|arg| arg == "--settings").unwrap() + 1;
        let mut settings: Value = serde_json::from_str(&enabled[index]).unwrap();
        let sandbox = settings["sandbox"].as_object_mut().unwrap();
        assert_eq!(
            sandbox.remove("enableWeakerNetworkIsolation"),
            Some(json!(true))
        );
        let mut paths = vec![
            cwd.path().display().to_string(),
            format!("/tmp/claude-{}", user_id().unwrap()),
        ];
        if mode == Access::Edit
            && let Some(tmp) = user_temp_dir().filter(|tmp| tmp.starts_with("/var/folders/"))
        {
            paths.push(tmp);
        }
        assert_eq!(
            sandbox.remove("network"),
            Some(json!({
                "allowedDomains": ["*"], "allowUnixSockets": paths, "allowLocalBinding": true,
            }))
        );
        let default_settings: Value = serde_json::from_str(&baseline[index]).unwrap();
        assert_eq!(settings, default_settings);
        enabled[index] = baseline[index].clone();
        assert_eq!(enabled, baseline);
    }
}

#[cfg(unix)]
#[test]
fn pilot_claude_net_arguments_match_the_interactive_policy() {
    let uid = user_id().unwrap();
    let settings = format!(
        r#"{{"disableAllHooks":true,"crossSessionInbound":"refuse","sandbox":{{"enabled":true,"failIfUnavailable":true,"allowUnsandboxedCommands":false,"autoAllowBashIfSandboxed":true,"filesystem":{{"denyWrite":["//tmp/claude-{uid}/-*","//private/tmp/claude-{uid}/-*","//work/.git/**","//work/**"]}},"network":{{"allowedDomains":["*"]}},"enableWeakerNetworkIsolation":true}}}}"#
    );
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let settings = settings.replace("/work", cwd.to_str().unwrap());
    let name = format!("due-child:{}", cwd.file_name().unwrap().to_str().unwrap());
    assert_eq!(
        interactive_claude_args_with_settings(
            Access::Read,
            &cwd,
            false,
            true,
            &|_, _| None,
            &cwd.join("config"),
            Some(&cwd.join("managed.json"))
        )
        .unwrap()
        .0,
        [
            "--permission-mode",
            "dontAsk",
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
            "Read,Glob,Grep,Bash",
            "--allowedTools",
            "Bash",
            "Read"
        ],
    );
}

#[test]
fn pilot_codex_net_arguments_select_exactly_one_sandbox() {
    for mode in [Access::Read, Access::Edit] {
        let mut expected = vec![
            "--disable",
            "plugins",
            "--disable",
            "apps",
            "--disable",
            "hooks",
            "--disable",
            "multi_agent",
            "-c",
            "features.multi_agent_v2=false",
            "-c",
            r#"approval_policy="never""#,
        ];
        if mode == Access::Edit {
            expected.extend(["-c", r#"sandbox_mode="workspace-write""#]);
            expected.extend(["-c", "sandbox_workspace_write.network_access=true"]);
        } else {
            expected.extend(["-c", "sandbox_workspace_write.network_access=false"]);
        }
        expected.extend([
            "-c",
            "sandbox_workspace_write.exclude_slash_tmp=true",
            "-c",
            "allow_login_shell=false",
            "-c",
            "project_doc_max_bytes=0",
        ]);
        if mode == Access::Read {
            expected.extend([
                "-c",
                r#"default_permissions="pilot-net""#,
                "-c",
                r#"permissions.pilot-net={extends=":read-only",network={enabled=true}}"#,
            ]);
        }
        assert_eq!(interactive_codex_args(mode, true), expected);
    }
}

#[test]
fn codex_net_changes_only_the_network_setting_or_read_only_selector() {
    for mode in [Access::Read, Access::Edit] {
        let mut expected: Vec<_> = codex_args(Some(mode), false, &[]).collect();
        if mode == Access::Read {
            let index = expected
                .iter()
                .position(|arg| arg == r#"sandbox_mode="read-only""#)
                .unwrap();
            expected.splice(
                index - 1..=index,
                [
                    "-c",
                    r#"default_permissions="pilot-net""#,
                    "-c",
                    r#"permissions.pilot-net={extends=":read-only",network={enabled=true}}"#,
                ]
                .map(str::to_owned),
            );
        } else {
            let network = expected
                .iter_mut()
                .find(|arg| arg.as_str() == "sandbox_workspace_write.network_access=false")
                .unwrap();
            *network = "sandbox_workspace_write.network_access=true".into();
        }
        assert_eq!(
            codex_args(Some(mode), true, &[]).collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn codex_plans_policy_for_exec_and_resume() {
    for mode in [Access::Read, Access::Edit] {
        for resumed in [false, true] {
            let mut options = options(Provider::Codex, Some(mode), resumed);
            if resumed {
                options.native_args.push("--skip-git-repo-check".into());
            }
            let invocation = plan(&options);
            assert_eq!(invocation.env.unwrap().set[WORKER_DEPTH], "1");
            let mut args = invocation.args;
            normalize_output_path(&mut args);
            let mut expected = vec!["exec"];
            if resumed {
                expected.push("resume");
            }
            let sandbox = match mode {
                Access::Read => r#"sandbox_mode="read-only""#,
                Access::Edit => r#"sandbox_mode="workspace-write""#,
            };
            expected.extend([
                "-c",
                r#"model_reasoning_effort="high""#,
                "--model",
                "fixture",
                "--json",
                "--output-last-message",
                "<output>",
                "--disable",
                "plugins",
                "--disable",
                "apps",
                "--disable",
                "hooks",
                "--disable",
                "multi_agent",
                "-c",
                "features.multi_agent_v2=false",
                "-c",
                r#"approval_policy="never""#,
                "-c",
                sandbox,
                "-c",
                "sandbox_workspace_write.network_access=false",
                "-c",
                "sandbox_workspace_write.exclude_slash_tmp=true",
                "-c",
                "allow_login_shell=false",
                "-c",
                "project_doc_max_bytes=0",
                "--ignore-user-config",
                "--ignore-rules",
                "--skip-git-repo-check",
            ]);
            if resumed {
                expected.push("saved");
            }
            expected.push("-");
            assert_eq!(args, expected);
        }
    }
}

#[test]
fn unset_access_preserves_native_plans_and_sets_worker_depth() {
    let schema = tempfile::NamedTempFile::new().unwrap();
    let json_schema = r#"{"type":"object"}"#;
    std::fs::write(schema.path(), json_schema).unwrap();
    let native_args = |run: &RunOptions| {
        let invocation = plan(run);
        assert_eq!(
            serde_json::to_value(invocation.env.unwrap()).unwrap(),
            json!({"set":{"DUE_WORKER_DEPTH":"1"}, "removed":[]})
        );
        invocation.args
    };
    for provider in [Provider::Claude, Provider::Codex] {
        let mut bare = RunOptions::new(provider);
        bare.dry_run = true;
        bare.binary = Some("/bin/echo".into());
        let mut args = native_args(&bare);
        match provider {
            Provider::Claude => {
                assert_eq!(args, ["--print", "--output-format", "json", "--verbose"])
            }
            Provider::Codex => {
                normalize_output_path(&mut args);
                assert_eq!(
                    args,
                    ["exec", "--json", "--output-last-message", "<output>", "-"]
                );
            }
        }

        let mut run = options(provider, None, true);
        run.schema = Some(schema.path().to_owned());
        run.native_args = vec!["--custom".into(), "literal value".into()];
        let mut args = native_args(&run);
        match provider {
            Provider::Claude => assert_eq!(
                args,
                [
                    "--print",
                    "--output-format",
                    "json",
                    "--verbose",
                    "--model",
                    "fixture",
                    "--effort",
                    "high",
                    "--json-schema",
                    json_schema,
                    "--resume",
                    "saved",
                    "--custom",
                    "literal value"
                ]
            ),
            Provider::Codex => {
                normalize_output_path(&mut args);
                let index = args
                    .iter()
                    .position(|arg| arg == "--output-schema")
                    .unwrap()
                    + 1;
                let snapshot = Path::new(&args[index]);
                assert!(snapshot.is_absolute());
                let filename = snapshot.file_name().unwrap().to_str().unwrap();
                assert!(filename.starts_with("due-schema-") && filename.ends_with(".json"));
                args[index] = "<schema>".into();
                assert_eq!(
                    args,
                    [
                        "exec",
                        "resume",
                        "-c",
                        r#"model_reasoning_effort="high""#,
                        "--model",
                        "fixture",
                        "--output-schema",
                        "<schema>",
                        "--json",
                        "--output-last-message",
                        "<output>",
                        "--custom",
                        "literal value",
                        "saved",
                        "-"
                    ]
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn every_scope_reaches_inline_settings_with_its_path_semantics() {
    use crate::deny::DenyRules;
    use std::{fs, os::unix::fs::PermissionsExt};

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let cwd = repo.join("nested");
    let config = tmp.path().join("custom-config");
    let managed = tmp.path().join("managed.json");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let paths = [
        config.join("settings.json"),
        cwd.join(".claude/settings.json"),
        cwd.join(".claude/settings.local.json"),
        repo.join(".claude/settings.json"),
        repo.join(".claude/settings.local.json"),
        managed.clone(),
    ];
    let entries = [
        vec!["Read(/user/**)", "Read(~/.ssh/**)"],
        vec!["Bash(rm -rf:*)", "Read(./nested/**)"],
        vec!["Edit(/local)"],
        vec!["Read(/root/**)", "Read(//etc/**)"],
        vec!["Write(/root-local)"],
        vec!["Read(/managed)", "Read(*.env)"],
    ];
    for (path, rules) in paths.iter().zip(entries) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            json!({"hooks": {"other": true}, "permissions": {"allow": ["Other"], "deny":rules}})
                .to_string(),
        )
        .unwrap();
    }
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o644)).unwrap();
    let uid = user_id().unwrap();
    let denies = DenyRules::load(&cwd, &config, Some(&managed), uid).unwrap();
    let (args, sandbox_enabled) = claude_policy(
        Access::Edit,
        &cwd,
        "dontAsk",
        true,
        false,
        &|_, _| None,
        &denies.rules,
    )
    .unwrap();
    let settings = args
        .windows(2)
        .find(|pair| pair[0] == "--settings")
        .unwrap();
    let settings: serde_json::Value = serde_json::from_str(&settings[1]).unwrap();
    assert_eq!(settings["sandbox"]["enabled"], sandbox_enabled);
    assert_eq!(
        settings["permissions"],
        json!({"deny": [
            format!("Read(/{}/user/**)", config.display()), "Read(~/.ssh/**)",
            "Bash(rm -rf:*)", "Read(./nested/**)", format!("Edit(/{}/local)", cwd.display()),
            format!("Read(/{}/root/**)", repo.display()), "Read(//etc/**)",
            format!("Write(/{}/root-local)", repo.display()), format!("Read(/{}/managed)", cwd.display()), "Read(*.env)"
        ]})
    );
    assert!(settings.get("hooks").is_none());
    let expected: Vec<_> = paths
        .iter()
        .zip([2, 2, 1, 2, 1, 2])
        .map(|(path, count)| json!({"status":"applied","path":path,"count":count}))
        .collect();
    assert_eq!(json!(denies.files), json!(expected));
}
