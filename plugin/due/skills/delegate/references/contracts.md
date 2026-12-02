---
description: Read when requesting a structured answer or interpreting result fields, errors and exit codes.
---

# Use the result contract

This guide covers `due run`. Raw `due rpc` has no envelope or exit-code
contract per turn: each resident turn's `turn_finished` result uses the
vocabulary below (`status`, `text`, `session_id`, `error`, `usage`), with
`run_id` set to the Due turn ID, and RPC-level errors are JSON-RPC codes
documented in `setup/references/rpc.md` (RPC builds). For request and profile files
shared by `due run` and `due rpc`, see `configure/references/requests.md`.

`due schema request`, `due schema result`, and `due schema trace` export the
installed contracts as JSON Schema without a provider or network.
`due schema trace-summary` describes offline summaries and their error envelope.

Additive result fields may appear within v1. Consumers should ignore unfamiliar
fields and validate against the producing binary's exported schema. An older
strict schema can still reject newer fields through `additionalProperties`.
Current results always emit `provenance`, including `provenance.configured` and
`provenance.cli`. The exported v1 schema makes those fields optional so older
saved results remain valid.

`due run --request FILE` accepts a complete task or partial profile;
`--request -` reads the document from stdin. Only `schema_version: 1` must be in
the file. Explicit CLI execution flags replace file values; omitted flags inherit.
Provider (`claude` or `codex`) and a non-whitespace prompt must exist after merging,
or use `--stdin` for the prompt. Optional file fields are `model`, `effort`,
`access`, `net`, `env_mode`, `env`, `cwd`, `timeout`, `schema`, `resume`,
`resume_check`, `ephemeral`, and `native_args`.

```sh
due run --request - --prompt 'Summarize without changing files.' --output json <<'JSON'
{"schema_version":1,"provider":"claude"}
JSON
```

Malformed JSON, unknown/duplicate keys, unsupported versions, and bad JSON types
fail even if CLI flags would replace them. Semantic checks follow merging: an
invalid duration string can be replaced with `--timeout 5m`. Provider/prompt may
be omitted but not null. This also applies to `env_mode`, which accepts
`filter` or `allowlist` and requires a merged access mode when supplied.
Nullable optional fields mean absent; model/resume must
be nonempty. Effort is low/medium/high; timeout is a positive duration. Due has
no default timeout; omitting `--timeout` inherits a file value, so remove the
field or set it null to run without that deadline.
`ephemeral` is a boolean defaulting false; `native_args` is a string array defaulting
empty. Neither accepts null. `--no-ephemeral` overrides profile true; final resume
conflicts with ephemeral true. Native arguments after `--` replace the entire list;
`--clear-native-args` clears it, while a bare `--` inherits it.

`--prompt` and `--stdin` each replace the file prompt. A request's
`instructions` field supplies a non-blank UTF-8 string of at most 1 MiB.
Due prepends it to the final prompt, including after `--editor`, with two
newline bytes between the strings. The combined input must fit in 1 MiB.
Use `--no-instructions` to omit it for one run.

`--request - --stdin` is invalid because both would consume stdin. Request
cwd/schema paths use the caller's cwd. Native argument paths use provider rules.
Output, result file, correlation ID, binary, dry-run, and tracing controls
are CLI-only. The request schema checks shape. `--dry-run` also checks the
merged task, native conflicts, cwd, and schema JSON before preparing a plan.
It does not validate authentication/model support or the provider's schema
subset. This is one foreground run.

`--output json` selects Due's final result envelope; it does not require the model
to answer in JSON. `--schema FILE` additionally asks the selected provider for an
answer matching its supported JSON Schema constraints. Use both for agent callers.

`--result-file PATH` reserves a new file before request intake and atomically
publishes the exact JSON stdout would carry, even with text output. If
reservation fails, Due reports an `invalid_input` intake rejection using the
selected output and trace formats and exits 2. If publication fails, Due
reports it on stderr before attempting stdout. A stdout or final result-file
write failure makes Due exit 1,
independent of the outcome reported in the envelope.

Save a provider-supported schema as `answer.schema.json`, for example:

```json
{"type":"object","properties":{"summary":{"type":"string"}},"required":["summary"],"additionalProperties":false}
```

```sh
printf '%s\n' 'Summarize this repository without changing files.' |
  due run --provider claude --cwd "$PWD" --stdin \
    --schema answer.schema.json --output json
```

The same shared schema option works with Codex and with `--resume ID`.
Schema paths resolve from the caller's directory, independently of `--cwd`.
Due reads and snapshots the schema once, checking JSON syntax and an object or
boolean root. The provider enforces its schema subset; Due does not independently
validate constraints, convert incompatible schemas, repair answers, or retry.

- `schema_version` versions the envelope; the current value is `1`.
- `correlation_id` carries a supplied caller label of 1 to 256 UTF-8 bytes
  without control characters. Due also puts it in `run_started` when tracing
  and keeps it out of the provider request.
- `status` is `succeeded`, `failed`, `timed_out`, `cancelled`, or `planned`.
- `text` is the final answer, or available partial text on failure.
- `structured_output` retains native Claude data even without `--schema`; Codex
  final JSON is decoded only with `--schema`. It is independent of `text`; an empty successful
  Claude text answer falls back to the serialized structured value.
- `structured_output_present` is false for missing data and true for a supplied
  answer, including explicit JSON null. Never use value truthiness to check presence.
- `answer_schema_validation` is `not_requested` without the common schema option
  or `not_performed` with it, even on planned/failed runs. Intake failures use
  `not_resolved` when schema intent is unknown; an explicit CLI schema is known.
  The field describes Due's
  independent validation, not native enforcement. Validate the answer separately
  when validity gates further work; neither presence nor execution success proves it.
- `permission_denials` is optional metadata from admitted Claude one-shot
  terminal results. It contains up to 64 unique `items` with `tool_name` and
  `tool_use_id`. `incomplete` is true when the bound or invalid native entries
  prevent full reporting. The field is omitted when no denial evidence was
  retained. It carries no tool inputs and does not change turn status.
- `session_id` is the native Claude session or Codex thread ID, not a Due session.
- `provenance` separates merged common request fields from native observations.
  `requested` is `{ "model": "sonnet", "effort": "high" }`, for example;
  omitted fields remain null, and rejected intake uses `requested: null`.
  Plans and failures after resolution retain the request. Native arguments and
  provider defaults are not interpreted as common requested settings.
  `reported` is `{ "models": [], "effort": null, "truncated": false }` when
  unknown. Claude assistant message metadata observed during this turn (including
  streaming message starts and native child messages) supplies model IDs.
  The reserved `<synthetic>` placeholder is treated as unknown.
  Requested aliases, assistant prose, token counts,
  initialization/configuration and session accounting such as `modelUsage` do
  not establish which model served this turn. The pinned Codex exec/App Server
  turn surfaces supply no actual model or effort report; thread configuration
  is not a turn report; it appears in `configured`. Neither provider currently
  supplies actual effort here.
  Models are unique in observation order, capped at 16 IDs of 256 UTF-8 bytes
  each; oversized IDs are omitted whole and `truncated` marks either limit.
  Several IDs can be reported, so do not select one as the effective model.
  Empty means unknown, not that no model ran. This same field appears on RPC
  turn results. Observations reset each turn, survive failures when available,
  and do not modify raw RPC items. Missing native metadata, including metadata
  discarded by a wrapper error, stays unknown.
- `provenance.configured` is `{ "model", "effort", "source" }`, the model and
  effort the provider recorded as its configuration for the turn. Use it to see
  which model ran when no model was requested. It is configuration, not
  per-message evidence, so it never feeds `reported`. `source` is
  `codex_turn_context` (the first rollout `turn_context` after a persisted
  one-shot Codex run began, read only when Due saw the run's turn start; a
  resumed run begins where its rollout ended before launch), `codex_thread`
  (the resident `thread/start`, `thread/resume` or `thread/fork` response; the
  effort Due sends counts once Codex accepts the `turn/start` carrying it) or
  `claude_init` (Claude's root `system` `init` record, which names no effort).
  The object is always present; its members are null without a usable record,
  including ephemeral Codex runs, rollouts that cannot be found or take over
  two seconds to read, and Codex runs that stopped before their turn started.
  Values are at most 256 UTF-8 bytes without control characters; others are
  null. Resident turns without a record of their own keep the session's latest
  configuration until a root `init` names another native session. Untraced
  one-shot Codex runs that time out or are cancelled lose their native output,
  so their `configured` members are null.
- `provenance.cli` holds `{ "version", "source" }`. The version is at most 64
  printable ASCII bytes. Both members are null without usable evidence.
  `claude_init` uses `claude_code_version` from the latest root init for the turn.
  `codex_version` uses a cached `--version` check before the one-shot turn.
  The probe process gets at most five seconds and at most a quarter of the
  run timeout when one is set. Dry runs skip the check.
  `codex_user_agent` uses the resident Codex worker's initialization response
  user agent when the wrapper exposes it.
- `usage` holds nullable native counters; cache accounting differs by provider.
  Do not infer missing totals. `cost_usd` is available Claude cost, otherwise null.
- `duration_ms` includes Due input, setup, execution, and cleanup time.
- `cleanup` appears after a one-shot provider starts. Its state is `clean`
  when no tracked survivor was seen, `leftovers` when one was seen, or
  `unavailable` when listing failed, timed out, or is unsupported. `tracked` counts up to
  4096 process identities and `tracking_truncated` flags a tracking or listing
  limit. `leftovers` contains up to 32 entries with `pid`, `pgid`, `name`,
  and `verified`. If Due cannot confirm a still-existing PID's start time,
  it reports `verified: false`, `name: null`, and the last observed `pgid`.
  `leftovers_truncated` flags additional candidates. Final observation can
  find new survivors and waits at most two seconds after the wrapper returns.
  Processes can detach between samples and escape observation. The report
  leaves status and exit code unchanged.
- `resume_check` describes a resumed run's local session check, including on
  dry runs. Its `outcome` is `clear`, `refused`, `not_found`, `unavailable`,
  or `skipped`. Refusals add `reason`, `state`, and `holder` when known.
  With `unavailable`, the run went ahead unchecked and `detail` says why.
  This usually happens when Due runs in a sandbox that hides other processes
  or denies `ps` or `lsof`.
- `error` contains `kind`, `message`, and nullable `provider_exit_code`.
  Trace-enabled runs also include `run_id` and a trace delivery summary.

Read typed errors before interpreting prose: `authentication`, `max_turns`,
`max_budget`, `configuration`, `session_not_found`, `session_busy`, `resume_unverified`,
`worker_depth_limit`, `unsupported`, `provider`, `protocol`, `io`,
`invalid_input`, `timeout`, `cancelled`, and `not_found`.
Unknown native failures remain `provider`. Missing Claude structured data or
invalid Codex JSON on an otherwise successful schema run becomes `protocol`.
An earlier native, timeout, or cancellation failure keeps its category.
Some buffered Claude cap errors expose only session and cost; metadata can be incomplete.

Exit codes are 0 for success/planning, 1 for execution failures, 2 for invalid
input, 124 for timeout, 127 for a missing executable, and 130 for cancellation.

**Exit 3** For `due run`, the session check blocked resume before the
provider started.
For `due session`, the lookup found no matching ID or several matches.

On `session_busy`, act on `resume_check.reason` and `resume_check.holder`.
`turn-open` means a turn is open. Use `due session wait ID`, then retry.
For `open-elsewhere` with holder `server`, retry after a minute. A Codex
app-server without a client can keep the lock briefly before it exits.
For `open-elsewhere`, `taken`, `not-at-prompt`, or `exited` with a TUI,
desktop app, or pilot, close the session there or continue it there.

On `resume_unverified`, a required check yielded `not_found` or `unavailable`.
Read `resume_check.outcome` and, for `unavailable`, `resume_check.detail`.
The default `enforce` policy allows both outcomes. Dry runs apply the same
policy and keep the observed outcome.

The resume check protects against Claude Code silently forking a held session.
Codex refuses a second writer on its own. Use `--resume-check skip` or
`--no-resume-check` to bypass the check. The check and provider start are not
atomic. Another process can take the session between them.

When retrying after a refusal, choose new paths for any `--trace-file` and
`--result-file` options.

After argument parsing, JSON mode emits one result even on runtime failure;
CLI syntax errors instead follow normal stderr/exit-2 behavior.
Request intake errors use `provider: null`, `invalid_input`, and exit 2. Runtime
errors after resolution identify the selected provider in the same envelope.
Intake precedes tracing: errors may print plain stderr even with `--trace=json`,
and no trace file is created when intake fails.
Successful dry runs have `status: planned` and an `invocation`, with no provider execution.
When instructions apply, the plan's `stdin_bytes` and the `prompt_ready` record's
`prompt_bytes` cover the combined input. Both also report `instructions_bytes`
for the instructions alone.

A valid schema or successful execution does not verify artifacts or side effects.
Check claimed changes and actions against the workspace or authorized external system.
Load `delegate/references/run.md` for execution or `delegate/references/observe.md` for progress.
`due run --help` lists every flag; `setup/references/overview.md` has a troubleshooting
table keyed by exit code.
