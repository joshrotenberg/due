# Process lifecycle

This page specifies how Due starts, bounds, stops and cleans up the provider
process of a [one-shot run](run.md), and how a resume is checked first.
[Resident workers](workers.md#process-lifecycle) reuse the start and stop
rules and add their own shutdown.

Signal names are those of Unix. On other platforms the implementation MUST
provide the closest equivalent it has and MAY omit process-group handling.

## Start

The provider is started as a direct child of Due with these properties:

| Property | Requirement |
| --- | --- |
| Arguments | As in [provider invocation](run.md#provider-invocation). No shell is involved. |
| Working directory | The resolved working directory. Relative executable paths are resolved before this change. |
| Environment | As in [environment policy](access.md#environment-policy). |
| Standard streams | Three pipes owned by Due. The provider never inherits Due's terminal. |
| Process group | A new group whose ID equals the provider's process ID. |
| Parent death | On Linux, the kernel is asked to send SIGKILL to the provider when Due dies. |

After the provider exists, Due writes the complete prompt to its standard
input and closes that pipe. A traced run then emits `process_started` with
the process ID and process group ID.

The implementation MUST NOT let another child process hold a provider's pipes
open. A provider whose input pipe leaked would not see the end of its prompt,
and one whose output pipe leaked would not look finished.

Current behavior (non-normative): within one Due process, providers are
started one at a time, and on macOS inherited descriptors are marked
close-on-exec in the child before it executes. A run cancelled while it waits
for its turn to start reports `cancelled` and starts nothing. Short helper
processes started elsewhere in Due can still inherit a pipe until they exit.

Current behavior (non-normative): the Linux parent-death request is tied to
the thread that started the provider. The implementation keeps that thread
alive for the life of the worker and re-checks its parent immediately after
making the request, so a parent that died in between is not missed.

## Deadline

- There is no default deadline.
- `timeout` is an absolute limit measured from the moment the provider is
  started. Reading the prompt and editing it happen before that moment.
- Provider activity MUST NOT reset or extend the deadline. Due has no idle
  watchdog.
- When the deadline passes, Due runs the [stop sequence](#stop-sequence). The
  result has status `timed_out`, error kind `timeout` and exit code 124.
- The stop sequence can extend the run past the deadline by its grace period.

## Signals

| Signal to Due | Phase | Behavior |
| --- | --- | --- |
| SIGINT, SIGTERM, SIGHUP | Before handlers are installed | Default disposition. Due is terminated by the signal. |
| SIGINT, SIGQUIT | Prompt editor running | Ignored by Due. The editor, as the terminal's foreground group, receives terminal-generated signals. |
| SIGTERM, SIGHUP | Prompt editor running | The editor is stopped as described in [editor](run.md#editor). Status `cancelled`, exit 130. |
| SIGINT, SIGTERM, SIGHUP | Provider running | Cancellation: the stop sequence runs, then status `cancelled`, error kind `cancelled`, exit 130. |
| SIGINT, SIGTERM, SIGHUP | After an edited prompt, before the provider starts | Status `cancelled`, exit 130. No provider is started. |
| Any other signal | Any | Default disposition. No cleanup is performed. |

Handlers for cancellation MUST be installed before the provider is started.
If they cannot be installed, the run fails with kind `io` and no provider is
started. Without `--editor`, handlers are installed after the prompt has been
read.

Because the provider is in its own process group, a terminal interrupt does
not reach it directly. Due is responsible for relaying it.

On platforms without these signals, the console interrupt event is treated as
SIGINT.

A traced run emits `cancel_requested` when cancellation is observed.

## Stop sequence

The stop sequence applies to a provider process that exists. It runs on
cancellation, on a deadline, when a captured stream exceeds its limit, and
when reading provider output fails.

| Step | Action |
| --- | --- |
| 1 | Send SIGINT to the provider's process group. |
| 2 | Wait a bounded grace period. Keep reading and discarding both output pipes. Do not reap the provider yet, so its group ID cannot be reused. |
| 3 | Send SIGKILL to the provider's process group. |
| 4 | Kill the provider process if it is still running, then reap it. |
| 5 | Take the final process listing and return the result. Due MUST NOT report the final status before step 4 completes. |

SIGINT is used so the provider can stop tool processes it placed in other
process groups. Changes already made to files remain.

A run that is cancelled before a provider process exists has nothing to
stop. It returns `cancelled` at once, with no grace period.

The stop reason is fixed when the sequence starts. A provider that exits
successfully during the grace period does not turn a cancellation or a
deadline into a success.

### Compatibility notes: stop timing

Non-normative. The grace period is 2 seconds for both providers. The present
implementation sleeps for the whole period before step 3 even when the
provider exits sooner, so stopping a running provider takes at least that
long. The repository's tests check that the provider receives SIGINT and
that the processes are gone. They do not measure the duration.

## Cleanup guarantees

| Event | Provider process | Other members of its process group | Descendants in other groups |
| --- | --- | --- | --- |
| Provider exits on its own | Reaped | Not signalled | Not signalled |
| Cancellation, deadline, stream limit | Stopped and reaped by the stop sequence | SIGINT, then SIGKILL | Only what the provider stops when it handles SIGINT |
| Due killed by an unhandled signal, Linux | SIGKILL from the kernel | Not signalled | Not signalled |
| Due killed by an unhandled signal, other platforms | Keeps running | Not signalled | Not signalled |

Limits the implementation MUST NOT hide:

- Processes that leave the provider's process group can outlive the run on
  every platform.
- On platforms without a parent-death signal, a hard kill of Due leaves the
  provider running.
- A traced run records the provider's `pid` and `pgid` and reports observed
  leftovers after settlement.
- Temporary files created for the run are removed on normal return. A hard
  kill of Due can leave them behind.

On Linux and macOS, one-shot runs sample the process table from provider spawn
through settlement. Due reads the provider's identity at spawn. A sample tracks
processes whose parent chain reaches the provider or another tracked identity,
or that share the provider's process group or its own session. The session
inherited from Due is shared with unrelated processes, so it provides no
evidence of ownership. Tracking uses both PID and kernel start time.

The sampler requests a listing every 500 ms, when cancellation or the deadline
fires, and when it observes provider exit. It requests the stop sample before
the wrapper sends SIGINT. Listing runs independently of provider I/O and
signaling. After the wrapper returns, a final listing applies the same discovery
rules and checks for survivors. The provider itself is excluded from the report.
A Linux zombie leader with other live threads still counts as alive. A tracked
PID that still exists with unreadable metadata is reported as unverified.

Due waits at most two seconds after the wrapper returns for process observation
to settle. A timeout or listing failure yields `unavailable` and leaves the
run outcome unchanged. A process that starts and detaches between samples can
escape observation.

Due MUST NOT signal processes based on these observations. See
[result fields](results.md#process-cleanup) for the reporting limits. Resident
workers and MCP `release` are outside this reporting scope.

## Captured output limits

Everything Due captures from a provider is bounded. Exceeding a bound MUST
fail the run. It MUST NOT return a shortened answer as success.

| Item | On excess |
| --- | --- |
| Provider stdout, cumulative | Stop sequence, error kind `protocol`. |
| Provider stderr, cumulative | Stop sequence, error kind `protocol`. |
| Codex final-message file | Error kind `protocol`. |
| Diagnostic and error text | Truncated, ending in ` [truncated]`. |

The Codex final-message file MUST be a regular file. On Unix it is opened
without following a symbolic link and without blocking.

### Compatibility notes: capture budgets

Non-normative. Current bounds: 64 MiB for each of stdout and stderr, 4 MiB
for the Codex final-message file, and 16 KiB of UTF-8 for diagnostic and
error text.

## Resume

`resume` continues a provider's saved conversation with a new prompt.

- The ID is provider-specific: a Claude Code session ID or a Codex thread ID.
  It is the `session_id` of an earlier result.
- Due keeps no session database and has no "latest" selection.
- A resume conflicts with `ephemeral`. A session created by an ephemeral run
  can report an ID that cannot be resumed.
- `cwd` sets the provider's working directory. It does not relocate a saved
  session.

A caller MUST use `error.kind` and `resume_check` to distinguish resume
failures that share an exit code.

| What happened | Provider started | Result |
| --- | --- | --- |
| The [resume check](#resume-check) refused the session | No | Kind `session_busy`, exit 3, `resume_check.outcome: "refused"`. |
| Required verification could not establish that the session was clear | No | Kind `resume_unverified`, exit 3, with `resume_check.outcome` of `not_found` or `unavailable`. |
| The session belongs to the other provider | No | Kind `invalid_input`, exit 2. The result has no `resume_check`, although local state was inspected. |
| The provider ran but did not continue the requested Codex thread | Yes | Kind `protocol`, exit 1. The turn may have completed in another thread. The answer text, usage and the observed thread ID are kept. |
| The provider ran and reported its own failure | Yes | The provider's failure. For Codex it takes precedence over the identity check, which is then not applied. |

For Codex, the thread ID that the provider reports at the start of the run
MUST equal the requested ID, compared without regard to ASCII case. A
different ID, a missing ID, or an ID carried only by other events fails an
otherwise successful run with kind `protocol`. For Claude, Due does not
compare the resumed session ID with the requested one.

Exit 3 establishes that no provider was started. It does not establish that
nothing was written: a requested trace file already exists.

### Resume check

Before starting the provider for a resume, and before reporting a dry-run
plan, Due inspects local state to see whether the session is in use. The
check protects against Claude Code silently forking a session that another
process holds. The CLI policy defaults to `enforce`. `require` runs the same
check and MUST proceed only on `clear`. `--resume-check skip` and
`--no-resume-check` both bypass the check.

| Step | Condition | Outcome |
| --- | --- | --- |
| 1 | The check is skipped. | `skipped`. The run proceeds. |
| 2 | No local session file was found with exactly this ID, or files of both providers have it. An ID shaped like a UUID is compared without regard to ASCII case. | `not_found`. With `enforce` the run proceeds. With `require` it fails with `resume_unverified` and exit 3 before launching the provider or reporting a plan. |
| 3 | The matching file belongs to the other provider. | The run fails with kind `invalid_input`, and no `resume_check` is reported. |
| 4 | The session's [status](sessions.md#status) cannot be established, for example because process inspection is denied. | `unavailable` with `detail`. With `enforce` the run proceeds. With `require` it fails with `resume_unverified` and exit 3 before launching the provider or reporting a plan. |
| 5 | The session accepts a headless driver. | `clear`. The run proceeds. |
| 6 | Anything else. | `refused`. The run fails with kind `session_busy`, exit code 3. No provider is started. |

Prefixes are not accepted here. The status in step 4 MUST be computed with
strict probes: a probe that cannot run is an error, not "nobody holds it".

`not_found` is weaker than it sounds. Session file enumeration skips
directories and entries it cannot read, so an unreadable session directory
looks empty and yields `not_found` in step 2, before the strict probes of
step 4 are reached. `not_found` means no unique match was seen. A caller
that needs positive verification can use `require`, which blocks the run
on this outcome.

The refusal `reason` is derived from the status:

| Status | Reason |
| --- | --- |
| Accepts the TUI driver (an idle pilot) | `open-elsewhere` |
| Refusal `turn-open` while the state is not `working` or the turn is not open (a headless holder between turns) | `open-elsewhere` |
| Any other refusal | That refusal: `turn-open`, `not-at-prompt`, `taken`, `exited` or `open-elsewhere` |

The outcome is reported in the result:

| `resume_check` key | Present for | Content |
| --- | --- | --- |
| `outcome` | Always | `clear`, `refused`, `not_found`, `unavailable` or `skipped` |
| `reason` | `refused` | The refusal reason. |
| `state` | `refused` | The session [state](sessions.md#state). |
| `holder` | `refused`, when known | The [holder kind](sessions.md#holders). |
| `detail` | `unavailable` | Why the check could not run. |

The check and the provider start are not atomic. Another process can take the
session between them.

Recommended caller actions (non-normative):

| Reason | Action |
| --- | --- |
| `turn-open` | Wait for the turn, for example with `due session wait ID`, then retry. |
| `open-elsewhere` with holder `server` | Retry after about a minute. A Codex app-server without a client keeps the lock briefly. |
| Other reasons | Close the session in the client that holds it, or continue it there. |

A retry that traces to a file needs a new `--trace-file` path, because the
refused run already created the file.
