# Access modes and environment

An access mode asks the provider to run the worker inside the provider's own
operating-system sandbox with a fixed permission policy, isolated from the
caller's provider configuration. Due does not implement a sandbox. Its
contract is the environment and the controls it gives the provider.

This page specifies the policy for `due run`. [Workers](workers.md#access)
and [Pilot](pilot.md#access) state where they differ.

## Modes

| Mode | Selected by | What Due requests |
| --- | --- | --- |
| inherit | No access field | Nothing. The provider uses its own settings and permissions. Only the [baseline environment policy](#baseline-policy) applies. |
| `read` | `--access read`, request `access: "read"` | File reads and sandboxed commands, with no file changes in the working directory. |
| `edit` | `--access edit`, request `access: "edit"` | As `read`, plus changes inside the working directory. |

`net`, an explicit `env_mode`, and pass-through names are valid only with
`read` or `edit`.

These are requests to the provider. What Due can confirm about them is in
[requested, verified and unknown](#requested-verified-and-unknown). A result
that reports `access: "read"` states what was requested, not what was
enforced.

## Policy requests

Under `read` and `edit` the implementation MUST request each property below
through the provider's own controls. The controls used with the provider
versions observed today are in the
[compatibility notes](#compatibility-notes).

| Property requested | `read` | `edit` |
| --- | --- | --- |
| The worker is never prompted for approval. An action outside the policy fails inside the turn, and the turn can still succeed. | Yes | Yes |
| Commands run in the provider's sandbox. Claude: commands outside it are refused and the run fails if the sandbox is unavailable. | Yes | Yes |
| The caller's provider settings, hooks, plugins, configured MCP servers, memory and project instruction files are not loaded. | Yes | Yes |
| The tool set is limited to reading, searching and running commands. | Yes | Plus editing and writing files |
| Writes in the working directory | Denied | Allowed |
| Writes to Git metadata of the working directory, including linked worktree metadata | Denied | Claude: denied explicitly. Codex: not addressed, see below. |
| Network access from commands | Off unless `net` | Off unless `net` |
| Claude deny rules from the caller's settings | Applied | Applied |

An access mode MUST be refused before the provider starts when the policy
cannot be expressed:

| Case | Error kind |
| --- | --- |
| Claude: the working directory or one of its Git directories contains a character with meaning in Claude's rule patterns: `* ? [ ] { } \ ( )` | `invalid_input` |
| Claude: the generated settings, including imported deny rules, exceed the size the provider accepts as one argument | `invalid_input` |
| Claude: the platform has no numeric user ID | `unsupported` |
| Claude: neither `HOME` nor `CLAUDE_CONFIG_DIR` locates the user's settings | `invalid_input` |

## Requested, verified and unknown

Due verifies an access policy only where the table says so. Everywhere else
the policy is a request, and its effect depends on the provider.

| Launch | Provider | Requested | Verified by Due | Unknown to Due |
| --- | --- | --- | --- | --- |
| `due run`, MCP `run` | Claude | Every property in [policy requests](#policy-requests) | Nothing at run time. Denials the provider reports are relayed in `permission_denials`. | Whether each setting took effect. Whether administrator-managed provider settings changed it. |
| `due run`, MCP `run` | Codex | Every property, except that Git metadata is protected only by lying outside the writable roots | Nothing at run time. | Whether each setting took effect. Network behavior of `read` with `net`. |
| Resident worker | Claude | As for a run. Networking is not available. | Due itself denies every permission request the provider sends. | As for a run. |
| Resident worker | Codex | Sandbox mode and approval policy `never`, as launch settings and again when the thread is opened. User configuration and rules cannot be switched off. | The policy the provider reports when it opens the thread. See [workers](workers.md#access). | Network access, the `/tmp` exclusion and the writable roots when the provider omits them from its report. Allow rules and MCP servers from user configuration. |
| Pilot | Claude | As for a run, with a permission mode that can ask in the terminal under `--manual` | Nothing. | As for a run. With `--manual`, whatever a person approves. |
| Pilot | Codex | Sandbox mode and approval policy as launch settings | Nothing. | Everything the user's configuration and allow rules add. |
| Any, inherit | Either | Nothing | Nothing | Everything. |

Temporary directories are writable in ways the mode names do not suggest:

| Mode | Provider | Writable outside the working directory |
| --- | --- | --- |
| `read` | Claude | Claude's own temporary area, `/tmp/claude-UID`. |
| `read` | Codex | None requested. |
| `edit` | Claude | On macOS, the per-user temporary directory, which Due grants. |
| `edit` | Codex | The directory named by the caller's `TMPDIR`. Due asks Codex to exclude `/tmp` but not that directory, so a Git directory or other data under it is writable. |

Commands can read files outside the working directory in both modes.

## Environment policy

Variable names are compared exactly. On platforms whose environment names are
case-insensitive, names are compared after ASCII uppercasing.

### Baseline policy

The baseline applies to every worker Due starts, on every surface, with or
without an access mode.

- `DUE_WORKER_DEPTH` MUST be set as described in [worker
  depth](run.md#worker-depth).
- Every calling-session marker MUST be removed.

A calling-session marker is a variable that a provider or host sets to tell
its own child processes which session, client or sandbox they belong to. A
name is a marker when it is in the
[marker inventory](#calling-session-marker-inventory), or when it starts with
`CLAUDE_CODE_` and any of these holds: it contains `SESSION`, `MESSAGING` or
`BRIDGE`; one of its underscore-separated parts is `SSE`; or it ends with
`_PORT`, `_SOCKET` or `_PID`.

Without an access mode the worker inherits every other variable unchanged.

### Filtered environment

With `read` or `edit` the worker starts from an empty environment. The
default policy is `filter`. For either policy, each variable of Due's own
environment is considered once, in this order:

| Step | Condition | Outcome |
| --- | --- | --- |
| 1 | The name is not valid UTF-8. | Dropped, not reported. |
| 2 | The name is one Due sets for the worker. | Replaced by Due's value, not reported as removed. |
| 3 | The value is not valid UTF-8. | Removed. |
| 4 | The name is a calling-session marker. | Removed. |
| 5 | The provider is Claude and the name is `ANTHROPIC_MODEL`, `CLAUDE_CODE_EFFORT_LEVEL` or `CLAUDE_EFFORT`. | Removed. |
| 6 | `net` is on and the name is `TMUX`, `TMUX_PANE` or `SSH_AUTH_SOCK`. | Removed. |
| 7 | The name is a requested pass-through name. | Kept and reported as passed. |
| 8 | The name is a [provider variable](#provider-variables) of the selected provider. | In `allowlist`, removed if the value contains a URL password. Otherwise kept. |
| 9 | The name is a provider variable of the other provider. | Removed. |
| 10 | In `filter`, the name is [secret-looking](#secret-looking-names). In `allowlist`, the name is outside the [allowlist](#allowlist). | Removed. |
| 11 | The value fails the [value check](#value-check). | Removed. |
| 12 | Otherwise. | Kept. |

Variables Due sets for the worker:

| Name | Value | When |
| --- | --- | --- |
| `DUE_WORKER_DEPTH` | Caller depth plus one | Always. |
| `CLAUDE_CODE_DISABLE_BACKGROUND_TASKS` | `1` | Claude. |
| `CLAUDE_CODE_DISABLE_AUTO_MEMORY` | `1` | Claude. |
| `CLAUDE_CODE_DISABLE_CLAUDE_MDS` | `1` | Claude. |

### Provider variables

| Provider | Names |
| --- | --- |
| Claude | `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_OAUTH_TOKEN` |
| Codex | `OPENAI_API_KEY`, `CODEX_API_KEY`, `CODEX_ACCESS_TOKEN`, `OPENAI_BASE_URL` |

In `filter`, the selected provider's variables skip the name and value
checks. In `allowlist`, these variables undergo the URL password check.
Kept values can be exposed to commands the provider runs.

### Allowlist

`--env-mode allowlist` or request `env_mode: "allowlist"` admits this baseline
and the selected provider's extra names at step 10. Step 11 still checks their
values. Use `--env` or request `env` for a proxy or provider URL that contains
a password, for cloud credentials, and for routing variables outside the
Bedrock and Vertex lists below. Those are the only cloud routes with
allowlisted switches and settings.

| Group | Names |
| --- | --- |
| System | `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TMPDIR`, `TZ` |
| Locale and terminal | `LANG`, `LANGUAGE`, `TERM`, `COLORTERM` |
| Locale categories | `LC_ALL`, `LC_CTYPE`, `LC_COLLATE`, `LC_MESSAGES`, `LC_MONETARY`, `LC_NUMERIC`, `LC_TIME`, `LC_ADDRESS`, `LC_IDENTIFICATION`, `LC_MEASUREMENT`, `LC_NAME`, `LC_PAPER`, `LC_TELEPHONE` |
| XDG directories | `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR` |
| Proxies | `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` and their lowercase forms |
| TLS trust | `SSL_CERT_FILE`, `SSL_CERT_DIR`, `NODE_EXTRA_CA_CERTS` |
| Claude | `CLAUDE_CONFIG_DIR` |
| Claude on Bedrock | `CLAUDE_CODE_USE_BEDROCK`, `AWS_REGION`, `AWS_DEFAULT_REGION`, `AWS_PROFILE`, `AWS_CONFIG_FILE` |
| Claude on Vertex | `CLAUDE_CODE_USE_VERTEX`, `CLOUD_ML_REGION`, `ANTHROPIC_VERTEX_PROJECT_ID` |
| Codex | `CODEX_HOME`, `CODEX_CA_CERTIFICATE` |

### Secret-looking names

The check ignores ASCII case. A name is exempt when it is `PWD`, `OLDPWD` or
`GOOGLE_APPLICATION_CREDENTIALS`, or ends with `_FILE`, `_PATH`, `_DIR` or
`_TTL_MS`. Otherwise it is secret-looking when any of these holds:

- It is `ANTHROPIC_CUSTOM_HEADERS` or starts with `OP_SESSION_`.
- It ends with `_KEY`, `_PASS`, `_PWD`, `_AUTH`, `_PAT`, `_DSN` or
  `_SESSION`.
- It contains `SECRET`, `PASSWORD`, `PASSWD`, `PASSPHRASE`, `CREDENTIAL`,
  `COOKIE`, `AUTH_CONFIG`, `WEBHOOK`, `API_KEY`, `APIKEY`, `ACCESS_KEY` or
  `PRIVATE_KEY`.
- It contains `TOKEN` at a position where the next characters are not `S` or
  `IZER`.

### Value check

The value check applies to exempt names as well. A value fails when either
holds:

- [Secret redaction](recall.md#redaction) would change it.
- It contains a URL with a password. The check looks for a scheme that
  starts with a letter, then `://`, then an authority of the form
  `user:password@host` with a nonempty password and host. Extra slashes or
  backslashes immediately after `://` are skipped. A user name alone, a
  host with a port, or a password-free file URL passes.

### Pass-through names

`--env NAME` or request `env` can restore a variable removed by either policy
in steps 8 through 11.
Names are checked in two stages.

Name checks, applied to a request file's list when it is read and to the
merged list: each name MUST be nonempty and MUST NOT contain `=` or NUL, and
these names are invalid input:

- `ANTHROPIC_MODEL`, `CLAUDE_CODE_EFFORT_LEVEL` and `CLAUDE_EFFORT`, for
  either provider.
- Any calling-session marker.
- Any variable Due sets for the worker.

Network exclusions, applied to the merged list only: with `net`, the names
`TMUX`, `TMUX_PANE` and `SSH_AUTH_SOCK` are invalid input.

A requested name that is absent from Due's environment is not an error. It is
reported in `not_set`.

### Environment report

Results and plans describe the changes in an `env` object. Values are never
reported except for the variables Due sets.

| Key | Content |
| --- | --- |
| `mode` | `filter` or `allowlist` for a run under an access mode. Omitted under inherited access. |
| `set` | Map of names Due sets to their values. |
| `removed` | Sorted names removed from the worker's environment. |
| `passed` | Sorted requested names that were present and kept. Omitted when empty. |
| `not_set` | Sorted requested names that were absent. Omitted when empty. |
| `cloud_auth` | Hints for Claude cloud sign-in. Omitted when empty. |

Without an access mode, `set` holds `DUE_WORKER_DEPTH` and `removed` lists the
markers that were present.

A `cloud_auth` entry is produced for Claude when a routing switch is on and
the environment policy removed credentials that route can use. A switch is
on when its value, trimmed and lowercased, is `1`, `true`, `yes` or `on`. Each entry has
`switch` and `pass`, the removed names to pass explicitly.

| Switch | Credential names |
| --- | --- |
| `CLAUDE_CODE_USE_BEDROCK` | `AWS_ACCESS_KEY_ID`, `AWS_BEARER_TOKEN_BEDROCK`, `AWS_CONTAINER_AUTHORIZATION_TOKEN`, `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE`, `AWS_CONTAINER_CREDENTIALS_FULL_URI`, `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`, `AWS_SECRET_ACCESS_KEY`, `AWS_SECURITY_TOKEN`, `AWS_SESSION_TOKEN`, `AWS_SHARED_CREDENTIALS_FILE`, `AWS_WEB_IDENTITY_TOKEN_FILE` |
| `CLAUDE_CODE_USE_VERTEX` | `CLOUDSDK_AUTH_ACCESS_TOKEN`, `CLOUDSDK_AUTH_ACCESS_TOKEN_FILE`, `CLOUDSDK_AUTH_AUTHORIZATION_TOKEN_FILE`, `CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE`, `GOOGLE_APPLICATION_CREDENTIALS`, `GOOGLE_OAUTH_ACCESS_TOKEN` |

## Claude deny rules

An access mode stops Claude Code from loading the caller's settings files.
So that existing deny rules still apply, Due MUST import the
`permissions.deny` entries of those files and pass them in the generated
settings. Nothing else is imported. This applies on Unix. On other platforms
no rules are imported.

Sources are read in this order:

| Order | File | Base for anchoring |
| --- | --- | --- |
| 1 | `settings.json` in the Claude configuration directory | That directory |
| 2 | `.claude/settings.json` and `.claude/settings.local.json` in the working directory | The working directory |
| 3 | The same two files in the nearest ancestor that contains `.git`, when the working directory does not contain `.git` itself | That ancestor |
| 4 | The managed settings file | The working directory |
| 5 | Each `*.json` file in `managed-settings.d` beside the managed file, sorted by name, skipping names that start with `.` | The working directory |

The Claude configuration directory is `CLAUDE_CONFIG_DIR` when set and
nonempty, else `.claude` under `HOME`. A relative value resolves against the
working directory, lexically, without following symbolic links. When neither
can be determined the run is invalid input.

The managed settings file is
`/Library/Application Support/ClaudeCode/managed-settings.json` on macOS and
`/etc/claude-code/managed-settings.json` on Linux. Other platforms have none.

Safety rules for each source:

- A missing file or directory is ignored without a report.
- A symbolic link, for the file or for its containing settings directory, is
  skipped with reason `symlink`.
- User, project and local files MUST be owned by the calling user. Otherwise
  the reason is `foreign_owner`.
- Managed files and the drop-in directory MUST be owned by the calling user
  or by the superuser, else `foreign_owner`, and MUST NOT be writable by
  group or others, else `group_or_world_writable`.
- A source of an unexpected file type, or one that changes identity between
  inspection and opening, is invalid input.
- The same file reached twice is read once, in its first position.
- A file larger than 8 MiB, a file that is not a JSON object, or a
  `permissions.deny` that is not an array of strings is invalid input.

Anchoring: a rule of the form `Tool(/pattern)` for `Read`, `Edit`, `Write`,
`MultiEdit` or `NotebookEdit`, whose pattern starts with exactly one `/`, is
relative to the settings file in Claude Code. Due MUST rewrite it to an
absolute pattern by inserting the base from the table. With base `/home/u`,
`Read(/keys/**)` becomes `Read(//home/u/keys/**)`. Every other rule is
copied unchanged. A base containing any of `* ? [ ] { } \ ( )` is invalid
input. Imported rules that would make the settings exceed the [size
limit](#claude-code-arguments) are invalid input.

Each inspected file is reported in `deny_files`:

| Shape | Meaning |
| --- | --- |
| `{"status":"applied","path":P,"count":N}` | The file was read and contributed N rules. |
| `{"status":"skipped","path":P,"reason":R}` | The file was not read. R is `symlink`, `foreign_owner` or `group_or_world_writable`. |

Text plans print `deny rules from "P": N` or
`skipped deny rules from "P": R` for each entry.

## Networking

Without `net`, the implementation MUST request that sandboxed commands have
no network access. With `net` it requests outbound access, connections to
local sockets, and local port binding, as far as the provider offers a
control for each.

Results and plans carry `net: true` and, where the provider limits or cannot
confirm the opt-in, a `net_note` string. Callers MUST NOT parse the note. The
settings and the current note texts are in
[network settings](#network-settings).

## Native options rejected under an access mode

In addition to the [general policy](run.md#native-argument-policy), these
native options are invalid input when an access mode is selected, in separated
and attached forms.

| Provider | Options |
| --- | --- |
| Claude | `--permission-mode`, `--permission-prompts`, `--settings`, `--setting-sources`, `--tools`, `--allowedTools`, `--allowed-tools`, `--disallowedTools`, `--disallowed-tools`, `--mcp-config`, `--strict-mcp-config`, `--add-dir`, `--plugin-dir`, `--plugin-url`, `--name`, `-n`, `--bare`, `--chrome`, `--no-chrome`, `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions` |
| Codex | `--sandbox`, `-s`, `--permission-profile`, `--full-auto`, `--yolo`, `--dangerously-bypass-approvals-and-sandbox`, `--approve-for-me`, `--add-dir`, `--profile`, `-p`, `--enable`, `--disable`, `--ignore-user-config`, `--ignore-rules` |
| Codex `-c` and `--config` top-level keys | `sandbox_mode`, `approval_policy`, `sandbox_workspace_write`, `allow_login_shell`, `project_doc_max_bytes`, `profile`, `profiles`, `features`, `mcp_servers`, `notify`, `permissions`, `default_permissions`, `permission_profile`, `hooks` |

The message for options that select permissions, sandboxing or networking
SHOULD tell the caller to use `--net` before `--`.

## Launch warnings

Before the provider starts, for a run that is not a dry run:

| Condition | Text stderr | Trace record |
| --- | --- | --- |
| A requested name is not set | `due: warning: requested environment variable "NAME" was not set` | `env_warning` |
| A `cloud_auth` hint exists | `due: warning: SWITCH is enabled. Pass the filtered credential variables with --env A --env B` | `env_warning` |
| A settings file was skipped | `due: warning: skipped deny rules from "P": R` | `settings_warning` |
| `net` is on | The network warning below | `network_enabled` |

Environment and settings warnings are written to stderr as text only when the
output format is `text` and stderr tracing is not JSON. The network warning
is written as text unless stderr tracing is JSON. A dry run emits only the
`cloud_auth` warnings.

The network warning is:

```text
[run: With --net, commands can reach any host, connect to any service listening on localhost, and use Unix sockets under the working and temporary directories where the provider sandbox permits it.]
```

## Security properties and limits

The implementation MUST NOT claim more than the following.

- The policy is enforced by the provider's sandbox and permission system.
  Native argument validation and environment filtering are not a sandbox.
- The environment filter covers the launch environment only. A command can
  still read files the sandbox exposes, including credentials on disk.
- Kept provider variables and passed variables can be read by commands the
  worker runs.
- On Linux a command running as the same user may read Due's own environment
  through the process file system when the sandbox exposes it.
- Claude denies writes to Git directories explicitly. Codex relies on Git
  directories lying outside its writable roots.

## Compatibility notes

Non-normative. This section records the provider controls the present
implementation uses to make the [policy requests](#policy-requests), for the
provider versions it was written against. Dry-run plans show these
arguments. An implementation for other provider versions makes the same
requests with whatever controls those versions offer.

### Calling-session marker inventory

Observed on Claude Code 2.1.332 and Codex 0.172.0. The inventory needs
review when either changes.

`AI_AGENT`, `CLAUDECODE`, `CLAUDE_AGENT_SDK_MCP_NO_PREFIX`,
`CLAUDE_AGENT_SDK_VERSION`, `CLAUDE_CODE_CHILD_NOTES_DIR`,
`CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_DESKTOP_APP_VERSION`,
`CLAUDE_CODE_EMIT_STARTUP_TIMING`, `CLAUDE_CODE_EMIT_TOOL_USE_SUMMARIES`,
`CLAUDE_CODE_ENABLE_ASK_USER_QUESTION_TOOL`,
`CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`,
`CLAUDE_CODE_EXECPATH`, `CLAUDE_CODE_HOST_SESSION_ID`,
`CLAUDE_CODE_HOST_SHORT_TEMP_DIRS`, `CLAUDE_CODE_MESSAGING_SOCKET`,
`CLAUDE_CODE_MESSAGING_TOKEN`, `CLAUDE_CODE_REPORT_FINDINGS`,
`CLAUDE_CODE_SDK_HAS_HOST_AUTH_REFRESH`, `CLAUDE_CODE_SESSION_ATTENDED`,
`CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`,
`CLAUDE_CODE_TERMINAL_MCP_TOOLS`, `CLAUDE_EFFORT`, `CLAUDE_PID`, `CODEX_CI`,
`CODEX_INTERNAL_ORIGINATOR_OVERRIDE`, `CODEX_SANDBOX`,
`CODEX_SANDBOX_NETWORK_DISABLED`, `CODEX_SESSION_ID`, `CODEX_THREAD_ID`,
`CODEX_TOOL_CALL_ID`, `CODEX_VERSION`.

### Claude Code arguments

Under `read` or `edit`, `due run` adds these arguments after its own options.

| Arguments | Notes |
| --- | --- |
| `--permission-mode dontAsk` | |
| `--permission-prompts none` | |
| `--strict-mcp-config --mcp-config {"mcpServers":{}}` | No MCP servers. |
| `--setting-sources ""` | No user, project or local settings. |
| `--settings JSON` | The generated settings below. |
| `--disable-slash-commands` | |
| `--no-chrome` | |
| `--name due-child:NAME` | NAME is the last component of the working directory. |
| `--tools Read,Glob,Grep,Bash` | `read`. |
| `--tools Read,Glob,Grep,Edit,Write,Bash` | `edit`. |
| `--allowedTools Bash Read` | `read`. |
| `--allowedTools Bash Read Edit(SCOPE)` | `edit`. |
| `--disallowedTools Edit(G)...` | `edit`. One entry per Git pattern G. |

Patterns use Claude Code's rule syntax, in which an absolute path is written
with one extra leading `/`. `SCOPE` covers the canonical working directory:
for `/work/repo` it is `//work/repo/**`. The Git patterns are the `.git`
entry of the working directory, here `//work/repo/.git/**`, plus one pattern
of the same form for each distinct directory printed by `git rev-parse
--path-format=absolute --git-dir --git-common-dir` run in the working
directory, when that command succeeds.

Generated settings:

| Key | Value |
| --- | --- |
| `permissions.deny` | The imported deny rules. The `permissions` key is omitted when there are none. |
| `disableAllHooks` | `true` |
| `crossSessionInbound` | `"refuse"` |
| `sandbox.enabled` | `true` |
| `sandbox.failIfUnavailable` | `true` |
| `sandbox.allowUnsandboxedCommands` | `false` |
| `sandbox.autoAllowBashIfSandboxed` | `true` |
| `sandbox.filesystem.denyWrite` | `//tmp/claude-UID/-*`, `//private/tmp/claude-UID/-*`, the Git patterns, and in `read` mode `SCOPE`. |
| `sandbox.filesystem.allowWrite` | `edit` on macOS only, when the per-user temporary directory starts with `/var/folders/`: that directory as an absolute pattern, and the same path under `/private`. For `/var/folders/x/T/` the entries are `//var/folders/x/T/` and `//private/var/folders/x/T/`. Omitted otherwise. |
| `sandbox.network` | Only with `net`. See [networking](#networking). |
| `sandbox.enableWeakerNetworkIsolation` | `true`, only with `net`. |

`UID` is the numeric ID of the calling user. The serialized settings are
kept under 128 KiB (131,072 bytes), the limit for one argument on Linux with
4 KiB pages. Larger settings are the size refusal in
[policy requests](#policy-requests).

### Codex arguments

Under `read` or `edit`, `due run` adds these arguments after its own options.

| Arguments | Notes |
| --- | --- |
| `--disable plugins --disable apps --disable hooks --disable multi_agent` | |
| `-c features.multi_agent_v2=false` | Codex 0.173 offers its collaboration tool when user config turns this feature on, even with `multi_agent` off. |
| `-c approval_policy="never"` | |
| `-c sandbox_mode="read-only"` | `read` without `net`. |
| `-c sandbox_mode="workspace-write"` | `edit`. |
| `-c default_permissions="pilot-net"` and `-c permissions.pilot-net={extends=":read-only",network={enabled=true}}` | `read` with `net`, in place of `sandbox_mode`. |
| `-c sandbox_workspace_write.network_access=true` | `edit` with `net`. |
| `-c sandbox_workspace_write.network_access=false` | Every other case. |
| `-c sandbox_workspace_write.exclude_slash_tmp=true` | |
| `-c allow_login_shell=false` | |
| `-c project_doc_max_bytes=0` | No project instruction files. |
| `--ignore-user-config --ignore-rules --skip-git-repo-check` | |

A native `--skip-git-repo-check` is dropped from the native arguments because
Due already supplies it.

A resident Codex worker gets the same arguments except the last row: the app
server accepts no flag to ignore user configuration. It would start every MCP
server in the user's `config.toml` and in a trusted project's
`.codex/config.toml`. Before starting it, Due runs
`codex <the arguments above> mcp list --json` with the worker's environment and
directory, and adds `-c mcp_servers.NAME.enabled=false` for each server listed
as enabled. Due never names a server Codex did not list, because Codex refuses
a configuration that turns off an unknown server. The launch is refused if the
listing fails, takes longer than 15 seconds, does not parse, or names a server
with characters other than ASCII letters, digits, `_` and `-`. The count is
reported as `mcp_servers_disabled` in `native_policy`.

Codex still loads `AGENTS.md` from its home
directory and can list standalone user skills.

### Network settings

| Provider | Access | Additional settings with `net` |
| --- | --- | --- |
| Claude | `read`, `edit` | `sandbox.network.allowedDomains` is `["*"]`. `sandbox.network.allowUnixSockets` lists the working directory, `/tmp/claude-UID`, and in `edit` the granted temporary directory. `sandbox.network.allowLocalBinding` is `true`. |
| Codex | `read` | The `pilot-net` permission profile shown above. |
| Codex | `edit` | `sandbox_workspace_write.network_access=true`. |

Current `net_note` texts:

| Provider | Access | `net_note` |
| --- | --- | --- |
| Claude | any | `Claude uses its sandbox proxy. Its macOS settings request scoped Unix sockets and access to any localhost service. Native settings indicate that Linux and WSL2 ignore the Unix socket path list and keep local ports in the sandbox network namespace. These capabilities have no live sandbox verification.` |
| Codex | `read` | `Codex read networking is unverified. The profile uses network.enabled=true. Due could not confirm that it enables outbound access, scoped Unix sockets, or local port binding.` |
| Codex | `edit` | None. |

### Observed capabilities

Observed on macOS with Claude Code 2.1.332 and Codex 0.171.0 without `net`:

| Capability | `read` | `edit` |
| --- | --- | --- |
| Read files in the working directory and elsewhere | Yes | Yes |
| Run commands | In the provider sandbox | In the provider sandbox |
| Change files in the working directory | No | Yes |
| Write Git metadata | No | Claude: no. Codex: only a Git directory under the caller's temporary directory. |
| Write outside the working directory and granted temporary directories | No | No |
| Write the per-user temporary directory | No | Yes |
| List processes | No | No |

The `net` settings have no live sandbox verification on macOS, Linux or WSL2.
