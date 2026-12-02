# Results

Every run or turn ends in one result. This page specifies the result
envelope, how provider output is normalized into it, and the exit codes of
`due run`. The same envelope is the turn result of [resident
workers](workers.md), with the differences stated there.

## Output channels

| Mode | Stdout | Stderr |
| --- | --- | --- |
| `--output text`, success | The final answer, followed by a newline when it does not already end with one. | Provider diagnostics and warnings. |
| `--output text`, failure | Nothing. Partial text is never printed. | Provider diagnostics, then `due: MESSAGE`. |
| `--output text`, dry run | The [text plan](run.md#dry-run). | Warnings. |
| `--output json` | Exactly one JSON result followed by a newline, for success, for a plan, and for every failure after argument parsing. | Provider diagnostics, then `due: MESSAGE` on failure. |

- When stderr tracing is enabled, in either format, Due MUST suppress native
  diagnostics and normal run error text. See
  [content limits](traces.md#content-limits).
- A failure to write stdout makes Due exit 1, whatever the run's own status.
  A broken pipe is not reported on stderr.
- A closed stderr MUST NOT suppress stdout or change the exit code.
- A result file reservation failure follows the intake error rules. JSON
  output includes the `invalid_input` envelope. Text output leaves stdout
  empty. Stderr carries the diagnostic or the
  [JSON intake notice](traces.md#notices-outside-the-run-sequence).

### Result file

After a successful `--result-file` reservation, Due MUST publish the final
result before writing stdout, including after intake rejection, provider
failure, timeout, cancellation, or a dry run. The file MUST match the exact
bytes of JSON stdout for the same result, including its trailing newline.
Due serializes the JSON once before writing either destination. It writes
and syncs a `.due-result-*` temporary file in the target directory. Before
atomically renaming it, Due checks that the destination is still a regular
file. On Unix both files are created with mode `0600` and Due also compares
the destination's device and inode to those of the reservation. This check
narrows the race with path changes. The path can still change between the
check and rename.

If publishing fails, Due cleans up the temporary file and reports the
failure on stderr before attempting stdout. A hard kill during publication
can leave the temporary file behind. Any delivery failure takes precedence
over the execution exit code. The envelope and the trace's execution status
retain the original outcome.

After Due stops, an absent path means no provider started only if nothing
else removed or replaced the file. If the path is missing during a run or a
cleanup job may have removed it, check the trace and `due session` before
retrying. An empty reservation leaves provider activity uncertain. A complete
result at the expected path is authoritative when the caller controls that
path. See [recovering a result](../run/index.md#recovering-a-result).

## Result envelope

`due schema result` MUST print a JSON Schema for this object. Consumers
SHOULD ignore unknown fields. New optional fields MAY be added within
`schema_version` 1.

| Field | Type | Presence | Meaning |
| --- | --- | --- | --- |
| `schema_version` | integer | Always | `1`. |
| `run_id` | string | When tracing was initialized | The UUID shared with the trace records. |
| `correlation_id` | string | When the CLI was given a valid label | The caller's `--correlation-id`, also included in `run_started` when traced. |
| `trace` | object | When tracing was initialized | [Trace delivery summary](traces.md#loss-accounting). |
| `cleanup` | object | When a one-shot run started a provider | [Process cleanup report](#process-cleanup). |
| `permission_denials` | object | When any were reported | See [permission denials](#permission-denials). |
| `provider` | `"claude"`, `"codex"` or null | Always | Null only for an [intake rejection](run.md#validation). |
| `provenance` | object | Always | See [provenance](#provenance). |
| `status` | string | Always | See [status](#status). |
| `text` | string | Always | The final answer, or retained partial text on failure. Empty when there is none. |
| `structured_output` | any JSON value or null | Always | See [structured answers](#structured-answers). |
| `structured_output_present` | boolean | Always | True when `structured_output` carries a value, including an explicit JSON null. |
| `answer_schema_validation` | string | Always | `not_requested`, `not_performed` or `not_resolved`. |
| `session_id` | string or null | Always | The provider's session or thread ID, when observed. |
| `resume_check` | object | When a resume check produced an outcome | See [resume check](lifecycle.md#resume-check). Absent when the check rejected the request because the session belongs to the other provider. |
| `usage` | object or null | Always | See [usage and cost](#usage-and-cost). |
| `cost_usd` | number or null | Always | Provider-reported cost. |
| `duration_ms` | integer | Always | Elapsed time as measured by the surface that ran the turn, excluding prompt editing. The CLI and the MCP `run` tool measure it. A result returned directly by the library [execute](library.md#operations) operation carries 0. |
| `error` | object or null | Always | See [errors](#errors). Non-null exactly when the status is `failed`, `timed_out` or `cancelled`. |
| `invocation` | object | Exactly when the status is `planned` | `binary`, `cwd`, `args`, `stdin_bytes` (full input, including any instructions and separator), `env`, `instructions_bytes` when instructions were applied (instructions alone), and `profile` when a named profile was used. |
| `access` | string | Always | `read`, `edit` or `inherit`. |
| `net` | boolean | When `access` is `read` or `edit` | The network opt-in. |
| `net_note` | string | When the provider has one | See [networking](access.md#networking). |
| `env` | object | When the environment was resolved | The [environment report](access.md#environment-report). |
| `deny_files` | array | When nonempty | See [deny rules](access.md#claude-deny-rules). |

`invocation.env` repeats the top-level `env` of a plan. Provider diagnostics
are not part of the JSON result.

Paths in `invocation` and `deny_files` replace invalid UTF-8 with the Unicode
replacement character when serialized.

Current behavior (non-normative): an intake rejection reports `access:
"inherit"` and no `env`, because nothing was resolved.

## Process cleanup

| Field | Meaning |
| --- | --- |
| `state` | `clean` if no tracked survivor was seen, `leftovers` if one or more survivors were observed or suspected, or `unavailable` if process observation failed, timed out, or is unsupported. |
| `tracked` | Count of distinct process identities tracked so far, capped at 4096. |
| `tracking_truncated` | True when the tracking or process listing limit was reached. Each listing visits at most 16,384 entries. |
| `leftovers` | Up to 32 observed or suspected survivors. Each has `pid`, `pgid`, `name`, and `verified`. |
| `leftovers_truncated` | True when more than 32 tracked survivors were seen. |

The final listing can discover additional processes. If a tracked PID still
exists and Due cannot read its start time, the entry has `verified: false`,
`name: null`, and the last observed `pgid`. Verified entries carry the
kernel's short process name without arguments.

`clean` means no tracked survivor was seen. Check `tracking_truncated` for
observation limits. A process that starts and detaches between samples can be
missed. Due reports empty `leftovers` when observation is unavailable,
including when final observation takes longer than two seconds. Cleanup
reporting leaves the status and exit code unchanged.
See [cleanup guarantees](lifecycle.md#cleanup-guarantees).

## Status

| `status` | Meaning | `error.kind` |
| --- | --- | --- |
| `succeeded` | The provider completed the turn. | none |
| `planned` | A dry run resolved the invocation. | none |
| `timed_out` | The deadline passed. | `timeout` |
| `cancelled` | The caller cancelled the run. | `cancelled` |
| `failed` | Any other failure, including rejected input. | any other kind |

A `succeeded` status describes execution only. It does not say the task was
done correctly. Denied actions can occur inside a successful turn.

## Errors

`error` is an object with `kind`, `message` and `provider_exit_code`. The
message is bounded.

`provider_exit_code` is the provider's exit status when Due attached one to
this error, else null. It is attached when a nonzero exit is what failed the
run or accompanied a provider-reported failure. It is null for a failure Due
found in the output of a provider that exited with status 0, for a
cancellation, for a deadline, and for every failure before the provider
started. A null value therefore does not mean the provider did not run.

| `kind` | When | Exit code |
| --- | --- | --- |
| `invalid_input` | The request, options, paths or native arguments were rejected. | 2 |
| `worker_depth_limit` | Starting the worker would exceed the [depth limit](run.md#worker-depth). | 1 |
| `session_busy` | The [resume check](lifecycle.md#resume-check) refused the session. | 3 |
| `resume_unverified` | The required [resume check](lifecycle.md#resume-check) yielded `not_found` or `unavailable`. | 3 |
| `not_found` | The provider executable was not found. | 127 |
| `timeout` | The deadline passed. | 124 |
| `cancelled` | A handled signal or a cancellation request stopped the run. | 130 |
| `authentication` | The provider reported a credential failure. | 1 |
| `max_turns` | The provider reached its turn limit. | 1 |
| `max_budget` | The provider reached its spending limit. | 1 |
| `configuration` | The provider rejected its configuration, including an answer schema it cannot use. | 1 |
| `session_not_found` | The provider could not find the session to resume. | 1 |
| `unsupported` | The provider version or the platform lacks a required capability. | 1 |
| `provider` | The provider reported a failure with no more specific kind. | 1 |
| `protocol` | Provider output did not match the expected protocol, or a capture limit was exceeded. | 1 |
| `io` | A file or process operation by Due failed. | 1 |

## Exit codes of `due run`

| Code | Meaning |
| --- | --- |
| 0 | Success, or a dry run that planned. |
| 1 | Execution failure, or stdout or the final result file could not be written. |
| 2 | Invalid input, including command-line usage errors, result file reservation failures and editor failures. |
| 3 | The resume check blocked the run before the provider started. |
| 124 | Deadline. |
| 127 | Provider executable not found. |
| 130 | Cancellation. |

## Provenance

`provenance.requested` records what the caller asked for,
`provenance.configured` the model and effort the provider recorded as the
turn's configuration, and `provenance.reported` what provider message output
established.

| Field | Content |
| --- | --- |
| `requested` | Null for an intake rejection. Otherwise `{model, effort}` with the merged shared model and effort, each null when not set. A model over 1 MiB is rejected input: the library reports it as null, and `due run` reports the model as given. |
| `reported.models` | Unique model IDs observed this turn, in order. At most 16 entries of at most 256 bytes each. |
| `reported.effort` | Always null today. |
| `reported.truncated` | True when an ID was dropped by either bound. |
| `configured` | `{model, effort, source}`, each null without evidence. `source` is `codex_turn_context`, `codex_thread` or `claude_init`, and is null exactly when both values are null. Values follow the same bounds as reported model IDs. Absent from results saved before the field existed. |
| `cli` | `{version, source}`. The version is nonblank and at most 64 printable ASCII bytes. Both fields are null without usable evidence. The field may be absent from older saved results. |

- `claude_init` uses `claude_code_version` from the latest root `system` record
  with subtype `init` for the turn, in both one-shot and resident Claude. An init
  without a usable version clears both fields.
- `codex_version` uses the version from a successful `codex-cli X.Y.Z`
  response to `--version`. On a cache miss, Due probes before the one-shot turn
  with the same resolved executable, working directory and environment, and
  no stdin. The probe process limit is the smaller of five seconds and a
  quarter of the run timeout, or five seconds when no run timeout is set.
  This limit excludes waiting for the process-wide start lock. Probe time
  counts toward `duration_ms` on surfaces that measure it. Due caches a
  probed version by executable identity within one Due process and retries
  after a failed probe. Failure,
  unrecognized output, a probe timeout, or failure to start the turn process
  leaves both fields null. Cancellation stops the probe and cancels the run.
  Dry runs skip the probe. A resumed rollout's `session_meta.cli_version`
  describes the original session and is never used here.
- `codex_user_agent` uses the version from the leading product in the app
  server's `initialize` response user agent, when the wrapper exposes it.
  Resident turns use the evidence from their worker's handshake.

Configured values come from provider configuration records, never from
message metadata:

- One-shot Codex: the first `turn_context` record the rollout gained during
  this run, and only when the run started a turn. Ephemeral runs, runs that
  failed before their turn started, and lookups that miss their deadline leave
  the fields null. An unusable first record leaves them null; there is no
  fallback to an earlier record.
- Resident Codex: the `model` and `reasoningEffort` that `thread/start`,
  `thread/resume` or `thread/fork` returned. An effort Due sends on
  `turn/start` replaces the effort once the provider accepts the request.
- Claude, one-shot and resident: the model from the `system` record with
  subtype `init`. Claude records no effort there. A resident worker carries the
  last configuration to turns without an init record, and resets it when an
  init names a different native session.

A model ID is evidence only when it comes from Claude assistant message
metadata: an `assistant` record, or a `stream_event` whose event is
`message_start`, with role `assistant` and a `model` string. A record counts
when its `parent_tool_use_id` is absent, null, or a nonempty string, so
messages of native subagents count. A record whose `parent_tool_use_id` is an
empty string or any other type is ignored, as are the placeholder
`<synthetic>`, blank IDs and IDs with control characters. Requested aliases,
prose, init metadata and accounting records MUST NOT be reported.

Codex output carries no model report, so its list is empty; see `configured`
for the model a Codex turn ran with. An empty list means unknown. Several IDs
do not select one effective model.

## Usage and cost

`usage` is null or an object whose six counters are each an integer or null:
`input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`,
`output_tokens`, `reasoning_output_tokens`, `total_tokens`.

- Counters are the provider's numbers. Due MUST NOT derive totals or costs.
  Whether cached tokens are included in `input_tokens` differs by provider.
- `cost_usd` is the cost Claude Code reports. It is null for Codex.

## Structured answers

`--schema FILE` asks the provider for an answer that matches a JSON Schema.

- The file MUST contain a JSON object or boolean. It is read once before the
  provider starts. Claude receives the document inline. Codex receives the
  path of a private copy.
- The provider enforces the schema. Due MUST NOT validate the answer, repair
  it, or retry.
- `answer_schema_validation` is `not_performed` when the shared schema was
  requested and `not_requested` otherwise. It is `not_resolved` for an intake
  rejection, unless `--schema` was given on the command line, which yields
  `not_performed`.

| Provider | `structured_output` | Missing answer on an otherwise successful schema run |
| --- | --- | --- |
| Claude | The `structured_output` value of the terminal result, kept even without `--schema` and even on failure. | Kind `protocol`. |
| Codex | The final text parsed as JSON, only when the shared schema was requested. | Kind `protocol`. A parse failure never replaces an existing error. |

## Normalizing Claude Code output

Without a trace sink the provider prints one JSON document: an array of
records, or a single result object. With a trace sink it prints one JSON
record per line. Both are read with the same rules.

A record is a root record when `parent_tool_use_id` is absent or null. In an
array of records and in a line stream, only root records decide the outcome.
A single result object printed on its own is used as the result without
looking at `parent_tool_use_id`.

A terminal result is a root record with `type: "result"`, a boolean
`is_error`, and an optional string `subtype`. A `result` record without that
shape is a `protocol` error.

| Result content | Outcome |
| --- | --- |
| `is_error` false and `subtype` absent or `success` | Success. `text` is `result`. |
| Success with empty `result` and a `structured_output` | Success. `text` is the structured value serialized as JSON. |
| Success with no string `result` and no `structured_output` | Kind `protocol`. |
| `subtype` `error_max_turns` | Kind `max_turns`. |
| `subtype` `error_max_budget_usd` | Kind `max_budget`. |
| Any other failure | Kind `authentication` when the message is a known login failure, else `provider`. |

The failure message is the `errors` array joined with newlines, else the
`result` text, else a fixed message. `session_id`, the cost and the usage of
the record are kept on success and failure.

Several root results can appear in one invocation, for example when a
background task wakes the session. Each run of root `assistant`, `user` or
`system` init records after a result opens a continuation.

- The last admitted result supplies the answer, status, structured output,
  session ID and cost.
- Usage counters are summed across admitted results. A counter missing from
  any result is null. Usage missing from any result makes `usage` null.
- Two root results with no continuation between them, a continuation that is
  never closed by a result, and an invalid result are `protocol` errors.
- Results of native subagents contribute nothing.

Failure handling:

| Situation | Outcome |
| --- | --- |
| The process exits with status 0 and there is no usable terminal result | Kind `protocol`, with `provider_exit_code` null. For a traced run, `text` keeps the latest complete root assistant message that had text. |
| The process exits nonzero and the terminal result reports a failure | The terminal result's error is used, with `provider_exit_code` added. |
| The process exits nonzero although the terminal result reports success | Failure with kind `provider` and the exit code. The message is the provider's stderr, or its exit status. The terminal record's text, session ID, usage, cost and structured output are kept. |
| The process exits nonzero without one | Kind `provider`, with the provider's stderr as the message, or its exit status. |
| A credential failure is recognized in provider output | Kind `authentication`. A rate limit or quota failure is `provider`. |
| The provider version is refused as unsupported | Kind `unsupported`. |

Current behavior (non-normative): credential, rate-limit and cap failures are
recognized by matching known phrases in provider output, such as
`Not logged in · Please run /login` and messages that start with `login
expired`. The phrase lists are tied to the provider versions in use.

### Permission denials

The `permission_denials` array of each admitted result is merged into
`permission_denials.items`, each `{tool_name, tool_use_id}`. At most 64 items
are kept, deduplicated by `tool_use_id`. Identifiers MUST be 1 to 160
characters from `A-Z a-z 0-9 _ - . : /`. `incomplete` is true when an entry
was malformed or dropped by the bound. The field is omitted when there are no
items and nothing was dropped.

## Normalizing Codex output

Codex prints JSON lines on stdout. A line is an event only when its first
non-blank character is `{`. Other lines are ignored. An event line that is
not valid JSON is a `protocol` error, and only the events before it
contribute data.

| Event | Use |
| --- | --- |
| `thread.started` | `thread_id` is the session ID. Without it, the first session ID carried by any event is used. Two different IDs are a `protocol` error. |
| `turn.completed` | The turn finished. Its usage becomes `usage`. |
| `turn.failed` | The turn failed. Kind `configuration` when the API error code is `invalid_json_schema`, else `provider`. |
| `item.*` with an agent message | The latest message text is kept as partial text. |

| Situation | Outcome |
| --- | --- |
| `turn.completed` seen and the final-message file is readable | Success. `text` is the file content with one trailing line terminator removed. |
| `turn.completed` seen and the file is missing, unreadable or over its limit | Kind `protocol`. |
| No `turn.completed` and no `turn.failed` | Kind `protocol`. `text` keeps the latest agent message. |
| `turn.failed` | Failure as above. `text` is the final-message file when readable, else the latest agent message. |
| The process exits nonzero | A recognized credential, configuration, untrusted-directory or missing-session failure maps to `authentication`, `configuration`, `configuration` or `session_not_found`. Otherwise the event-derived error is kept when there is one, else kind `provider` with stderr as the message. |

A cancellation, deadline or transport failure overrides an earlier terminal
event. A traced Codex run does not capture stderr of a successful process.

## Coinciding outcomes

More than one thing can go wrong in a run. The table states which outcome is
reported, what survives, and whether running the same assignment again could
repeat work the provider already did. Each row is covered by a test in the
repository's command-line test suite, with a fixture provider.

| Situation | Status, kind, exit | Fields that survive | Could a retry duplicate work? |
| --- | --- | --- | --- |
| The resume check refuses | `failed`, `session_busy`, 3 | `resume_check` only | No. Nothing started. |
| A required resume check yields `not_found` or `unavailable` | `failed`, `resume_unverified`, 3 | `resume_check` with the observed outcome and any `detail` | No. Nothing started. |
| Cancellation before a provider exists | `cancelled`, `cancelled`, 130 | None | No. |
| Cancellation or deadline while the provider runs, whatever the provider then prints or however it exits | `cancelled` or `timed_out`, exit 130 or 124, `provider_exit_code` null | In traced runs, the session ID and the latest assistant text, or a terminal record's data when one had arrived. In untraced runs, none. | Yes. Effects before the stop remain. |
| Cancellation or deadline, and the provider's stderr looks like a rate limit | As the row above. The stop reason wins. | As above | Yes. |
| The provider reports success and then exits nonzero | `failed`, `provider`, 1, with the exit code | Text, session ID, usage, cost, structured output | Yes. The turn completed. |
| The provider reports a turn or spending cap, or a credential failure, and exits nonzero | `failed`, `max_turns`, `max_budget` or `authentication`, 1, with the exit code | Session ID and cost. Text when the record had it. | Yes for a cap: the turns before it ran. Unknown for a credential failure: work before it remains. |
| A cap result, and stderr that looks like a rate limit | The cap kind. An explicit result wins over stderr text. | As above | Yes. |
| A nonzero exit with no terminal result, or an invalid one | `failed`, `provider`, 1, with the exit code | Partial text and session ID when observed | Unknown. The provider may have acted. |
| Exit status 0 with malformed or missing terminal output | `failed`, `protocol`, 1, `provider_exit_code` null | The data of the valid records before the fault | Yes. The turn may have completed. |
| Codex completes the turn but reports a different or no thread ID for a resume | `failed`, `protocol`, 1 | Answer text, usage, the observed thread ID | Yes. The turn completed, possibly in another thread. |
| Codex reports a different thread ID and exits nonzero | `failed`, `provider`, 1, with the exit code | The observed thread ID | Unknown. |
| Codex reports a failed turn with conflicting thread IDs | `failed`, `protocol`, 1, with the exit code | Partial text | Unknown. |
| A schema run whose turn failed or was stopped | The failure's own status and kind. `answer_schema_validation` stays `not_performed`. | A partial answer that parses as JSON is kept as `structured_output`. It is not a valid answer. | By the failure's row. |
| Result file reservation fails | `failed`, `invalid_input`, 2 | The intake diagnostic on stderr. JSON output also carries the rejection on stdout. An existing path is untouched. | No. This attempt stopped before intake. |
| Any outcome, and stdout cannot be written | Exit 1 | The published result file, if requested and written. A trace records execution status in `run_finished`. | By the outcome's row when recoverable. Otherwise the provider may have acted. |
| Any outcome, and the final result file cannot be written | Exit 1 and a stderr notice before stdout | The original result on JSON stdout, if delivered. A trace records execution status in `run_finished`. | By the outcome's row when recoverable. Otherwise the provider may have acted. |
| Any outcome, and stderr is closed | The outcome's own exit code. Stdout is unaffected. | Everything | By the outcome's row. |

A retry is always the caller's decision. Due never retries.

## Partial output on failure

A failed result MAY carry `text`, `session_id`, `usage`, `cost_usd` and
`structured_output` that were observed before the failure. Retained data MUST
NOT change the status, and retained text MUST NOT be printed as an answer in
text mode. What is available depends on the provider and on where the failure
happened.
