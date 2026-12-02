---
description: Read when checking how Claude settings and deny rules, or Codex config.toml and execution rules, apply to a one-shot run under each access mode.
---

# Provider configuration per access mode

A `due run` worker is a provider CLI. Which of the provider's own
configuration files it reads depends on whether the run has an access mode,
from `--access` or request `access`. Due does not make the two providers'
policies equivalent and does not verify effective permissions. Probe a
profile before relying on it.

| | No access mode | `read` or `edit` |
| --- | --- | --- |
| Provider settings | User, project and managed settings for the cwd in noninteractive mode | Due's generated policy. Caller settings, hooks, plugins, configured MCP servers, memory and project instruction files are skipped |
| Permission controls | Native options in `native_args` | Due's access policy. Native permission options are rejected |
| Environment | The caller's environment, minus calling-session markers and host integration variables | The `filter` or `allowlist` policy, plus `env` pass-throughs |
| Network for commands | The provider's own settings | Off. `--net` or `net: true` requests it |

Without an access mode, the worker starts like the provider CLI would in
that cwd, so account hooks, instruction files and permission rules apply.
Due cannot read the calling session's effective permission mode, temporary
grants or approvals. Carry the user's authorization in the prompt.

## Claude

Without an access mode, Claude loads its normal settings. Add native
controls such as `--permission-mode`, `--allowedTools`, `--disallowedTools`
or `--tools` in `native_args` when the assignment calls for them.
`acceptEdits` permits file edits, but shell commands still need an allow
rule. `dontAsk` denies anything that would need approval. A PreToolUse hook
can rewrite a command before rules match, so an allow or deny entry can miss
the command that actually runs.

With an access mode, Due generates the settings and carries over
`permissions.deny` entries from these files. A matching deny takes
precedence over Due's grants.

- `$CLAUDE_CONFIG_DIR/settings.json`, default `~/.claude/settings.json`.
- `.claude/settings.json` and `.claude/settings.local.json` in the run's
  working directory and at its repository root when they differ.
- `/Library/Application Support/ClaudeCode/managed-settings.json` on macOS
  or `/etc/claude-code/managed-settings.json` on Linux, then non-hidden
  `*.json` files in the adjacent `managed-settings.d/`, in filename order.

User, project and local files must belong to the caller. Managed files must
belong to root or the caller and have no group or world write permission.
Due skips symlinked files and settings directories and reports each skip. A
malformed or unreadable file stops the run. The JSON result's `deny_files`
lists each applied file and its rule count. Claude also drops the caller's
model and effort environment overrides and denies writes to Git
directories.

## Codex

Without an access mode, Codex reads `$CODEX_HOME/config.toml` (default
`~/.codex/config.toml`), its execution rules and managed policy. `-c key=value`
entries in `native_args` override configuration keys for the run, for
example `sandbox_mode="workspace-write"` with `approval_policy="never"`.
`configure/references/requests.md` has a complete workspace profile.

With an access mode, `codex exec` receives `--ignore-user-config` and
`--ignore-rules`, so `config.toml` and execution rules do not apply. Codex
still loads `~/.codex/AGENTS.md` and can list standalone user skills. Due
rejects `-c` keys that change the access policy, including `sandbox_mode`,
`approval_policy`, `sandbox_workspace_write`, `profile`, `profiles`,
`features`, `mcp_servers`, `permissions` and `hooks`. Other keys pass
through. Codex relies on Git directories lying outside its writable roots;
in `edit`, a Git directory under the caller's `TMPDIR` is writable.

A `[mcp_servers.due]` table in `config.toml` takes precedence over the
plugin's MCP server for Codex sessions. `due plugin status` reports it as
`mcp_config: "overrides_plugin"`.

## Rejected native options under an access mode

`due run --help` lists the full set. In short:

- Claude: permission mode and prompts, settings and setting sources, tool
  lists and allow or deny rules, MCP configuration, added directories,
  plugin directories, session names, `--bare`, Chrome switches and
  permission bypass flags.
- Codex: `--sandbox`, permission profiles, `--full-auto`, bypass flags,
  `--add-dir`, `--profile`, feature switches, `--ignore-user-config` and
  `--ignore-rules`, plus the `-c` keys above.

Put `--net` before `--` to enable networking under an access mode.

## Probe the result

`due run --dry-run` previews the arguments only. For a profile you will
rely on, run one short assignment on the real profile, cwd and hooks: ask
the worker to run one permitted command and report its output, then check
the output. For a required block, try a harmless equivalent and confirm it
was refused. In the JSON result, read `permission_denials` (Claude),
`deny_files`, `env` and `access`. The absence of `permission_denials` does
not prove a command ran.
