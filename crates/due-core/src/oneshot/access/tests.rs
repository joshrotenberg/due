use super::*;
use crate::{
    Effort,
    oneshot::{RunOptions, execute},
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
        "OTHER_SESSION",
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
        );
        let mut removed = markers.to_vec();
        for name in keep {
            assert_eq!(env.vars[name], "original");
        }
        match provider {
            Provider::Claude => {
                removed.extend(claude_omit);
                assert_eq!(env.changes.set.len(), 3);
                for name in claude_set {
                    assert_eq!(env.changes.set[name], "1");
                    assert_eq!(env.vars[name], "1");
                }
            }
            Provider::Codex => {
                assert!(env.changes.set.is_empty());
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
    );
    assert!(env.vars.is_empty());
    assert_eq!(env.changes.removed, ["BAD_VALUE"]);
}

fn dry_run(options: &RunOptions) -> RunResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(execute(options, "hi", Arc::new(()), std::future::pending()))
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
            assert_eq!(invocation.env.unwrap().set.len(), 3);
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

#[test]
fn codex_plans_policy_for_exec_and_resume() {
    for mode in [Access::Read, Access::Edit] {
        for resumed in [false, true] {
            let mut options = options(Provider::Codex, Some(mode), resumed);
            if resumed {
                options.native_args.push("--skip-git-repo-check".into());
            }
            let invocation = plan(&options);
            assert!(invocation.env.unwrap().set.is_empty());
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
fn unset_access_preserves_native_plans_and_omits_environment() {
    let schema = tempfile::NamedTempFile::new().unwrap();
    let json_schema = r#"{"type":"object"}"#;
    std::fs::write(schema.path(), json_schema).unwrap();
    let args_without_env = |run: &RunOptions| {
        let invocation = plan(run);
        assert!(
            serde_json::to_value(&invocation)
                .unwrap()
                .get("env")
                .is_none()
        );
        invocation.args
    };
    for provider in [Provider::Claude, Provider::Codex] {
        let mut bare = RunOptions::new(provider);
        bare.dry_run = true;
        bare.binary = Some("/bin/echo".into());
        let mut args = args_without_env(&bare);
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
        let mut args = args_without_env(&run);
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
