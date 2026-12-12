# Results and structured answers

## Structured answers

Optional caller examples cover [offline answer validation](https://github.com/joshrotenberg/due/blob/main/examples/offline-validation/README.md)
and [native schema smoke probes](https://github.com/joshrotenberg/due/blob/main/examples/native-schema-smoke/README.md).
They keep validation and compatibility evidence outside Due's execution status.

`--output json` serializes Due's result envelope. `--schema FILE` additionally
asks the model for an answer with a particular structure:

```sh
due run --provider claude -p "Summarize this repository" \
  --schema examples/summary.schema.json --output json
due run --provider codex -p "Summarize this repository" \
  --schema examples/summary.schema.json --output json
```

Both produce the same result fields, including `structured_output` as a JSON
value. The common schema option also works with `--resume`. `text` remains the
native final answer; for compatibility, an empty successful Claude answer uses
the serialized structured value as its text fallback. Native structured Claude
data is retained even without `--schema`, and even when accompanying nonempty
text. Codex text is decoded only when the common `--schema` option was supplied;
ordinary text that happens to look like JSON is left as text.

Schema paths resolve relative to the caller's directory, independently of
`--cwd`. Due checks that the file contains a JSON object or boolean and captures
its contents once. Claude receives that JSON inline; Codex receives a private
temporary snapshot kept alive until execution settles. Missing files, invalid
JSON, and common/native schema-option conflicts fail before spawning.

The selected provider enforces its supported JSON Schema constraints. Due does
not implement an additional schema validator, convert between provider subsets,
or repair/retry responses. Missing Claude structured data or invalid Codex final
JSON after an otherwise successful schema run is a `protocol` error. Existing
provider, timeout, or cancellation failures retain their category and any
available response data. Default trace logs contain neither schemas nor responses.

`structured_output_present` distinguishes an absent answer (`false`) from an
explicit JSON null (`true` with `structured_output: null`).
`answer_schema_validation` is `not_requested` without the common `--schema`, or
`not_performed` with it, including dry runs and resolved failures. Intake
failures use `not_resolved` when Due cannot determine schema intent; an explicit
CLI `--schema` still yields `not_performed`. It describes independent validation
by Due, not the provider's enforcement or a review verdict. If answer validity
is a gate, the caller must run its own schema validator.

## Results and errors

Text mode prints only the successful final answer, with a terminal newline.
Diagnostics go to stderr. Failed runs do not print partial answers in text mode.
For successful Codex turns, text comes from the `--output-last-message` file,
excluding intermediate commentary. Claude text comes from the terminal result,
including when verbose mode wraps records in an array. An empty successful result
with `structured_output` returns the serialized structured response.

For buffered Claude invocations, Due requests native `--output-format json --verbose`
and reads the resulting array of records. In a caller capture with
Claude Code 2.1.312, a background `sleep 8` produced two root `result` records
with a second `system/init` and `assistant` record between them; nonverbose JSON
contained only the final result. Due uses the last root result for answer,
status, structured output, session, and cumulative cost. It adds reported usage
counters across root result segments; a missing segment counter stays unknown.
Traced JSONL uses the same accounting and emits one completion phase for the
valid final native result when the invocation ends. Child results do not contribute.
Only a native JSON array or a single result object is supported in buffered
mode; concatenated JSON documents are not a supported transport.
Verbose buffered output captures the full native transcript, including tool
inputs and results, subject to the existing 64 MiB stdout capture limit.

Failed JSON results may retain partial output: Codex preserves a readable
final-message file or observed assistant text, including intermediate commentary;
with `--schema`, retained Codex JSON may also be decoded as `structured_output`.
A traced Claude run with no terminal result event preserves the latest complete
root-session assistant message with nonempty text. Valid terminal results remain
authoritative; malformed terminal events fail without substituting assistant text.
Availability depends on the failure path, provider and wrapper. Neither partial
text nor a locally valid partial answer is a final answer or successful execution.
Retained text does not change the failure status. See [live progress](traces.md#live-progress)
for parsing details.

JSON mode prints one document for a successful run or any error after argument
parsing. Clap syntax/help/version output follows ordinary CLI conventions;
argument syntax errors go to stderr with exit code 2.

With `--result-file PATH`, Due writes the exact JSON document that JSON stdout
would carry, including the final newline. This also applies to dry runs and
errors after reservation. A reservation failure is an `invalid_input` intake
rejection and exits 2 using the selected output format. If the final file
cannot be published, Due reports the failure on stderr before writing stdout
and exits 1. The result keeps the run's own status and error. See
[recovering a result](index.md#recovering-a-result).

If you supply a valid `--correlation-id TEXT`, the JSON result includes
`correlation_id`, even on intake rejection. Due also includes the label in the
trace start when tracing is initialized. The label stays with Due.

```json
{
  "schema_version": 1,
  "provider": "codex",
  "status": "succeeded",
  "text": "The final answer",
  "provenance": {
    "requested": {"model": null, "effort": null},
    "reported": {"models": [], "effort": null, "truncated": false},
    "configured": {"model": "gpt-6.2-astra", "effort": "high", "source": "codex_turn_context"},
    "cli": {"version": "0.172.0", "source": "codex_version"}
  },
  "structured_output": null,
  "structured_output_present": false,
  "answer_schema_validation": "not_requested",
  "session_id": "native-thread-id",
  "cleanup": {
    "state": "clean",
    "tracked": 2,
    "tracking_truncated": false,
    "leftovers": [],
    "leftovers_truncated": false
  },
  "usage": null,
  "cost_usd": null,
  "duration_ms": 1250,
  "error": null
}
```

`due schema result` exports the result JSON Schema; `due schema trace` exports
the JSONL record schema. All exports are embedded, offline, and match the installed
CLI version. `schema_version` versions each data contract.

Additive result fields may appear within v1. Consumers should ignore unfamiliar
fields and validate against the producing binary's exported schema. Older strict
schemas can still reject newer fields through `additionalProperties`. Current
results always emit `provenance`, including `provenance.configured` and
`provenance.cli`. The exported v1 schema makes those fields optional so older
saved records remain valid.

`provenance.cli` records the provider CLI's `version` and `source`. Both are
null when no usable version is available. Versions are at most 64 bytes of
printable ASCII.

| `source` | Where the version comes from |
|---|---|
| `claude_init` | Claude's latest root `system` `init` record for the turn, from `claude_code_version`. An init without a usable version clears the fields. |
| `codex_version` | One-shot Codex uses the resolved executable's `--version` output. On a cache miss, Due probes before launching the turn in the same working directory and environment. Dry runs skip the probe. A failed probe or a failure to launch the turn leaves the version unknown. |
| `codex_user_agent` | Resident Codex reads the CLI version from the app server's `initialize` response user agent and uses it for that worker's turns. |

Due caches a probed version per executable identity within one Due process,
and retries after a failed probe. The
probe process has a limit of five seconds, or one quarter of the run timeout
if that is shorter. The limit starts after the wait for the process-wide
start lock. Probe time counts toward `duration_ms`.

`provenance.requested` records merged common `model` and `effort` values, including
plans and resolved failures. Omitted values stay null; rejected intake uses
`requested: null`. `reported.models` contains unique IDs from Claude assistant
message metadata observed during the turn, including streaming message starts
and child messages. The reserved `<synthetic>` placeholder, requested aliases,
assistant prose, configuration/init metadata and accounting such as `modelUsage`
do not establish a reported model for the turn. Codex's pinned turn surfaces
supply no actual model report, so its list stays empty; see `configured`
below. Actual effort is unknown for both providers and remains null. The list is capped at 16 IDs of 256 UTF-8
bytes each; `truncated` marks omitted IDs at either bound. Empty means unknown,
and multiple IDs do not select one effective model. Resident turn results use the
same field; observations survive failures and reset each turn.

`provenance.configured` is `{"model", "effort", "source"}`: the model and
effort the provider recorded as its configuration for the turn. It answers which
model ran when the caller omitted `--model`, and stays apart from `reported`
because a configuration record is not per-message evidence. `source` names the
record:

| `source` | Where the values come from |
|---|---|
| `codex_turn_context` | A persisted one-shot Codex run whose turn Due saw start: the first `turn_context` record after the point where the run began in its rollout. The rollout is found by thread ID under the child's `CODEX_HOME` (or `~/.codex`), including archived, compressed and post-`thread/revert` rollouts. A fresh run begins at the start of its rollout; a resumed run begins where the rollout ended before launch. |
| `codex_thread` | A resident Codex session: `model` and `reasoningEffort` from the `thread/start`, `thread/resume` or `thread/fork` response. Once Codex accepts a `turn/start` carrying the effort Due sends, that effort is the configured effort for that turn and later ones. |
| `claude_init` | Claude, one-shot and resident: `model` from the root `system` `init` record. Claude names no effort there, so `effort` is null. |

The object is always present. All three members are null when no usable
record was available, for example:

- an ephemeral Codex run, or a run whose rollout cannot be found or read;
- a resumed Codex run whose rollout cannot be found before launch;
- a Codex run that stopped before its turn started, such as a resume refused
  by another writer, even if another client wrote a record meanwhile;
- a rollout lookup that takes longer than two seconds;
- a first `turn_context` longer than 1 MiB, which Due does not read;
- a Claude run that emitted no `init`.

A value that is blank, holds control characters or exceeds 256 UTF-8 bytes is
null. When the first `turn_context` after the run began names neither value,
`configured` is `{"model": null, "effort": null, "source": null}`; Due does not
use a later or earlier record.

Resident turns without a record of their own keep the session's latest
configuration until a root `init` names another native session. Failed and
cancelled resident turns keep it too. A one-shot Codex turn that fails, times
out or is cancelled keeps its configuration only when Due observed the turn's
events and its session ID: always with `--trace`, where Due reads native events
as they arrive. Without tracing, a provider failure keeps it from the captured
output, but timeout and cancellation discard that output, so `configured` is
null.

`status` is `succeeded`, `failed`, `timed_out`, `cancelled`, or `planned`. Dry runs
add `invocation` with `binary`, `cwd`, `args`, and `stdin_bytes`. Errors contain
`kind`, `message`, and nullable `provider_exit_code`. Runtime failures retain
available session, cost, and partial-text data; availability depends on what the
provider and wrapper returned. Request intake failures have `provider: null`;
results after provider resolution identify `claude` or `codex`.

After a resume check, `resume_check.outcome` is `clear`, `refused`, `not_found`,
`unavailable`, or `skipped`. Refusals include the session's `reason`, `state`,
and `holder` kind when known. `unavailable` includes `detail` explaining why
the check failed. The default `enforce` policy allows `not_found` and
`unavailable`. With `require`, both outcomes block the run and return
`resume_unverified`. Dry runs apply the same policy and report the same outcomes.

Error kinds are `invalid_input`, `authentication`, `max_turns`, `max_budget`,
`configuration`, `session_not_found`, `session_busy`, `resume_unverified`, `worker_depth_limit`,
`unsupported`, `provider`, `protocol`, `io`, `timeout`, `cancelled`, and
`not_found`. Typed wrapper failures and verified
native error codes supply most of these categories; unrecognized native failures
remain `provider`. `authentication` is the exception: for Claude, Due and the
wrapper recognize a credential failure by matching known phrases in the
provider's output, such as `Not logged in · Please run /login` or a message that
starts with `login expired`. A rate limit or quota failure recognized the same
way is reported as `provider`. These phrase lists follow the provider versions
in use. `unsupported` covers a reported
unsupported CLI version. Provider error categories still exit 1; callers can
inspect `error.kind` for recovery decisions without parsing prose. Partial
metadata is retained whenever the wrapper makes it available; some classified
buffered Claude errors expose only session and cost.

Usage fields are nullable native counters: `input_tokens`, `cached_input_tokens`,
`cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`, and
`total_tokens`. Cache inclusion in input counts differs between providers; Due
preserves the numbers and does not invent totals or dollar estimates. Codex cost
is always null. `duration_ms` is Due's elapsed time, including input/setup/cleanup
for ordinary runs. With `--editor`, measurement starts after prompt editing.

| Exit code | Meaning |
| --- | --- |
| `0` | Successful turn or dry run |
| `1` | Provider, protocol, or I/O failure, including failure to write stdout or the final result file. |
| `2` | Invalid invocation, input, or conflicting options. Includes a result-file reservation failure, a missing editor terminal, an editor failure, or empty edited text. |
| `3` | The resume check blocked the run with `session_busy` or `resume_unverified`. |
| `124` | Execution timeout |
| `127` | Provider executable not found |
| `130` | Cancelled by Ctrl-C during provider execution or by Unix SIGTERM/SIGHUP during editing or provider execution |

A `due run` refusal means the session check blocked resume before the provider
started. See [resuming sessions](index.md#resuming-sessions) for the actions by reason.

## Process cleanup

A one-shot result includes `cleanup` when Due started a provider. Its `state`
is `clean` when no tracked survivor was seen, `leftovers` when one or more were
observed or suspected, or `unavailable` when process listing failed, timed out,
or is unsupported. Final observation can find new survivors and adds at most
two seconds after the provider wrapper returns. The report leaves the run's
status and exit code unchanged.

`tracked` counts distinct observed process identities, up to 4096.
`tracking_truncated` shows that the tracking or listing limit was reached.
`leftovers` contains up to 32 entries with `pid`, `pgid`, `name`, and
`verified`. Verified entries carry the kernel's short process name without
arguments. If a tracked PID still exists and its start time cannot be read, the
entry has `verified: false`, `name: null`, and its last observed `pgid`.
`leftovers_truncated` means more candidates were found. A process that starts
and detaches between samples can escape observation.
