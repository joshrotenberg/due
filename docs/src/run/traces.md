# Progress and traces

## Live progress

```sh
due run --provider claude -p "Fix the tests" --trace
due run --provider codex -p "Fix the tests" --trace --trace-file run.jsonl
due run --provider codex --stdin --output json --trace=json 2>progress.jsonl
```

Tracing reports process startup, session and turn activity, action starts and
completion or failure, message counts, elapsed time, and the final outcome.
While the provider runs, Due emits a heartbeat every five seconds, whether or
not other records were written in that period. Each heartbeat carries `idle_ms`,
the time since the last activity. `--trace-interval 1s` changes that period. It
is a liveness indicator, not a percentage or a claim that the provider is making
progress. Claude also reports the start of thinking and text blocks without
their contents.

Both adapters emit `activity_started` and `activity_completed` using the common
`activity` categories `command`, `file_change`, `mcp_call`, `web_search`,
`plan_update`, `status_update`, `tool_call`, and `unknown`. For example, Claude
`Bash` and Codex `command_execution` both become `command`. Completion has a
`status` of `succeeded`, `failed`, `cancelled`, or `unknown`; absent native status
is not invented. Starts or completion may be absent when the provider does not
report them. Activity and message counts describe observed events, not equivalent
units of work across providers. Assistant content is not counted as activity.
Codex `error` items are diagnostics, not activities: each completion produces a
`provider_error` record without its message, and the run outcome still comes
from the turn's terminal event.

### Trace records

Every progress record has `schema_version: 1`, a fresh UUID `run_id`, a monotonically
increasing `seq`, Unix `timestamp_ms`, `elapsed_ms`, `provider`, and `event`.
Available fields include native `session_id`, child `pid`/Unix `pgid`,
`activity_id`, tool names, `activity_duration_ms`, activity counters, message
byte counts, and `idle_ms`.
`run_started` carries `correlation_id` when you supply `--correlation-id TEXT`.
The result carries the same caller label.
After the provider settles, `cleanup` carries the fields from the
[result's cleanup report](results.md#process-cleanup). It can include the
kernel's short names of surviving processes even without `--trace-detail`.
This record leaves the `idle_ms` activity clock running.
`run_finished` includes status, exit code, error kind, usage, and available cost.
Its `scope: "execution"` describes the normalized execution outcome before final
result delivery. A later stdout or result-file write failure makes Due exit 1.
The same progress records go to both sinks when file and JSON stderr tracing
are enabled. `network_enabled` carries the `--net` warning in its `message`.
`env_warning` carries one missing-name or cloud sign-in warning by name only.
JSON stderr now gives command intake failures a versioned `run_error` record
with `timestamp_ms`, `elapsed_ms`, `error_kind`, `exit_code`, `message`, and
`provider` when known. Failures before tracing have no `run_id`, `seq`,
`idle_ms`, activity or delivery counters, or child identifiers. `due trace
summarize` counts these lines without creating a run entry. `--editor` retains
its standalone `editor_run_error` and `prompt_saved` notices.
A result-file write failure emits a standalone `result_file_error` notice
with a `message` on JSON stderr.
The final JSON result includes the matching `run_id` and a `trace` summary.

### Content limits

Default trace records exclude prompt text, argv, paths, model-generated text,
reasoning, tool arguments/results, and raw diagnostics. IDs and tool names are retained
with length/character restrictions. Due uses an explicit `tracing` target
allowlist; `RUST_LOG=trace` does not enable dependency payload logging. With
stderr tracing enabled (text or JSON), native diagnostics and Due's runtime
error messages are suppressed to keep the channel content-limited and JSONL
parseable.
The trace retains the error kind and exit code. Use `--output json` for detailed
runtime errors on stdout; those errors and final responses can contain provider content.

Captured provider stdout and stderr each have a cumulative 64 MiB ceiling in
buffered and streaming runs. Exceeding either ceiling fails the run; it does not
return a shortened successful answer. Codex final-message files have a 4 MiB
read ceiling and must be regular files. Diagnostic and error text is limited to
16 KiB of UTF-8, including a visible truncation marker. These are byte limits
on captured streams and the final file, not per-event limits or a hard process
memory ceiling. On Unix (including macOS and Linux), final-message reads use
`O_NOFOLLOW` and `O_NONBLOCK`. No-follow behavior is not verified on non-Unix
platforms.

Use `--trace-detail` with `--trace` or `--trace-file` to include supported command,
file/tool labels and user-facing assistant messages. Details are bounded and
marked when truncated; text output escapes terminal controls. They may contain
paths, command arguments, or other provider content, so enable them deliberately.
Reasoning/thinking, prompts, and raw tool results are never detail sources.

### Trace files and loss

Trace files are created exclusively, with mode `0600` on Unix; existing files
are never overwritten. Relative paths resolve from the caller's directory.
File creation failures stop before launching a provider. Records use a bounded
queue so slow logging cannot block provider cleanup; overflow drops records.
Shutdown allows up to two seconds to drain the queue. The final JSON's
`trace.incomplete` reports dropped records, sink failure, or incomplete draining,
and `trace.dropped_records` counts queue drops. Sequence gaps also reveal loss.
An unresponsive sink may miss the terminal event; tracing never changes the
provider's exit status.

Tracing is opt-in and uses the wrappers' live event APIs. Final stdout remains a
single answer or result document. With only `--trace-file`, normal stderr
diagnostics remain enabled, except successful Codex stderr is unavailable through
the current wrapper streaming API. Dry runs log planning only and never spawn a
provider.

Codex buffered and traced execution parse only trim-start object-prefixed JSONL
lines as events. Other lines are ignored and are outside event/trace completeness
accounting. Both paths use UTF-8 replacement decoding for captured stdout/stderr;
malformed object-prefixed JSON still fails, including after a terminal success.
Accepted prefix text, session and usage are retained when available. Streaming
parser cleanup can stop the child before its natural exit, so that exit code may
be unknown even when buffered execution observes one.

If a Claude stream ends without a terminal result, JSON failure output retains
the latest complete text-bearing top-level assistant message, concatenating its
text blocks. Later tool-only messages do not erase it. Thinking, tool payloads,
nested messages and token deltas are excluded. Native subagent messages with a
non-null `parent_tool_use_id` are excluded from answer recovery, even though they
are top-level JSONL records. An absent or null marker identifies root-session
text; malformed non-null markers are excluded as well. Valid terminal results
remain authoritative, including empty failures and structured-only success. Missing
terminal output remains a failure; retained text is not native structured output
and is never printed as an answer in text-mode failures.
Fallback applies only when no result event was received. An invalid result
object still fails without substituting assistant text.

### Summarizing a saved trace

Inspect a saved trace without starting a provider:

```sh
due trace summarize run.jsonl
due trace summarize run.jsonl --output json
```

The summary groups records by run, reports observed execution outcomes and
activities, and surfaces sequence gaps or missing boundaries. It tolerates
unknown event kinds for forward compatibility. A missing terminal event leaves
the execution outcome unknown; it does not turn an incomplete log into a failed
agent run. The summary command's exit status describes reading and parsing the
log, not whether the recorded agent succeeded. Malformed or oversized records
fail instead of silently disappearing. Memory is bounded: at most 1 MiB per line,
128 runs, 256 event types per run, and 4,096 unmatched activity IDs per run; split
larger logs before summarizing. `due schema trace-summary` exports the summary
and error contract. A summary cannot detect every sink loss;
retain the final result's trace-delivery metadata too.
