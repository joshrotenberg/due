---
name: configure
description: Use when setting up how Due runs workers, writing request files or named profiles, or choosing access, environment and plugin options.
metadata:
  kind: tool
---

# Configure Due

Due reads its settings from these places:

| Where | What it sets | Read |
| --- | --- | --- |
| `due run` flags | One run: provider, model, effort, access, `--net`, `--env-mode`, `--env`, cwd, timeout, schema, resume, native arguments after `--` | `due run --help` |
| Request file or named profile | The same fields as JSON, plus standing `instructions`. `--request FILE`, `--profile NAME`, `--list-profiles` | `configure/references/requests.md` |
| Plugin install options | `--host`, `--install-dir`, `--mcp`, `--hook`, host executables | `due plugin install --help` |
| Environment variables | Profile directory, package directory, worker depth, editor, provider variables kept under an access mode | `configure/references/environment.md` |
| Provider configuration | Claude settings and deny rules, Codex `config.toml` and execution rules, sign-in | `configure/references/providers.md` |

Per field, an explicit flag wins, then the request or profile, then the
provider default. Omission inherits. Native arguments after `--` replace the
whole `native_args` list. Due keeps no configuration store besides the
profile directory. A worker reads provider configuration as described in
`configure/references/providers.md`, which depends on the access mode.

## Define a profile set with the user

1. Ask which kinds of assignments they run, for example implementation,
   review, research and quick mechanical fixes.
2. Propose one profile per kind. Size each with the table in
   `delegate/SKILL.md`, and choose provider, model or effort tier, `access`,
   `env_mode`, `timeout`, `native_args` and `instructions`. Leave out fields
   the provider default should decide. Map a tier to a model only where the
   user names one. An illustrative implementation profile:

   ```json
   {
     "schema_version": 1,
     "provider": "claude",
     "model": "<standard-tier model>",
     "effort": "medium",
     "access": "edit",
     "env_mode": "allowlist",
     "timeout": "45m",
     "instructions": "<standing guidance for implementation assignments>"
   }
   ```

3. Run `due run --list-profiles` to find the profile directory, or set
   `DUE_PROFILES_DIR` to the directory the user chooses. Keep it outside
   every directory a worker can write. Save each profile as `NAME.json`.
4. Check each with
   `due run --profile NAME -p 'Check this profile.' --dry-run --output json`.
   A plan validates the merge, not login, model availability or native
   option support.
5. After real runs, compare results with the profiles: `status`, retries,
   `provenance.requested`, `provenance.configured`, `provenance.cli`,
   `permission_denials`, `env` and `cleanup`. Propose changes, such as a
   higher effort tier, a longer timeout, an `--env` pass-through or a
   narrower allowlist, and check the edited profile again.

## Write a one-off request file

Start from `{"schema_version":1,"provider":"codex"}` and add only the fields
the run needs. Compare it with `due schema request`, then preview it with
`due run --request FILE --stdin --dry-run --output json < task.txt`.
`--request -` reads the request from stdin. Field rules, path resolution and
examples are in `configure/references/requests.md`.

## Choose access, environment and native arguments

1. Choose `access`: `read` for inspection and sandboxed commands, `edit` to
   also change the working directory, or omit it to keep the provider's own
   settings and permissions.
2. With an access mode, keep `env_mode` at `filter` or set `allowlist`, and
   list required caller variables in `env`. Add `net: true` only when
   commands need the network.
3. Without an access mode, put native permission controls in `native_args`.
   Access modes reject the native permission options listed in
   `due run --help`.
4. Probe with a one-line run on the real profile, cwd and hooks: ask the
   worker to run one permitted command and report its output. Check the
   output, `permission_denials` and `env` in the JSON result.

## Install or update the plugin

1. Preview with `due plugin install --dry-run`, adding the intended
   `--host`, `--mcp`, `--hook` and `--install-dir` values.
2. Apply the same command without `--dry-run`. Repeat every option you want
   to keep. An omitted `--mcp` or `--hook` is removed.
3. Run `due plugin status` with the same `--host` and `--install-dir`, and
   check `update_available`, `mcp`, `hook` and, for Codex, `mcp_config`.
4. Reload plugins or start a fresh host session.

## References

File paths are relative to the skills root, the plugin's `skills/` directory.
For a path `PATH`, use `due skills show PATH` in the CLI or `skill://due/PATH`
over MCP.

- `configure/references/requests.md` covers request and profile fields,
  named profiles, instructions, precedence and examples.
- `configure/references/environment.md` lists the environment variables
  `due run` and `due plugin` read, with defaults.
- `configure/references/providers.md` describes how provider settings apply
  under each access mode.
- `setup/references/mcp.md` (MCP builds) covers MCP worker catalogs.
