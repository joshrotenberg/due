# Traces

A trace is a sequence of progress records for one `due run`. Tracing is
opt-in. It reports that things happened, not what was said: by default a
record carries no prompt, answer, argument or path.

## Sinks

| Option | Sink | Format |
| --- | --- | --- |
| `--trace` or `--trace=text` | stderr | One readable line per record. |
| `--trace=json` | stderr | One JSON object per line. |
| `--trace-file PATH` | A new file | One JSON object per line. |

- Both sinks can be enabled together and receive the same records.
- The trace file MUST be created exclusively. An existing path fails with
  kind `io` before any provider starts. On Unix the file mode is `0600`. A
  relative path resolves from the caller's directory.
- `--trace-detail` and `--trace-interval` without a sink are invalid input.
- Enabling any sink switches the provider to streaming output. See [provider
  invocation](run.md#provider-invocation). The final stdout document is
  unchanged.
- Tracing MUST NOT change the run's status or exit code.

## Record format

`due schema trace` MUST print a JSON Schema for one record. Every record
except `run_error` has these fields:

| Field | Type | Meaning |
| --- | --- | --- |
| `schema_version` | integer | `1`. |
| `run_id` | string | A fresh UUID for this invocation. The result carries the same value. |
| `provider` | string | `claude` or `codex`. |
| `event` | string | The event name. |
| `seq` | integer | Starts at 1 and increases by 1 per record. |
| `timestamp_ms` | integer | Wall-clock time in milliseconds since the Unix epoch. |
| `elapsed_ms` | integer | Monotonic time since `run_started`. |
| `idle_ms` | integer | Time since the last record that counts as activity. Every event except `heartbeat`, `cleanup`, and the three warning events counts. |
| `activities_started`, `activities_completed`, `activities_failed`, `messages` | integer | Running counters, including this record. |
| `dropped_records` | integer | Records dropped so far because the queue was full. |
| `session_id` | string | Present once the provider's session ID is known. |
| `pid`, `pgid` | integer | Present once the provider process exists. `pgid` only where process groups exist. |

Identifier fields (`session_id`, `activity_id`, `tool`) hold 1 to 160
characters from `A-Z a-z 0-9 _ - . : /`. A native value outside that set is
replaced by the literal `redacted`.

## Events

| Event | When | Additional fields |
| --- | --- | --- |
| `run_started` | Tracing begins, after any prompt editing. | `resumed`, `ephemeral`, `dry_run` booleans. `timeout_ms` when a deadline is set. `correlation_id` when a valid caller label was supplied. `profile` when a named profile was used. |
| `prompt_ready` | The provider prompt is ready. | `prompt_bytes` counts the full input, including any instructions and separator. `instructions_bytes` counts the instructions alone and is present only when they apply. |
| `env_warning` | A requested variable is not set, or a cloud sign-in hint exists. | `message`. |
| `settings_warning` | A Claude settings file was skipped. | `message`. |
| `network_enabled` | `net` is on. | `message`, the [network warning](access.md#launch-warnings). |
| `process_started` | The provider process exists. | `pid`, `pgid`. |
| `session_started` | A session ID is first observed, or changes. | `session_id`. |
| `turn_started` | The provider began the turn. | none |
| `thinking_started` | Claude began a thinking block. | none |
| `response_started` | Claude began a text block. | none |
| `activity_started` | A tool or action began. | `activity`, optional `activity_id`, `tool`, `detail`. |
| `activity_detail` | A label arrived after the start. | `activity`, `detail`, optional `activity_id`, `tool`. |
| `activity_completed` | A tool or action ended. | `activity`, `status`, optional `activity_id`, `tool`, `detail`, `activity_duration_ms`. |
| `message_completed` | An assistant message was observed. | `message_bytes`, optional `detail`. |
| `provider_error` | Codex reported an `error` event or completed an error item. | none |
| `turn_completed` | The provider reported success for the turn. | none |
| `turn_failed` | The provider reported failure for the turn. | none |
| `cancel_requested` | Cancellation was observed. | none |
| `heartbeat` | Each heartbeat period. | `state: "waiting"`. |
| `cleanup` | After the one-shot wrapper settles, if a provider started. | `state`, `tracked`, `tracking_truncated`, `leftovers`, and `leftovers_truncated`, as in the [cleanup result](results.md#process-cleanup). |
| `run_finished` | The execution outcome is known. | `scope: "execution"`, `status`, `exit_code`, `duration_ms`. On failure `error_kind` and `provider_exit_code`. `usage` and `cost_usd` when known. |

Ordering: `run_started` is first and `run_finished` is last. A dry run emits
`run_started`, `prompt_ready`, any `env_warning`, and `run_finished` with
status `planned`. A provider that does not report an event leaves it out. Due
MUST NOT invent starts, completions or statuses.

`run_finished` describes execution before final result delivery. A later
stdout or result-file write failure makes Due exit 1.

### Heartbeats

While a sink is enabled and the provider runs, a `heartbeat` is emitted every
`--trace-interval`, 5 seconds by default, starting one period after the
prompt is ready. A heartbeat shows that Due is alive and waiting. It is not
evidence of provider progress. Missed periods are skipped, not replayed.

### Activities

`activity` is one of `command`, `file_change`, `mcp_call`, `web_search`,
`plan_update`, `status_update`, `tool_call`, `unknown`. Completion `status`
is `succeeded`, `failed`, `cancelled` or `unknown`. `activities_failed`
counts completions with status `failed`.

| Provider | Source | `activity` | `tool` |
| --- | --- | --- | --- |
| Claude | Tool `Bash` | `command` | The tool name. |
| Claude | `Edit`, `Write`, `MultiEdit`, `NotebookEdit` | `file_change` | The tool name. |
| Claude | `WebSearch`, `WebFetch` | `web_search` | The tool name. |
| Claude | `TodoWrite`, `TaskCreate`, `TaskUpdate`, `EnterPlanMode`, `ExitPlanMode` | `plan_update` | The tool name. |
| Claude | A tool whose name starts with `mcp__` | `mcp_call` | The tool name. |
| Claude | Any other named tool | `tool_call` | The tool name. |
| Claude | A tool with no name | `unknown` | none |
| Codex | Item `command_execution` | `command` | `command_execution` |
| Codex | Item `file_change` | `file_change` | none |
| Codex | Item `mcp_tool_call` | `mcp_call` | `mcp_tool_call` |
| Codex | Item `web_search` | `web_search` | none |
| Codex | Items `todo_list`, `plan` | `plan_update` | none |
| Codex | Item `status_update` | `status_update` | none |
| Codex | Any other item except `agent_message`, `reasoning`, `error` | `unknown` | none |

Claude activities start at the first sight of a tool use, in a content block
start or in an assistant message, and complete when a `tool_result` for the
same ID arrives. A missing `is_error` or `false` is `succeeded`, `true` is
`failed`, any other type is `unknown`. Each ID is started and completed at
most once.

Codex activities start on `item.started` and complete on `item.completed`.
Status is `cancelled` for item status `cancelled`, `failed` for a nonzero
exit code or status `failed`, `succeeded` for status `completed` or
`succeeded` or exit code 0, else `unknown`.

`activity_duration_ms` is the time between the start and completion records
of the same `activity_id`, when both were seen.

## Content limits

Default records MUST NOT contain prompt text, provider arguments, model
output, reasoning, tool input, tool results or raw provider diagnostics.

These lines can carry a path or a caller-supplied value without
`--trace-detail`:

- `run_started` carries the caller's explicit `correlation_id` label.
- `cleanup` can contain kernel short process names without arguments.
- `settings_warning` names the Claude settings file that was skipped, by its
  full path.
- The [notices outside the run sequence](#notices-outside-the-run-sequence)
  carry Due's own error message verbatim. That message can quote a path, an
  option value or a session ID.

A caller that stores or shares a trace SHOULD treat those lines as
containing local paths. `env_warning` names variables, never values.

With stderr tracing in either format, Due suppresses provider diagnostics
and ordinary run error text. The trace keeps the error kind and exit code.
`--output json` carries the run's error message on stdout.

`--trace-detail` adds a `detail` object to supported records:

| Key | Content |
| --- | --- |
| `text` | At most 240 bytes of UTF-8. Control and invisible formatting characters are written as visible escapes. |
| `truncated` | True when the label was cut. |
| `source` | Present only as `permission_check_input`. |

| Record | Detail source |
| --- | --- |
| Claude `Bash` activity | The command. |
| Claude file tools | The file or notebook path. |
| Other Claude tools | The tool name. |
| Codex `command_execution` | The command. |
| Codex `file_change` | The first changed path. |
| Codex `mcp_tool_call` | The tool name. |
| `message_completed` | The first user-facing text of the assistant message. |
| `activity_detail` with `source` | For a denied Claude `Bash` call, the command reported by the permission check, which can differ from the requested one. |

Reasoning, prompts and tool results are never detail sources. Details can
contain paths, command arguments and other provider content.

## Loss accounting

Records pass through a bounded queue so that a slow sink cannot delay provider
cleanup.

- A record that does not fit in the queue is dropped and counted. `seq` still
  advances, so gaps reveal loss.
- A sink that fails is disabled for the rest of the run. The other sink
  continues.
- At the end of the run Due waits a bounded time for the queue to drain.

The result's `trace` object reports delivery:

| Key | Meaning |
| --- | --- |
| `incomplete` | True when records were dropped, a sink failed, or draining did not finish in time. |
| `dropped_records` | The number of records dropped by the queue. |

An unresponsive sink can miss the final record.

### Compatibility notes: trace budgets

Non-normative. The queue holds 1,024 records. The drain wait and the wait
for writing one notice are 2 seconds each. Running activity IDs are tracked
for at most 1,024 open activities.

## Notices outside the run sequence

With `--trace=json`, Due writes standalone notices on stderr as JSON lines
without `run_id` or `seq`.

| Line | When | Fields |
| --- | --- | --- |
| `run_error` | Result file reservation failed, the request was rejected, or tracing could not start. | `schema_version`, `event`, `timestamp_ms`, `elapsed_ms`, `exit_code`, `error_kind`, `message`, and `provider` when known. |
| `editor_run_error` | The same, or an editor failure, when `--editor` was given. | `event`, `message`. |
| `prompt_saved` | An edited prompt was kept after an unsuccessful run. | `event`, `path`, `directory`, `message`. |
| `result_file_error` | Due could not publish a settled result to its reserved path. | `event`, `message`. |

Writing a notice MUST NOT block the run for more than a bounded time. Without
`--trace=json` the saved-prompt and result-file notices are `due:` text lines.

Current behavior (non-normative). The trace schema and `due trace summarize`
accept `run_error` among these notices. Use the trace file as the input to
`due trace summarize` when stderr includes other standalone notices.

## Trace summary

`due trace summarize FILE` reads a saved JSON-lines trace offline. It starts
no provider and never modifies the file.

| Item | Rule |
| --- | --- |
| Input | Each line MUST be a JSON object with `schema_version` 1 that satisfies the record rules above. Unknown event names are accepted and counted. |
| `run_error` lines | Validated and counted in `records`. They create no run entry. |
| Limits | 1 MiB per line, 128 runs, 256 event names and 256 activity kinds per run, 4,096 open activity IDs per run. |
| Output | `--output text` prints a readable summary. `--output json` prints one summary or one error object. `due schema trace-summary` prints the JSON Schema. |
| Exit codes | 0 when the file was read and summarized, whatever the recorded run did. 1 when the file cannot be opened or stdout cannot be written. 2 for an invalid or oversized record, a limit, or a usage error. |

The JSON error object is `{"schema_version":1,"error":{"kind":K,"message":M}}`
with `kind` `io` or `invalid_input`.

The summary is `{"schema_version":1,"records":N,"runs":[...]}`. Runs are
ordered by `run_id`. Each run has:

| Key | Meaning |
| --- | --- |
| `run_id`, `provider` | From the records. Two providers under one `run_id` is an error. |
| `session_id`, `session_id_changes` | The last session ID seen and how often it changed. |
| `pid`, `pgid` | The last values seen, else null. |
| `records`, `event_counts` | Record count, and count per event name. |
| `elapsed_ms` | The largest `elapsed_ms` seen. |
| `status`, `exit_code` | From `run_finished`. Null when it is absent or when terminal records disagree. |
| `terminal_records`, `terminal_conflict` | How many `run_finished` records were seen and whether they disagree. |
| `run_started_observed` | Whether `run_started` was seen. |
| `delivery` | `sequence_gap_records`, `non_increasing_sequences`, `reported_dropped_records`. |
| `activities` | `started`, `completed`, `failed`, `unmatched_starts` (IDs), `completions_without_observed_start`, `starts_without_id`, `completions_without_id`, `duplicate_starts`, `completion_status_counts`, `by_kind`. |
| `messages` | Count of `message_completed` records. |
| `reported_counts` | The largest running counters seen in the records. |

A missing terminal record leaves the outcome unknown. It MUST NOT be reported
as a failed run. A summary cannot detect every loss, so callers SHOULD also
keep the result's `trace` object.
