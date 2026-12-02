---
description: Read when checking which environment variables Due reads for runs and plugin installs, and their defaults.
---

# Environment variables

Due reads these variables from the environment it starts in. A worker's own
environment is a separate matter: see the environment policy in
`delegate/references/run.md`. `due COMMAND --help` lists the variables for
each command in this build.

## All commands

| Variable | Effect | Default |
| --- | --- | --- |
| `NO_COLOR` | Suppresses terminal color in help and argument errors | Color where supported |

## `due run`

| Variable | Effect | Default |
| --- | --- | --- |
| `DUE_PROFILES_DIR` | Named profile directory. Must be absolute | Unset |
| `XDG_CONFIG_HOME` | Base for `due/profiles` when `DUE_PROFILES_DIR` is unset. Must be absolute | Unset |
| `HOME` | Base for `.config/due/profiles` when neither is set, and for native session roots. Profile lookup needs an absolute value | From the system |
| `DUE_WORKER_DEPTH` | The caller's worker depth. Due sets it to that value plus one for the worker. Absent or invalid counts as zero | `0` |
| `DUE_MAX_WORKER_DEPTH` | Deepest worker allowed. Zero blocks every run. An invalid value uses the default | `2` |
| `PATH` | Lookup for the provider executable and the editor. `--binary PATH` overrides the provider lookup | From the system |
| `VISUAL`, `EDITOR` | Editor for `--editor` on Unix. Blank values are skipped | `vi` |
| `TMPDIR` | Temporary directory on Unix, including editor files and schema snapshots | System default |
| `TMP`, `TEMP` | Temporary parent directory on Windows, in that order | System default |
| `CLAUDE_CONFIG_DIR` | Claude session and process-record root for resume checks, and the user settings read for deny rules | `~/.claude` |
| `CODEX_HOME` | Codex session, archive and writer-lock root for resume checks | `~/.codex` |
| `PILOT_STATE_DIR` | Pilot state and holder root for resume checks | `~/.local/state/pilot` |

The first set variable among `DUE_PROFILES_DIR`, `XDG_CONFIG_HOME` and
`HOME` selects the profile directory, even if it does not exist. Set
`DUE_PROFILES_DIR` if none is set.

With `--access` or request `access`, Due keeps the selected provider's
sign-in and endpoint variables for the worker:

| Provider | Variables |
| --- | --- |
| Claude | `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_OAUTH_TOKEN`, `CLAUDE_CONFIG_DIR` |
| Codex | `OPENAI_API_KEY`, `CODEX_API_KEY`, `CODEX_ACCESS_TOKEN`, `OPENAI_BASE_URL`, `CODEX_HOME`, `CODEX_CA_CERTIFICATE` |

Claude also keeps the Bedrock and Vertex routing names listed in
`delegate/references/run.md`. Pass any other caller variable with
`--env NAME` or the request's `env` list. With `--net`, Due removes `TMUX`,
`TMUX_PANE` and `SSH_AUTH_SOCK` and refuses them as pass-throughs. JSON
results and plans report the policy in `env.mode` and the names in
`env.removed`, `env.passed` and `env.not_set`.

## `due plugin`

| Variable | Effect | Default |
| --- | --- | --- |
| `XDG_DATA_HOME` | Parent of the managed package directory `due`. Must be absolute; a relative value is an error | Unset |
| `HOME` | Base for `.local/share/due` when `XDG_DATA_HOME` is unset | From the system |
| `PATH` | Lookup for the `claude` and `codex` host executables unless `--claude-bin` or `--codex-bin` is given | From the system |
| `CODEX_HOME` | Location of `hooks.json` for `--hook` and of `config.toml`, whose `[mcp_servers.due]` table overrides the plugin server | `~/.codex` |

`--install-dir` replaces the package directory lookup. Use the same value
for install, status and uninstall.

## Other commands

`due mcp` reads `DUE_MCP_CLAUDE_BINARY` and `DUE_MCP_CODEX_BINARY` for the
provider executables. `due repl` reads `DUE_MCP_REPL`. `due session`,
`due pilot` and `due recall` read native state roots and their own settings.
Read `due mcp --help`, `due repl --help`, `due session --help`,
`due pilot --help` and `due recall --help` for builds that include them.
