use super::RunOptions;
use crate::{result::RunError, types::Provider};

const NETWORK_CONFLICT: &str = "conflicts with --access. To enable networking, use --net before --";

/// Validate only the frontend-owned boundary; the provider owns other option syntax.
pub fn native_args(run: &RunOptions) -> Result<(), RunError> {
    let args = &run.native_args;
    if args.iter().any(|arg| arg == "--") {
        return Err(RunError::invalid(
            "a second -- would change the provider's prompt parsing",
        ));
    }
    let mut index = 0;
    while index < args.len() {
        let token = &args[index];
        if !token.starts_with('-') || token == "-" {
            return Err(RunError::invalid(format!(
                "unexpected native positional {token:?}; pass the prompt with --prompt or --stdin"
            )));
        }
        let name = token.split('=').next().unwrap_or(token);
        let conflict = match run.provider {
            Provider::Claude => claude_conflict(run, name, token, args.get(index + 1)),
            Provider::Codex => codex_conflict(run, name, token),
        };
        if let Some(reason) = conflict {
            return Err(RunError::invalid(format!("native option {name} {reason}")));
        }

        // An attached value already satisfies these recognized Claude aliases.
        if run.provider == Provider::Claude
            && !token.starts_with("--")
            && token
                .char_indices()
                .skip(1)
                .find(|(_, letter)| matches!(letter, 'd' | 'w' | 'n'))
                .is_some_and(|(offset, letter)| offset + letter.len_utf8() < token.len())
        {
            index += 1;
            continue;
        }
        if run.provider == Provider::Codex
            && !token.starts_with("--")
            && let Some((letter, offset)) =
                token.char_indices().skip(1).find_map(|(offset, letter)| {
                    "cimps"
                        .contains(letter)
                        .then_some((letter, offset + letter.len_utf8()))
                })
        {
            let attached = token[offset..]
                .strip_prefix('=')
                .unwrap_or(&token[offset..]);
            let value = if attached.is_empty() {
                index += 1;
                args.get(index)
                    .ok_or_else(|| RunError::invalid(format!("native -{letter} needs a value")))?
            } else {
                attached
            };
            if letter == 'c' {
                check_config(run, "-c", value)?;
            }
            index += 1;
            continue;
        }
        if let Some((_, value)) = token.split_once('=') {
            if run.provider == Provider::Codex && name == "--config" {
                check_config(run, name, value)?;
            }
            index += 1;
            continue;
        }
        match arity(run.provider, name) {
            Arity::One => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| RunError::invalid(format!("native {name} needs a value")))?;
                if run.provider == Provider::Codex && name == "--config" {
                    check_config(run, name, value)?;
                }
            }
            Arity::Many => {
                while args
                    .get(index + 1)
                    .is_some_and(|value| !value.starts_with('-'))
                {
                    index += 1;
                }
            }
            Arity::Optional => {
                if args
                    .get(index + 1)
                    .is_some_and(|value| !value.starts_with('-'))
                {
                    index += 1;
                }
            }
            Arity::Zero => (),
        }
        index += 1;
    }
    Ok(())
}

fn claude_conflict(
    run: &RunOptions,
    name: &str,
    token: &str,
    next: Option<&String>,
) -> Option<&'static str> {
    match name {
        "--settings" if run.access.is_some() => {
            let value = token
                .split_once('=')
                .map(|(_, value)| value)
                .or(next.map(String::as_str));
            let managed = value
                .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
                .is_some_and(|value| {
                    value.get("sandbox").is_some() || value.get("permissions").is_some()
                });
            Some(if managed {
                NETWORK_CONFLICT
            } else {
                "conflicts with --access"
            })
        }
        "--permission-mode"
        | "--permission-prompts"
        | "--allowedTools"
        | "--allowed-tools"
        | "--disallowedTools"
        | "--disallowed-tools"
        | "--dangerously-skip-permissions"
        | "--allow-dangerously-skip-permissions"
            if run.access.is_some() =>
        {
            Some(NETWORK_CONFLICT)
        }
        "--setting-sources"
        | "--tools"
        | "--mcp-config"
        | "--strict-mcp-config"
        | "--add-dir"
        | "--plugin-dir"
        | "--plugin-url"
        | "--name"
        | "--chrome"
        | "--no-chrome"
        | "--bare"
            if run.access.is_some() =>
        {
            Some("conflicts with --access")
        }
        "--print"
        | "--output-format"
        | "--input-format"
        | "--include-partial-messages"
        | "--replay-user-messages"
        | "--prompt-suggestions" => Some("is reserved for due's prompt/output transport"),
        "--resume"
        | "--continue"
        | "--session-id"
        | "--fork-session"
        | "--from-pr"
        | "--no-session-persistence" => Some("is reserved; use --resume or --ephemeral before --"),
        "--help" | "--version" => Some("does not run a model turn"),
        "--model" if run.model.is_some() => Some("conflicts with --model"),
        "--effort" if run.effort.is_some() => Some("conflicts with --effort"),
        "--json-schema" if run.schema.is_some() => Some("conflicts with --schema"),
        _ => {
            if !token.starts_with("--") {
                for letter in token[1..].chars() {
                    match letter {
                        'n' if run.access.is_some() => return Some("conflicts with --access"),
                        'd' | 'w' | 'n' => break, // The rest can be an attached option value.
                        'p' | 'r' | 'c' | 'h' | 'v' => {
                            return Some(
                                "contains a reserved prompt, session, help, or version option",
                            );
                        }
                        _ => (),
                    }
                }
            }
            None
        }
    }
}

fn codex_conflict(run: &RunOptions, name: &str, token: &str) -> Option<&'static str> {
    match name {
        "--sandbox"
        | "--permission-profile"
        | "--full-auto"
        | "--yolo"
        | "--dangerously-bypass-approvals-and-sandbox"
        | "--approve-for-me"
            if run.access.is_some() =>
        {
            Some(NETWORK_CONFLICT)
        }
        "--profile"
        | "--add-dir"
        | "--enable"
        | "--disable"
        | "--ignore-user-config"
        | "--ignore-rules"
            if run.access.is_some() =>
        {
            Some("conflicts with --access")
        }
        "--json" | "--output-last-message" => Some("is reserved for due's output transport"),
        "--last" | "--all" | "--ephemeral" | "--session-id" | "--resume" => {
            Some("is reserved; use --resume or --ephemeral before --")
        }
        "--help" | "--version" => Some("does not run a model turn"),
        "--model" if run.model.is_some() => Some("conflicts with --model"),
        "--output-schema" if run.schema.is_some() => Some("conflicts with --schema"),
        "--cd" => Some("is reserved; use --cwd before --"),
        _ => {
            if token.starts_with("--") || !token.starts_with('-') {
                return None;
            }
            // -c's value may be attached and contain any letters; inspect it
            // separately as TOML rather than interpreting those letters as flags.
            for letter in token[1..].chars() {
                match letter {
                    's' if run.access.is_some() => return Some(NETWORK_CONFLICT),
                    'p' if run.access.is_some() => return Some("conflicts with --access"),
                    'c' | 's' | 'i' | 'p' => break,
                    'm' if run.model.is_some() => return Some("conflicts with --model"),
                    'm' => break,
                    'C' => return Some("is reserved; use --cwd before --"),
                    'o' => return Some("is reserved for due's final-message output"),
                    'h' | 'V' => return Some("does not run a model turn"),
                    _ => (),
                }
            }
            None
        }
    }
}

enum Arity {
    Zero,
    One,
    Many,
    Optional,
}

fn arity(provider: Provider, name: &str) -> Arity {
    match (provider, name) {
        (
            Provider::Claude,
            "--model"
            | "--effort"
            | "--system-prompt"
            | "--append-system-prompt"
            | "--system-prompt-file"
            | "--append-system-prompt-file"
            | "--permission-mode"
            | "--max-turns"
            | "--max-budget-usd"
            | "--json-schema"
            | "--agent"
            | "--agents"
            | "--fallback-model"
            | "--settings"
            | "--setting-sources"
            | "--debug-file"
            | "--name"
            | "--plugin-dir"
            | "--plugin-url",
        ) => Arity::One,
        (
            Provider::Claude,
            "--allowed-tools" | "--allowedTools" | "--disallowed-tools" | "--disallowedTools"
            | "--tools" | "--add-dir" | "--mcp-config" | "--file" | "--betas",
        ) => Arity::Many,
        (
            Provider::Claude,
            "--verbose"
            | "--brief"
            | "--bare"
            | "--safe-mode"
            | "--tmux"
            | "--strict-mcp-config"
            | "--disable-slash-commands"
            | "--include-hook-events"
            | "--exclude-dynamic-system-prompt-sections"
            | "--dangerously-skip-permissions"
            | "--allow-dangerously-skip-permissions",
        ) => Arity::Zero,
        (
            Provider::Codex,
            "--model"
            | "--config"
            | "--image"
            | "--sandbox"
            | "--permission-profile"
            | "--profile"
            | "--local-provider"
            | "--add-dir"
            | "--output-schema"
            | "--color"
            | "--enable"
            | "--disable",
        ) => Arity::One,
        (
            Provider::Codex,
            "--oss"
            | "--strict-config"
            | "--ignore-user-config"
            | "--ignore-rules"
            | "--full-auto"
            | "--approve-for-me"
            | "--skip-git-repo-check"
            | "--dangerously-bypass-approvals-and-sandbox"
            | "--yolo"
            | "--dangerously-bypass-hook-trust",
        ) => Arity::Zero,
        // Unknown flags retain an escape hatch without requiring this frontend to
        // track every release. A flag-looking value must use --name=value.
        _ => Arity::Optional,
    }
}

fn check_config(run: &RunOptions, option: &str, value: &str) -> Result<(), RunError> {
    let Some((key, _)) = value.split_once('=') else {
        return Ok(()); // Leave malformed native configuration to the provider.
    };
    // Parsing a dummy value handles TOML quoted/dotted keys without needing to
    // understand Codex's fallback-to-string behavior for the actual value.
    let table = format!("{} = 0", key.trim()).parse::<toml::Table>();
    let Ok(table) = table else { return Ok(()) };
    for key in table.keys() {
        let conflict = match key.as_str() {
            "sandbox_mode"
            | "sandbox_workspace_write"
            | "approval_policy"
            | "permissions"
            | "default_permissions"
            | "permission_profile"
                if run.access.is_some() =>
            {
                return Err(RunError::invalid(format!(
                    "native {option} configuration key {key} {NETWORK_CONFLICT}"
                )));
            }
            "allow_login_shell"
            | "project_doc_max_bytes"
            | "profile"
            | "profiles"
            | "features"
            | "mcp_servers"
            | "notify"
            | "hooks"
                if run.access.is_some() =>
            {
                return Err(RunError::invalid(format!(
                    "native {option} configuration key {key} conflicts with --access"
                )));
            }
            "model" => run.model.is_some(),
            "model_reasoning_effort" => run.effort.is_some(),
            "output_schema" | "json_schema" => run.schema.is_some(),
            "cwd" => true,
            "prompt"
            | "input_format"
            | "output_format"
            | "output_last_message"
            | "json"
            | "session_id"
            | "thread_id"
            | "ephemeral" => true,
            _ => false,
        };
        if conflict {
            return Err(RunError::invalid(format!(
                "native configuration key {key} conflicts with due's managed options"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Access, result::ErrorKind};

    fn check(provider: Provider, args: Vec<String>, option: &str) {
        let mut run = RunOptions::new(provider);
        run.native_args = args;
        run.validate_native_args().unwrap();
        for mode in [Access::Read, Access::Edit] {
            run.access = Some(mode);
            let error = run.validate_native_args().unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidInput);
            assert!(
                error.message.contains(option) && error.message.contains("conflicts with --access"),
                "{error:?}"
            );
        }
    }

    #[test]
    fn native_access_conflicts_require_an_access_mode() {
        for (provider, options, switches) in [
            (
                Provider::Claude,
                &[
                    "--permission-mode",
                    "--permission-prompts",
                    "--settings",
                    "--setting-sources",
                    "--tools",
                    "--allowedTools",
                    "--allowed-tools",
                    "--disallowedTools",
                    "--disallowed-tools",
                    "--mcp-config",
                    "--add-dir",
                    "--plugin-dir",
                    "--plugin-url",
                    "--name",
                    "-n",
                ][..],
                &[
                    "--strict-mcp-config",
                    "--chrome",
                    "--no-chrome",
                    "--bare",
                    "--dangerously-skip-permissions",
                    "--allow-dangerously-skip-permissions",
                ][..],
            ),
            (
                Provider::Codex,
                &[
                    "--sandbox",
                    "-s",
                    "--permission-profile",
                    "--add-dir",
                    "--profile",
                    "-p",
                    "--enable",
                    "--disable",
                ][..],
                &[
                    "--full-auto",
                    "--yolo",
                    "--dangerously-bypass-approvals-and-sandbox",
                    "--approve-for-me",
                    "--ignore-user-config",
                    "--ignore-rules",
                ][..],
            ),
        ] {
            for &option in options {
                check(provider, vec![option.into(), "value".into()], option);
            }
            for &option in switches {
                check(provider, vec![option.into()], option);
            }
            for &option in options.iter().chain(switches) {
                check(provider, vec![format!("{option}=value")], option);
            }
        }
        check(Provider::Claude, vec!["-nvalue".into()], "-n");
        for option in ["-s", "-p"] {
            check(Provider::Codex, vec![format!("{option}attached")], option);
        }
    }

    #[test]
    fn access_checks_top_level_codex_config_keys_in_all_forms() {
        for key in [
            "sandbox_mode",
            "approval_policy",
            "sandbox_workspace_write",
            r#""sandbox_workspace_write".network_access"#,
            "allow_login_shell",
            "project_doc_max_bytes",
            "profile",
            "profiles",
            "features",
            "mcp_servers",
            "notify",
            "permissions",
            "default_permissions",
            "permission_profile",
            "hooks",
            r#""features".plugins"#,
            "mcp_servers.local.command",
        ] {
            let assignment = format!("{key}=false");
            for option in ["--config", "-c"] {
                check(
                    Provider::Codex,
                    vec![option.into(), assignment.clone()],
                    option,
                );
                check(
                    Provider::Codex,
                    vec![format!("{option}={assignment}")],
                    option,
                );
            }
            check(Provider::Codex, vec![format!("-c{assignment}")], "-c");
        }
        let mut run = RunOptions::new(Provider::Codex);
        run.access = Some(Access::Read);
        run.native_args = vec![
            "--config=other.approval_policy=true".into(),
            "--unknown=value".into(),
        ];
        run.validate_native_args().unwrap();
    }

    #[test]
    fn native_network_controls_point_to_due_net_even_when_enabled() {
        for (provider, args) in [
            (
                Provider::Claude,
                vec!["--settings", r#"{"sandbox":{"network":{}}}"#],
            ),
            (
                Provider::Codex,
                vec!["-csandbox_workspace_write.network_access=true"],
            ),
            (
                Provider::Codex,
                vec!["--config", "permissions.example.network.enabled=true"],
            ),
            (
                Provider::Codex,
                vec!["--config=default_permissions=example"],
            ),
            (Provider::Codex, vec!["--permission-profile=example"]),
        ] {
            let mut run = RunOptions::new(provider);
            run.access = Some(Access::Read);
            run.net = true;
            run.native_args = args.into_iter().map(str::to_owned).collect();
            assert!(
                run.validate_native_args()
                    .unwrap_err()
                    .message
                    .contains("use --net")
            );
        }
    }

    #[test]
    fn unrelated_native_access_conflicts_omit_the_net_hint() {
        for (provider, args) in [
            (
                Provider::Claude,
                vec!["--settings", r#"{"model":"example"}"#],
            ),
            (Provider::Claude, vec![r#"--settings={"model":"example"}"#]),
            (Provider::Claude, vec!["--settings", "settings.json"]),
            (Provider::Codex, vec!["--profile", "work"]),
            (Provider::Codex, vec!["-pwork"]),
            (Provider::Codex, vec!["--config", "profile=work"]),
        ] {
            let mut run = RunOptions::new(provider);
            run.access = Some(Access::Read);
            run.native_args = args.into_iter().map(str::to_owned).collect();
            let message = run.validate_native_args().unwrap_err().message;
            assert!(message.ends_with("conflicts with --access"), "{message}");
        }
    }
}
