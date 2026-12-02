# Running a turn

Detailed operating rules for `due run`, request profiles, structured answers,
tracing, native passthrough, and results. Start with the
[introduction](../index.md) for the overview and quickstart.
`due run --help`, `due skills show NAME`, and `due schema NAME`
describe exactly what that build accepts. For resident sessions see the
[raw RPC](../mcp/rpc.md) reference.

Each `due run` invocation owns one foreground provider run; the caller and operating
system own concurrency, scheduling, and any later retry.

Due sets `DUE_WORKER_DEPTH` to the caller's depth plus one on every worker.
An absent or invalid caller depth counts as zero. The default maximum is 2,
so the first worker can delegate once more. A run that would exceed the
maximum fails before launch with `worker_depth_limit`. For three levels,
set `DUE_MAX_WORKER_DEPTH=3` in the caller's environment. Zero blocks even
a first run. An invalid maximum uses the default. Dry runs can still preview
the invocation at the limit.

## Recovering a result

Use `--result-file PATH` with a fresh path in an existing directory. Due reserves
the path before resolving the request and publishes one complete JSON result
when the run settles, regardless of stdout format. If you lose stdout, check
the path before retrying. A reservation failure is an intake error and follows
the selected stdout and trace formats.

These rules apply after Due has stopped and when nothing else removes or
replaces the file.

- **No file.** Due stopped before reserving the path, so no provider started.
- **Empty file.** Due reserved it and has yet to publish a result. The provider
  may still be running or may have already acted. Check the trace and
  `due session` before retrying. A failed final write can also leave it empty.
- **Nonempty file.** This is the authoritative result. Use its status, error
  and session ID to decide what to do next.

If a cleanup job could have removed the file during a run, use the trace and
`due session` to check whether the provider started. A hard kill during
publication can leave a `.due-result-*` temporary file in the directory.

Choose a fresh path for each attempt. Use `--correlation-id TEXT` to match a
result and the start of a trace to your caller's records.

## Shared options

| Option | Behavior |
| --- | --- |
| `--request FILE\|-` | Read a versioned JSON request or partial profile; explicit CLI values override it. |
| `--profile NAME` | Load a [named request profile](profiles.md#named-profiles). Conflicts with `--request`. |
| `--list-profiles` | Print the selected profile directory and available names. Accepts only `--output`. |
| `--provider claude\|codex` | Select the native CLI; required after merging request and flags. |
| `-p, --prompt TEXT` | Prompt text, replacing any profile prompt. |
| `--stdin` | Read the entire UTF-8 prompt, replacing any profile prompt. Conflicts with `--request -`. |
| `--editor` | Edit the prompt on a controlling terminal on Unix. Starts with the profile prompt if supplied. |
| `--no-instructions` | Skip standing instructions from the request or profile for this run. |
| `--model ID` | Native model name/alias. Omitted values inherit the profile, then the provider default. |
| `--effort low\|medium\|high` | Native effort level. Support and computation vary by provider/model. |
| `--access read\|edit` | Apply the provider's isolated sandbox policy for this run. Omission inherits the profile, then native defaults. |
| `--net` | Allow command network and local socket access under `--access` or request `access`, subject to provider sandbox limits. |
| `--no-net` | Turn off networking granted by the profile. Conflicts with `--net`. |
| `--env-mode filter\|allowlist` | Override the profile's environment policy. Defaults to `filter`. Requires `--access` or request `access`. |
| `--env NAME` | Repeat to pass caller variables through the environment policy. Requires `--access` or request `access`. |
| `--no-env` | Clear the profile's environment pass-through list. Conflicts with `--env`. |
| `-C, --cwd DIR` | Child working directory, resolved from the caller's cwd. |
| `--timeout 30s` | Absolute execution limit; supports durations such as `5m`. No default. See [deadlines and monitoring](#deadlines-and-monitoring). |
| `--output text\|json` | Final answer text by default, or one versioned JSON result. |
| `--result-file PATH` | Reserve a new path and publish the final JSON result there. |
| `--correlation-id TEXT` | Caller label in the result and trace start. Use 1 to 256 UTF-8 bytes without control characters. |
| `--schema FILE` | Request a structured answer using a JSON Schema; preserve it as a JSON value in the result. |
| `--resume ID` | Continue a native session/thread with the supplied prompt. |
| `--resume-check <enforce\|require\|skip>` | Override the profile's session check policy. Defaults to `enforce`. Requires a resume ID from the CLI or profile. |
| `--no-resume-check` | Shorthand for `--resume-check skip`. Conflicts with `--resume-check` and requires a resume ID from the CLI or profile. |
| `--ephemeral` / `--no-ephemeral` | Explicitly disable / allow native session persistence, overriding the profile. Ephemeral conflicts with resume. |
| `--clear-native-args` | Replace profile native arguments with an empty list. Conflicts with arguments after `--`. |
| `--dry-run` | Validate the merged request and show executable, argv, cwd, and stdin size without launching a provider. JSON also reports resolved networking and environment changes. |
| `--binary PATH` | Override the selected provider's executable. |
| `--trace[=text\|json]` | Live progress on stderr; bare `--trace` uses readable text. |
| `--trace-file PATH` | Create a new JSONL progress log; can be used with or without stderr tracing. |
| `--trace-interval 5s` | Heartbeat period while tracing, after reading the prompt. Must be positive. |
| `--trace-detail` | Opt into bounded command/file/tool labels and assistant messages when a trace sink is enabled. May contain provider content. |

Prompts from `--prompt`, `--stdin`, `--editor`, or a request file must be at most 1 MiB.
Larger prompts are rejected as invalid input (exit status 2).
Choose at most one of `--prompt`, `--stdin`, and `--editor`.
A request or profile can supply standing `instructions`. Due prepends them
with a blank line between the instructions and the final prompt. The 1 MiB
limit includes both strings and the separator.

Prompts always travel to the child through stdin. A prompt supplied on Due's own
command line is still visible in Due's argv. Use `--stdin` or `--editor` when that matters.

```sh
due run --request task.json --editor --output json > result.json
```

`--editor` uses `VISUAL`, then `EDITOR`, then `vi`. Empty and whitespace-only
values are skipped. The value can include shell arguments. Quote any editor
path containing spaces within the value. The editor runs in Due's working
directory. `--cwd` applies to the provider. Run Due in the foreground of
the controlling terminal. The editor opens a private `due-prompt.md` file
using that terminal for all three streams, even when Due's stdout is
redirected or `--request -` reads from stdin.
Markdown headings and trailing newlines are preserved. Due adds request
instructions after editing, so the editor and any saved prompt file contain
only the assignment.

Without a controlling terminal, use `-p` or `--stdin`. Saving empty or
whitespace-only text or exiting the editor with an error ends the run with
exit status 2 and discards the file. The editor handles terminal Ctrl-C.
During editing, Due ignores SIGINT and SIGQUIT. SIGTERM or SIGHUP sent to
Due stops the editor, restores the terminal, keeps the directory for any
recovery files, and exits 130. Due sends the editor SIGTERM and gives it up
to two seconds before sending SIGKILL.

After a nonempty edit, any unsuccessful run keeps the file and reports its
path on stderr. The file is in a private directory under the system's
temporary location. The system may remove it. With `--trace=json`, Due
reports the saved path in a `prompt_saved` JSON line on stderr. A successful
run or dry run removes the directory. Dry runs open the editor and report
the prompt byte count. Due excludes editor time from its result duration,
provider timeout, and trace timing.

When a comparison needs exact native CLI identity, pass `--binary` a verified
versioned executable and record its resolved path, version and SHA-256 at launch.
A mutable PATH alias can change mid-batch
([#54](https://github.com/joshrotenberg/due/issues/54),
[#75](https://github.com/joshrotenberg/due/issues/75)). Do not update provider
installations automatically.

Keep provider executable identity separate from Due build identity and from
requested, configured and provider-reported model or effort; unreported values
stay unknown. See the [reporting guide](../dogfooding.md#keep-enough-evidence).
Enhancement tracking remains [#1](https://github.com/joshrotenberg/due/issues/1)
and [#2](https://github.com/joshrotenberg/due/issues/2).

### Access modes

Use `--access read` to inspect files and run commands. Use `--access edit`
when the assignment also requires changes in the working directory.

```sh
due run --provider codex --access edit -C ./project -p 'Fix the parser and run its unit tests.'
```

The JSON result records the provider CLI version observed by Due.
See [`provenance.cli`](results.md#results-and-errors).

The access policy without `--net` was tested on macOS with Claude Code 2.1.332
and codex-cli 0.171.0. Writes were checked on disk. Other baseline capabilities
reflect the children's reports. The `--net` entries below describe native
settings and policy code. They have no live sandbox verification on macOS,
Linux, or WSL2.

| Capability | `read` | `edit` |
| --- | --- | --- |
| Read files in the working directory | Yes | Yes |
| Run commands such as `git log` | In the provider's OS sandbox | In the provider's OS sandbox |
| Change working-directory files with a tool or command | No | Yes |
| Write Git metadata, including linked worktree metadata | No | Claude denies writes. Codex can write Git directories under the caller's `TMPDIR`. |
| Write outside the working directory and permitted temporary directories | No | No |
| Write to the per-user temporary directory used by `mktemp` | No | Yes |
| Access the network from commands | Off by default. `--net` requests it. Codex read networking is unverified. | Off by default. `--net` requests it. |
| Connect to Unix sockets | `--net` requests scoped connections for Claude on macOS. Codex read networking is unverified. | `--net` requests scoped connections for Claude on macOS. Codex's macOS network policy includes unscoped Unix socket access. |
| Create a pathname Unix socket | Requires both a socket grant and a writable path, such as Claude's own temp area. Codex read grants no writable directory. | Requires both a socket grant and a writable path. |
| Bind local ports | With `--net`, subject to the provider and platform limits below. | Same as `read` |
| List processes with `ps` | No | No |
| Read files elsewhere through a command | Yes | Yes |
| Read the caller's environment through a command | Variables the provider exposes to commands from its filtered launch environment | Same as `read` |
| Read Due's own environment through `/proc/PID/environ` on Linux | A command running as the same user may be able to read it if the sandbox exposes it | Same as `read` |

Claude carries over deny rules from user, project, local and managed settings.
Matching denies take precedence over the grants in the table. See the
[source paths and result fields](native.md#unattended-claude-permissions).

Claude can write its own temporary files under `/tmp/claude-UID` in read mode.
In edit mode Codex grants writes to the caller's `TMPDIR`, including `/tmp` if
it points there. Claude uses the macOS per-user temp directory for its edit
grant. Neither mode asks for approval. A denied action can fail during a
successful turn. Tests that use sockets, list processes or write caches can
fail in the sandbox even when they pass for the caller. The caller reviews
the edits and commits.

Use `--net` with `--access read` or `--access edit`, or with `access` in the
request. Before launch, Due warns that commands can reach any host, connect
to any service listening on localhost, and use Unix sockets under the working
and temporary directories where the provider sandbox permits it. Trace files
and JSON stderr carry a `network_enabled` record. Other stderr modes print the
plain warning.

| Provider | Access | Native settings with `--net` |
| --- | --- | --- |
| Claude | `read`, `edit` | `sandbox.network.allowedDomains=["*"]` requests outbound access through Claude's proxy. `sandbox.network.allowUnixSockets` lists the working directory and `/tmp/claude-UID`, plus the macOS per-user temp directory in `edit` when Due grants it. `sandbox.network.allowLocalBinding=true` lets commands bind ports and connect to any service listening on localhost on macOS. Due also sets `sandbox.enableWeakerNetworkIsolation=true`. |
| Codex | `read` | `default_permissions="pilot-net"` selects `permissions.pilot-net={extends=":read-only",network={enabled=true}}` in place of the legacy sandbox selector. Outbound access, scoped Unix sockets, and local binding are unverified. |
| Codex | `edit` | `sandbox_mode="workspace-write"` with `sandbox_workspace_write.network_access=true`. The macOS network policy embedded in Codex 0.172.0 includes unrestricted outbound access, Unix socket access without directory limits, and local port binding. This is a reading of the embedded policy. Linux and WSL2 socket and port behavior was not established. |

Claude's native settings describe `allowUnixSockets` as macOS-only. On Linux
and WSL2 the path list is ignored and socket blocking depends on the native
seccomp filter. Claude's network namespace confines binding and loopback
connections to that namespace. These Linux and WSL2 behaviors come from
native code inspection.

Codex 0.172.0 exposes managed-proxy fields including `mode`, `domains`,
`unix_sockets`, and `allow_local_binding`. Due could not establish a read-mode
configuration that activates full outbound access and confines Unix sockets
to directories under the existing read policy. The read plan flags this
uncertainty.

Claude explicitly denies writes to the Git directory and common Git directory.
Claude rejects a canonical working directory or Git directory containing
`*`, `?`, `[`, `]`, `{`, `}`, `\`, `(` or `)` because those characters have
special meaning in its access rules. Codex relies on Git directories lying
outside its writable roots. A Git directory under the caller's `TMPDIR` is
writable in Codex edit mode.

#### Environment policy

Put required context in the prompt. The policy disables caller settings,
hooks, plugins, configured MCP servers, memory and project instruction files.
Codex still loads `~/.codex/AGENTS.md` and can list standalone user skills.
Every worker removes calling-session markers such as `CODEX_THREAD_ID` and
host integration switches such as `CLAUDE_CODE_SDK_HAS_HOST_AUTH_REFRESH`.
The full list and matching rules are in `crates/due-core/src/environment.rs`.

Under an access mode, `filter` is the default environment policy. Its check
for secret-looking names ignores case. It matches `TOKEN`, `SECRET`,
`PASSWORD`, `PASSWD`, `PASSPHRASE`,
`CREDENTIAL`, `COOKIE`, `AUTH_CONFIG`, `WEBHOOK`, `API_KEY`, `APIKEY`,
`ACCESS_KEY` and `PRIVATE_KEY` anywhere in the name. It also matches
the suffixes `_KEY`, `_PASS`, `_PWD`, `_AUTH`, `_PAT`, `_DSN` and `_SESSION`,
the prefix `OP_SESSION_`, and the exact name `ANTHROPIC_CUSTOM_HEADERS`.
`TOKEN` occurrences inside `TOKENS` or `TOKENIZER` are exempt. Names ending
in `_FILE`, `_PATH`, `_DIR` or `_TTL_MS` and the names `PWD`, `OLDPWD` and
`GOOGLE_APPLICATION_CREDENTIALS` are exempt from the name filter.

The value filter still applies to exempt names. It removes values that contain
a recognized session-redaction pattern or a URL with a password in its userinfo,
such as `scheme://user:password@host`. URLs with a username alone or a host port
can pass this check. The policy drops a name or value that is invalid UTF-8. A
requested name with an invalid UTF-8 value appears under `removed`.
In `filter` mode, an ordinary `SSH_AUTH_SOCK` path is kept as a capability
when networking is off. A command can use the agent only if the sandbox allows
it to connect to the socket.

Set `--env-mode allowlist` or request `env_mode` to `allowlist` to keep only
the fixed baseline, selected provider variables, explicit pass-through names,
and Due-set variables. The baseline covers system, locale, terminal, XDG,
proxy and TLS trust variables. The locale categories are `LC_ALL`, `LC_CTYPE`,
`LC_COLLATE`, `LC_MESSAGES`, `LC_MONETARY`, `LC_NUMERIC`, `LC_TIME`,
`LC_ADDRESS`, `LC_IDENTIFICATION`, `LC_MEASUREMENT`, `LC_NAME`, `LC_PAPER`
and `LC_TELEPHONE`. Baseline values still undergo the value check. Pass a
proxy with a password explicitly using `--env NAME`. See the
[full allowlist](../spec/access.md#allowlist).

Claude keeps `CLAUDE_CONFIG_DIR`. Its cloud routing allowlist covers only
Bedrock (`CLAUDE_CODE_USE_BEDROCK`, `AWS_REGION`, `AWS_DEFAULT_REGION`,
`AWS_PROFILE`, `AWS_CONFIG_FILE`) and Vertex (`CLAUDE_CODE_USE_VERTEX`,
`CLOUD_ML_REGION`, `ANTHROPIC_VERTEX_PROJECT_ID`). Pass other routing names
and cloud credential variables explicitly with `--env`. Codex keeps
`CODEX_HOME` and `CODEX_CA_CERTIFICATE`.

An explicit policy selection requires an access mode, and the flag overrides
the request field. JSON results and dry-run plans report the selected policy
in `env.mode` and removed names in `env.removed`.

Claude drops the caller's model and effort environment overrides, disables
background tasks and refuses messages from other Claude sessions.

Due keeps the selected provider's own sign-in and endpoint variables. Claude
keeps `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`
and `ANTHROPIC_BASE_URL`. Codex keeps `OPENAI_API_KEY`, `CODEX_API_KEY`,
`CODEX_ACCESS_TOKEN` and `OPENAI_BASE_URL`. In `filter` mode, the selected
provider's variables skip value checks. In `allowlist` mode, a URL password
requires explicit pass-through even in a provider variable. Due filters these
variables from the other provider's environment by default. Commands the
provider runs can see kept values. The filter covers the launch environment.
A command with `--net` can still read files the sandbox exposes, including
credentials on disk, and use variables or local services it can access.

Use `--env NAME` to restore a caller variable. Repeat the option for multiple
names. Supply names without `=value`. Pass-through rejects calling-session
markers, variables Due sets, and Claude's model and effort overrides.
`due pilot start` also rejects `TMUX` and `TMUX_PANE`. With `due run --net`, Due
removes `TMUX`, `TMUX_PANE`, and `SSH_AUTH_SOCK` and rejects them as pass-through
names because they identify the caller's tmux session or SSH agent. Requests
for absent variables appear in the JSON result. Text runs warn before launch
for each missing name. With `--trace=json`, missing-name and cloud sign-in
warnings arrive as `env_warning` records. `--env` requires `--access` or a
request `access` setting.

When upgrading, add `--env NAME` if a delegated run under an access mode
relied on an inherited token that the filter now removes.

For cloud or custom sign-in under an access mode:

- For Claude on Bedrock, enable `CLAUDE_CODE_USE_BEDROCK` in the caller and
  pass `--env AWS_ACCESS_KEY_ID --env AWS_SECRET_ACCESS_KEY` for environment
  access keys. Add `--env AWS_SESSION_TOKEN` for temporary credentials or
  use `--env AWS_BEARER_TOKEN_BEDROCK` for bearer-token sign-in.
- For Claude on Vertex, enable `CLAUDE_CODE_USE_VERTEX` and configure
  Google Application Default Credentials. An ordinary
  `GOOGLE_APPLICATION_CREDENTIALS` file path passes the name check in
  `filter` mode. In `allowlist` mode, pass this name explicitly.
  If using an explicit token, pass `--env GOOGLE_OAUTH_ACCESS_TOKEN`.
- For a Claude gateway that needs custom headers, add
  `--env ANTHROPIC_CUSTOM_HEADERS`.
- For a Codex model provider that reads `AZURE_OPENAI_API_KEY` or another
  custom key, pass that variable with `--env NAME`.

Enabled Claude cloud routes warn when the filter removed credential variables
for that route. The warning names the switch and the `--env` flags to use.
The JSON report carries the same names in `env.cloud_auth`.

Due rejects the following native options when either mode is selected,
including attached values:

- Claude: `--permission-mode`, `--permission-prompts`, `--settings`,
  `--setting-sources`, `--tools`, `--allowedTools`, `--allowed-tools`,
  `--disallowedTools`, `--disallowed-tools`, `--mcp-config`, `--strict-mcp-config`,
  `--add-dir`, `--plugin-dir`, `--plugin-url`, `--name` / `-n`, `--bare`, `--chrome`, `--no-chrome`,
  `--dangerously-skip-permissions` and `--allow-dangerously-skip-permissions`.
- Codex: `--sandbox` / `-s`, `--permission-profile`, `--full-auto`, `--yolo`,
  `--dangerously-bypass-approvals-and-sandbox`, `--approve-for-me`, `--add-dir`,
  `--profile` / `-p`, `--enable`, `--disable`, `--ignore-user-config` and
  `--ignore-rules`. For `-c` / `--config`, Due rejects the top-level keys known to
  change the access policy, including their nested settings. These keys are
  `sandbox_mode`, `approval_policy`, `sandbox_workspace_write`,
  `allow_login_shell`, `project_doc_max_bytes`, `profile`, `profiles`, `features`,
  `mcp_servers`, `notify`, `permissions`, `default_permissions`,
  `permission_profile` and `hooks`.
  Other keys pass through subject to Due's existing managed-option checks. A caller may still supply
  `--skip-git-repo-check`.

Use Due's `--net` before `--` to enable networking under either access mode.

Native options unknown to Due pass through. The MCP `run` tool applies the
same environment filter with `read` or `edit`. Without an access mode, the
provider inherits the caller's environment with the depth incremented and
calling-session markers and host integration variables removed. MCP `run` with
`inherit` and resident workers started with `spawn`, `Engine`, or `due rpc`
follow the same rule.
Resident workers use native settings for memory, background tasks, MCP servers
and plugins.
One-shot results and dry runs list removed marker names in `env.removed`.

### Dry runs

Dry runs validate input shape, the merged task, native-option conflicts, working
directory, and answer-schema JSON. They omit prompt contents and work even when
the provider is not installed. They do not check authentication, model support,
native option compatibility, or provider-specific schema constraints. A dry run
may create an explicitly requested trace file and a temporary schema snapshot.
Provider options themselves are shown in dry-run output, including an inline
Claude schema, so secrets in native options or schemas are not redacted.

Executed JSON results and JSON plans report environment
changes in top-level `env`. Plans also retain `invocation.env` for compatibility.
The top-level `access` and `net` fields report the selected policy. `net_note`
appears where the provider's sandbox limits the network opt-in. Text plans
display the same selection and any note.
The `set` map includes the child's `DUE_WORKER_DEPTH` and any other values Due
supplies. The `removed`, `passed` and `not_set` arrays list sorted names of
removed, explicitly passed and absent variables. Empty `passed`, `not_set` and
`cloud_auth` lists are omitted. Text plans show counts.
Consumers validating against a pinned result schema should update it for
the top-level `env` field and the newer `passed` and `not_set` fields within it.

### Process lifetime and cancellation

Working-directory and executable paths must be valid UTF-8 so JSON results can
represent the actual invocation without lossy path conversion.

Relative executable paths and PATH lookups resolve before `--cwd` changes the
child's directory. The execution timeout starts when the provider runs, after the
complete prompt has been read. On Unix, Ctrl-C, SIGTERM, SIGHUP, and timeouts ask
the native CLI to interrupt with SIGINT, while the wrappers drain its output for a two-second grace
period. They then force-stop the remaining owned process group and reap the direct
child before Due returns. Shutdown may extend beyond the execution deadline.
Native interruption lets the CLI clean up tool processes in separate groups;
forced group termination alone cannot reach those processes. Cleanup of escaped
processes still depends on native cooperation. On Linux and macOS, the
[cleanup report](results.md#process-cleanup) lists surviving processes that Due
observed. Due sends no signals based on this report. `clean` means no tracked
survivor was seen. A process that starts and detaches between samples can escape
observation. Due performs no automatic retries.

Handled signals during the provider turn produce a cancelled result and exit
130 after cleanup. Timeouts exit 124.

On Linux, the kernel kills the provider process when Due dies, even from
SIGKILL. macOS has no equivalent, so SIGKILL can leave the provider running
there. On both platforms, tools the provider started can outlive it.

Prefer Due's cooperative cancellation (`--timeout` or SIGINT/SIGTERM/SIGHUP) to an
external hard kill; the trace's pid/pgid can help inspect processes after an
abrupt stop.

### Deadlines and monitoring

Due has no default execution timeout. When a caller actively watches the run's
events and artifacts and can cancel it, omit `--timeout` and any profile
`timeout`. Unattended permission settings (no approval prompts) describe the
provider's permissions, not whether someone is monitoring the run.

For a run nobody is monitoring, or one with an actual time budget, choose
a generous, task-specific `--timeout` deliberately. It is an absolute limit from
provider start: progress does not reset or extend it, and it cannot be extended
during the run. There is no recommended universal value.

```sh
# Explicit time budget for an unmonitored run.
due run --provider codex --stdin --output json --timeout 45m < task.txt
```

A profile's `timeout` applies whenever the CLI omits `--timeout`. To run without
it, remove the field or set it to `null` in the file.

Heartbeats show that Due is alive and waiting; they do not show whether the
provider is making progress. Native silence can be legitimate reasoning, a long
tool call, or missing provider telemetry, and frequent activity can be
repetitive. Due has no idle watchdog. Inspect observed events and artifacts
rather than cancelling or extending automatically from heartbeats. To stop a
run, send SIGINT, SIGTERM, or SIGHUP to Due, then inspect the partial effects it
may have left before any follow-up.

### Resuming sessions

Resume IDs stay provider-specific. `session_id` in Due's result is Claude's native
session ID or Codex's native thread ID. Ephemeral runs may report an ID that cannot
be resumed. There is no local session database or implicit "latest" selection.
`--resume ID` requires a new prompt and conflicts with `--ephemeral`. Allow
persistence from the first turn; `--no-ephemeral` cannot restore history that an
earlier ephemeral run did not save. Codex can restore a session's native
workspace on resume. Verify the intended session and workspace before follow-up;
Due's `--cwd` sets the child process directory and does not promise to relocate
historical native sessions. See the [persistent profile recipe](native.md#reusable-codex-workspace-profile).

Due checks the full local session ID before starting the provider or reporting
a dry-run plan. UUIDs match regardless of letter case. This protects against
Claude Code silently forking a held session. Codex refuses a second writer on
its own.

An observed `refused` outcome returns `session_busy` and exit 3 before the
provider starts. The result describes the reason and the action depends on it.

| Reason | Action |
| --- | --- |
| `turn-open` | A turn is open. Run `due session wait ID`, then retry. |
| `open-elsewhere` with holder `server` | Retry after a minute. A Codex app-server without a client can keep the lock briefly before it exits. |
| `open-elsewhere`, `taken`, `not-at-prompt`, `exited` with a TUI, desktop app, or pilot | Close the session there or continue it there. |

If a headless client holds the session between turns, resume through that
client or end it before retrying.

The default policy, `enforce`, lets the provider decide when there is no
unique local match (`not_found`) or the check fails (`unavailable`).
`resume_check.detail` explains `unavailable`, for example when a sandbox
denies `ps` or `lsof`. An ID found under another provider is invalid input.

Use `--resume-check require` to proceed only when the check reports `clear`.
With `require`, `not_found` and `unavailable` return `resume_unverified` and
exit 3. The result preserves the observed outcome, and the provider or
dry-run plan is blocked. Set `resume_check` in a [profile](profiles.md) to
reuse the policy. Use `--resume-check skip` or `--no-resume-check` to bypass
the check.

When retrying after a refusal, choose new paths for any `--trace-file` and
`--result-file` options. The check and provider start are not atomic. Another
process can take the session between them.
