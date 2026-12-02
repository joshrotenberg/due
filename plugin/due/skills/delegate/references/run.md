---
description: Read when choosing CLI flags, resuming a saved turn or diagnosing a failed run.
---

# Run one assignment

`due run` executes one noninteractive Claude Code or Codex turn. Give the worker
its own self-contained assignment: workspace, context, deliverables, constraints,
permitted changes and a stopping condition. It does not inherit the calling
agent's conversation, model or per-turn authorization. Honor the user's provider
choice and carry existing scope into the prompt without widening it.

For a resident worker with live items, permission replies or several supervised
turns, see `delegate/references/resident.md` for MCP tools or
`setup/references/rpc.md` (RPC builds) for the raw protocol.
The caller owns scheduling, concurrency, verification and authorized follow-ups.
To decide whether a task suits Due at all, or to combine runs into review,
fan-out or extraction patterns, read `delegate/references/use-cases.md`.

Every Due worker gets `DUE_WORKER_DEPTH` equal to the caller's depth plus one.
An absent or invalid caller depth counts as zero. By default the first worker
runs at depth 1 and can delegate to a worker at depth 2. Another `due run`
from depth 2 returns `worker_depth_limit`. Set `DUE_MAX_WORKER_DEPTH=3` in
the caller's environment to allow a third level.

## Run and inspect

Use stdin for longer prompts and JSON for programmatic results:

```sh
due run --provider claude --access read --cwd "$PWD" --stdin --output json <<'PROMPT'
Read README.md and the parser implementation. Explain the main edge cases and
relevant tests. Do not change files or delegate. Stop after diagnosis.
PROMPT
```

`--provider codex` uses the same shared options. Choose `--effort`, and
`--model` or a per-tier `--request` file, from the sizing step in
`delegate/SKILL.md`. `-p TEXT` also reaches the provider through stdin, but
exposes the text in Due's own argv. Use one of `--stdin`, `--prompt`, or
`--editor`.

On Unix, `--editor` uses `VISUAL`, then `EDITOR`, then `vi`, skipping empty
or whitespace-only values. Shell arguments are supported. The editor uses
the controlling terminal and runs in Due's working directory. `--cwd`
applies to the provider. The request prompt supplies the initial text.
Saving empty or whitespace-only text or exiting the editor with an error
ends the run with exit 2. The editor handles terminal Ctrl-C.

Due ignores SIGINT and SIGQUIT during editing. SIGTERM or SIGHUP sent to
Due stops the editor, keeps its directory, and exits 130. After a nonempty
edit, any unsuccessful run keeps `due-prompt.md` in its temporary directory
and reports the path on stderr. The system may remove that directory.
With `--trace=json`, the notice is a `prompt_saved` JSON line on stderr.
Time spent in the editor is excluded from the provider timeout, result
duration, and trace timing.

```sh
due run --provider codex --editor --output json > result.json
```

After completion, inspect the exit status, `result.status`, `result.error`, and
the actual artifacts or diff. A successful worker report does not prove changes
were accepted, a schema was independently validated, or an external effect
occurred. Read `delegate/references/contracts.md` for exact fields and error categories.

To compare a run with its sizing, read `provenance.requested` for the model
and effort Due asked for (null when omitted), `provenance.configured` for the
model and effort the provider recorded for the turn, and `provenance.cli` for
the provider CLI version that ran.

## Reuse configuration and preview

Save this as `worker.json` in a caller-owned location:

```json
{"schema_version":1,"provider":"claude","ephemeral":false}
```

Supply the task separately, preserving its result and exit code:

```sh
due run --request worker.json --stdin --dry-run --output json < task.txt
run_status=0
due run --request worker.json --stdin --result-file result.json < task.txt || run_status=$?
printf '%s\n' "$run_status" > result.exit
```

Use a fresh result path in an existing directory for every attempt. A
reservation failure is an intake rejection and follows the selected output
and trace formats. If stdout is lost, check the result path before retrying.
After Due stops, an absent file means no provider started if nothing else
removed or replaced the file. For an empty reservation or a path that may
have been removed, check the trace and `due session` before retrying because
the provider may already have acted. A nonempty file at the caller-controlled
path is the authoritative JSON result, even when the stdout format was text.
A hard kill during publication can leave a `.due-result-*` temporary file.
Use `--correlation-id TEXT` to label the result and trace start with the caller's
assignment identifier.

A request may hold a complete task or partial defaults. Explicit flags replace
file values; omission inherits them. Native options after `--` replace the whole
profile list, including permission settings; `--clear-native-args` empties it.
`--no-ephemeral` overrides profile true. `cwd` and answer-schema paths resolve
from the caller directory, not the profile directory. Read `configure/references/requests.md` for fields, path rules and complete Claude/Codex examples.

`--request -` reads a JSON request from stdin and cannot share it with `--stdin`:

```sh
due run --request - -p 'Summarize without changing files.' --dry-run --output json <<'JSON'
{"schema_version":1,"provider":"codex"}
JSON
```

`--dry-run` validates the merged task, native conflicts, cwd and schema JSON,
then prepares a plan without starting a provider. It does not verify login,
model availability, native option support, effective permissions or the native
schema subset. Plans omit prompts but can include native option values and
schema content. With `--editor`, the editor opens before the plan reports the
prompt byte count. Trace preparation and schema snapshots can still create files.

## Observe and choose a deadline

```sh
run_status=0
due run --request worker.json --stdin --output json \
  --trace --trace-file new-run.jsonl < task.txt > result.json || run_status=$?
due trace summarize new-run.jsonl --output json > summary.json
# Keep run_status: summarize has its own exit status.
```

Stdout is one final answer/result. Stderr carries diagnostics or live progress;
`--trace=json` selects JSONL rather than readable progress. `--trace-file` alone
records JSONL without live stderr progress. Trace files must be new. Detailed
activity text is opt-in with `--trace-detail`; it can contain task content.
Read `delegate/references/observe.md` for delivery loss, summaries and cancellation.

There is no default timeout. A monitored task can omit it; choose a deliberate,
task-sized `--timeout`, such as `45m`, for a time budget or unmonitored run.
A profile timeout still applies when the flag is omitted. The deadline is
absolute from provider start: activity does not reset it and it cannot be
extended mid-run. Heartbeats mean the process is waiting, not that it is making
progress. Judge artifacts/events before deciding to cancel.

## Structured answers

```sh
due run --request worker.json --stdin --output json \
  --schema answer.schema.json < task.txt > result.json
```

`--output json` selects the Due result envelope; `--schema FILE` supplies the
caller's desired model-answer schema. Use a schema supported by the chosen
provider. Due parses/snapshots that file but does not independently validate
constraints, repair answers or retry. Check `structured_output_present`, and
validate `structured_output` yourself when correctness gates later work.
`due schema result` exports Due's envelope, not an answer schema. See
`delegate/references/contracts.md`.

## Continue saved native context

After independently checking the previous result, pass its native `session_id`
as `ID` in an authorized follow-up:

```sh
due run --provider claude --resume ID -p 'Explain the main finding.' --output json
```

Each invocation needs a new prompt. Save the ID programmatically from the result
rather than guessing or using an unrelated session. Resume needs the same
provider, its persisted history and the intended workspace. It is not a proven
way to relocate native history to another workspace. Ephemeral runs may return
IDs, but cannot be resumed; later disabling ephemeral mode cannot recover them.
Due has no implicit last-session selection or private session database.

Due checks who holds the session before starting the provider, including on a
dry run. This protects against Claude Code silently forking a held session.
Codex refuses a second writer on its own.

**Exit 3** The session check blocked resume before the provider started.
On `session_busy`, inspect `resume_check.reason` and `resume_check.holder`.

- `turn-open` means a turn is open. Use `due session wait ID`, then retry.
- For `open-elsewhere` with holder `server`, retry after a minute. A Codex
  app-server without a client can keep the lock briefly before it exits.
- For `open-elsewhere`, `taken`, `not-at-prompt`, or `exited` with a TUI,
  desktop app, or pilot, close the session there or continue it there.

The default `enforce` policy proceeds on `not_found` or `unavailable`.
Use `--resume-check require` to proceed only on `clear`, including for a
dry run. On `resume_unverified`, read `resume_check.outcome` to distinguish
`not_found` (no unique local match) from `unavailable` (the check failed).
For `unavailable`, read `resume_check.detail` for the diagnostic, such as a
sandbox denying `ps` or `lsof`. Use `--resume-check skip` or
`--no-resume-check` to bypass the check.

Use a new `--trace-file` path when retrying a refused run that traced to a file.
The refused run already created the file and Due never overwrites it. The check
and provider start are not atomic. Another process can take the session between
them.

## Native permissions and options

Select `--access read` to read files and run sandboxed commands, or `--access edit`
to also allow working-directory changes. Network access is off by default. Add
`--net` to request command networking. Claude's macOS settings limit Unix
sockets to the working directory and permitted temporary directories and
allow binding and connecting to any service listening on localhost. Claude's
Linux and WSL2 code ignores the Unix socket path list and confines ports to
its sandbox network namespace. These settings lack live sandbox verification.
Codex read networking is unverified. Codex edit's macOS sandbox policy includes
Unix sockets without directory limits and local port binding. Creating a
pathname socket still needs a writable directory. Claude denies writes to Git
directories. Codex relies on their location
outside its writable roots. Git directories under the caller's `TMPDIR` are
writable in Codex edit mode. Include
required context in the prompt because the policy suppresses caller settings and
project instruction files. Codex still loads `~/.codex/AGENTS.md`. Use
`due run --help` for the conflicting native options and sandbox limits.

`--net` requires `--access` or request `access`. It enables the request's
boolean `net` field even when the request sets it to `false`. To disable an
inherited `net: true`, omit `net` or set it to `false` in the request. The
launch warning mentions outbound hosts, localhost services, and Unix sockets.
Trace files and JSON stderr contain `network_enabled`. JSON plans and
results include `access`, `net` and any applicable `net_note`.

All runs remove calling-session markers and host integration variables.
With an access mode, the default environment policy is `filter`, which
removes secret-looking names and values. Use `--env-mode allowlist` or
request `env_mode: "allowlist"` to keep only a fixed system baseline, the
selected provider's variables, explicit pass-throughs and Due-set variables.
The baseline includes locale, terminal, XDG, proxy and TLS trust variables.
The fixed locale categories are `LC_ALL`, `LC_CTYPE`, `LC_COLLATE`,
`LC_MESSAGES`, `LC_MONETARY`, `LC_NUMERIC`, `LC_TIME`, `LC_ADDRESS`,
`LC_IDENTIFICATION`, `LC_MEASUREMENT`, `LC_NAME`, `LC_PAPER` and
`LC_TELEPHONE`. Baseline values undergo the URL password and secret
redaction checks. The selected provider's sign-in and endpoint variables
skip value checks in `filter` mode. In `allowlist` mode, pass provider or
proxy URLs with passwords explicitly.

Claude keeps `CLAUDE_CONFIG_DIR`. Its cloud routing allowlist covers only
Bedrock (`CLAUDE_CODE_USE_BEDROCK`, `AWS_REGION`, `AWS_DEFAULT_REGION`,
`AWS_PROFILE`, `AWS_CONFIG_FILE`) and Vertex (`CLAUDE_CODE_USE_VERTEX`,
`CLOUD_ML_REGION`, `ANTHROPIC_VERTEX_PROJECT_ID`). Pass other routing names
and cloud credential variables explicitly with `--env`. Codex keeps
`CODEX_HOME` and `CODEX_CA_CERTIFICATE`. The flag overrides the request
field, and either requires an access mode.
Repeat `--env NAME` to pass a caller variable through, or set `env` to an
array of names in the request. Repeated flags replace that array. To clear
it, omit `env` or set it to `[]`. JSON results and plans report removed,
passed and missing names in `env` and the selected policy in `env.mode`
under an access mode. With `--net`, Due removes `TMUX`,
`TMUX_PANE`, and `SSH_AUTH_SOCK` and refuses them as pass-throughs. Text
execution warns before launch for missing names. JSON stderr represents these
as `env_warning` records.
Upgrading a run that relied on an inherited token may require `--env NAME`.

- Claude on Bedrock uses `CLAUDE_CODE_USE_BEDROCK`. For environment access
  keys, pass `--env AWS_ACCESS_KEY_ID --env AWS_SECRET_ACCESS_KEY`. Add
  `--env AWS_SESSION_TOKEN` for temporary credentials. For bearer-token
  sign-in, use `--env AWS_BEARER_TOKEN_BEDROCK`.
- Claude on Vertex uses `CLAUDE_CODE_USE_VERTEX` and Google Application
  Default Credentials. An ordinary `GOOGLE_APPLICATION_CREDENTIALS` file
  path passes the name check in `filter` mode. With `allowlist`, pass
  `--env GOOGLE_APPLICATION_CREDENTIALS`. Pass `--env GOOGLE_OAUTH_ACCESS_TOKEN`
  if using an explicit token.
- For a Claude gateway that requires custom headers, pass
  `--env ANTHROPIC_CUSTOM_HEADERS`. For a Codex model provider using Azure
  or a custom key, pass `--env AZURE_OPENAI_API_KEY` or the configured name.

For enabled Claude cloud routes, warnings identify credential names that
were removed. JSON reports include the same hint in `env.cloud_auth`.

By default, the worker starts with the provider's ordinary user, project and
managed settings for the selected cwd and noninteractive mode, and inherits the
caller environment with the incremented depth and the calling-session markers
and host integration variables removed. Leave native permission options unset
unless the assignment calls for explicit controls.
Due cannot read the calling session's effective permission mode, temporary
grants or approvals. Carry the user's authorization into the prompt and state
whether delegation is allowed. A prompt sets scope but cannot enforce a tool
restriction. Profiles can carry explicit native controls when needed.

Claude matches command rules against the input submitted for permission
checking. A PreToolUse hook can rewrite that input before rules match, so
`Bash(git push:*)` might miss `rtk git push ...`. To verify a required block,
probe the exact assignment profile, cwd and hook setup with a harmless
equivalent, such as `git push --dry-run` against a disposable local remote.
A `due run --dry-run` only previews arguments. For a one-shot comparison, use
`--settings '{"disableAllHooks":true}'` after `--` if disabling hooks for that
run is authorized and supported by the provider. Keep managed policy in force.

A Claude tool denial can occur in a successful turn. Inspect
`result.permission_denials` in JSON output for reported tool names and IDs.
Detailed trace records can show the requested command and, when Claude reports
a Bash denial with input, the input that was checked. Verify required effects
independently. The trace does not audit what a hook ultimately executed.

Use shared flags for prompt, output, cwd and session selection. Additional native
options follow `--`, without an implicit shell:

```sh
due run --provider claude -p 'Review only.' --dry-run --output json -- --max-turns 3
```

Passthrough accepts options, not a second command or positional prompt. For an
unknown native option whose value starts with `-`, use `--option=value`.
Due reserves transport/session/help options and rejects native equivalents that
conflict with explicitly selected shared model, effort or schema options.
Check the installed provider's help before relying on a native option.

Native permission rules are not an isolation boundary for repository code run
by an approved test command. Requested sandbox settings and a successful dry
run do not establish effective permissions. Preserve managed restrictions and
report denied checks without automatically expanding grants or adding bypass
flags. Keep caller-owned profiles, schemas and acceptance evidence outside
worker-writable roots when those files define policy.

## Failure and cancellation

Ctrl-C, SIGTERM and SIGHUP request cancellation and cleanup. An execution timeout
exits 124; handled cancellation exits 130. Cleanup can extend past a deadline.
On Linux and macOS the one-shot JSON result can report observed surviving
processes under `cleanup`. Due sends no signals based on the report. `clean`
means no tracked survivor was seen, and between-sample detachment can be missed.
SIGKILL cannot be handled and may leave provider/tool processes. Cancellation
and failure do not roll back edits; preserve results and inspect partial effects
before an authorized follow-up. Due does not automatically retry.

For launch/PATH, authentication, sandbox, resume and schema problems, read
`setup/references/overview.md`. A sandbox-only login failure is not proof of expired
credentials; check the provider in the normal host context. Interactive login
belongs to the user. Never copy credentials or change global policy to fix a run.

Use `due run --help` for every option and its examples. See
`configure/references/requests.md` for reusable settings,
`delegate/references/contracts.md` for results and
`delegate/references/observe.md` for traces.
