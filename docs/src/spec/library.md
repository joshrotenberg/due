# Library operations

The core target is defined as a set of operations a program can call, not
only as a command line. `due run` and the MCP `run` tool are thin callers of
these operations. A reimplementation MAY offer them in any language and with
any concurrency model, as long as the observable behavior below holds.

This page uses five operation names. They are roles, not required function
names.

## Operations

| Operation | Input | Output | Starts a provider |
| --- | --- | --- | --- |
| Plan | A resolved request and a prompt | A result with status `planned` and the invocation, or a failed result | No |
| Execute | A resolved request, a prompt, an optional observer, a cancellation signal | Exactly one result | Yes, at most one |
| Observe | Callbacks registered with execute | Progress notifications while execute runs | No |
| Cancel | The cancellation signal given to execute | Execute returns a `cancelled` result after the provider has stopped | No |
| Settle | Nothing. It is the guarantee attached to execute's return | The provider process has been stopped and reaped | No |

A resolved request has the execution fields of the
[request model](run.md#request-model): provider, model, effort, access,
network, pass-through names, working directory, deadline, answer schema,
resume ID, resume check mode, ephemeral, executable and native arguments.
Reading request files, merging flags, reading a prompt from stdin or an
editor, output formatting and trace sinks belong to the command line, not to
these operations.

## Plan

Plan is execute with the dry-run field set. It runs stages 3, 5, 6 and 7 of
[validation](run.md#validation), without the worker depth check and without
requiring the executable to exist, and returns the invocation it would use.
It MUST NOT start a provider. It can create a temporary copy of the answer
schema and, for Codex, a temporary directory, both removed before it
returns. It runs the [resume check](lifecycle.md#resume-check), which can
probe processes.

## Execute

- Execute never fails as an operation. Every outcome, including rejected
  input and a provider that cannot be started, is a
  [result](results.md#result-envelope).
- It validates its input itself. A caller that skipped the command line gets
  the same checks, in stages 3, 5, 6 and 7 of validation.
- It starts at most one provider process and never retries.
- It reads the environment of the process it runs in to build the worker's
  environment and to learn the worker depth.
- It fills every result field it can know. It leaves three to the caller:

| Field | Left by execute | Filled by |
| --- | --- | --- |
| `duration_ms` | 0 | The command line and the MCP `run` tool, which measure around the call |
| `run_id`, `trace` | Absent | The command line, when tracing is on |
| `provenance.requested.model` for a model over 1 MiB | Null | The command line reports the model as given |

Messages in results name command-line options such as `--cwd` even when the
caller set a field. A caller that shows them to its own users can reword
them, as the MCP tool does.

## Observe

An observer receives notifications while execute runs. Supplying one selects
the provider's streaming output. Without one, execute reads the provider's
output in one piece at the end. The two modes MUST produce the same result
for the same provider behavior, with the exceptions the
[results](results.md) page states for partial data.

| Notification | Carries |
| --- | --- |
| Environment resolved | The [environment report](access.md#environment-report), before launch |
| Settings files considered | The Claude [deny rule](access.md#claude-deny-rules) sources, before launch |
| Network enabled | Nothing |
| Process started | Process ID and process group ID |
| Session observed | The native ID |
| Phase | One of the turn and stream phases in [traces](traces.md#events) |
| Assistant message | Its size, and its text when detail is on |
| Activity started, detail, completed | Kind, optional ID, tool name, status, and a label when detail is on |

The first three are delivered in both modes. The rest need streaming. An
observer opts in to labels and text separately. Notifications are delivered
in order, from the task that runs execute. An observer MUST NOT block, since
it would delay reading the provider's output.

The command line's [traces](traces.md) are one observer. Trace records, the
bounded queue and loss accounting belong to that observer, not to the
operations.

## Cancel

Cancellation is cooperative. The caller gives execute a signal and later
triggers it.

| When the signal fires | Effect |
| --- | --- |
| Before a provider process exists | Execute returns `cancelled`. No provider is started. |
| While the provider runs | The [stop sequence](lifecycle.md#stop-sequence) runs. Execute returns `cancelled` only after the provider has been reaped. |
| After the provider has exited | No effect. The provider's own outcome is returned. |

A deadline behaves like a cancellation that execute triggers itself, and
returns `timed_out`.

## Settle

When execute returns, the provider process it started has exited and has
been reaped, and the temporary files of the run have been removed. This
holds for success, failure, cancellation and deadline alike. It does not
cover processes that left the provider's process group. See
[cleanup guarantees](lifecycle.md#cleanup-guarantees).

## Abandoning an operation

Abandoning is different from cancelling. A caller abandons execute when it
stops waiting for it without triggering the cancellation signal: it drops
the pending call, its task is torn down, or its own deadline unwinds it.

| | Cancel | Abandon |
| --- | --- | --- |
| Who owns the provider process afterwards | Execute, until it returns | Nobody waits for it. The implementation still MUST stop it. |
| How the provider is stopped | SIGINT to its process group, a grace period, then SIGKILL | SIGKILL to its process group at once, with no grace period |
| Can the provider stop tools it placed in other process groups | Yes, during the grace period | No |
| Is a result produced | Yes, `cancelled`, with partial data | No |
| Is the provider reaped before the caller continues | Yes | Not guaranteed. It is reaped in the background. |
| Are temporary files removed | Yes | Best effort |

Requirements:

- An abandoned execute MUST NOT leave its provider process running.
- A caller that wants the provider's own cleanup, a result, or confirmation
  that the process is gone MUST cancel and wait, not abandon.
- If the whole calling process is killed, neither path runs. See
  [cleanup guarantees](lifecycle.md#cleanup-guarantees) for what the
  operating system does then.

## Resident operations

The optional [resident worker](workers.md) target has its own operations:
spawn, follow up, inspect, wait, interrupt, respond, release and shutdown.
Their ownership rule is the opposite of a one-shot execute:

| Caller action | Effect |
| --- | --- |
| Abandons a wait | Nothing. The runs keep going. A wait only observes. |
| Abandons a respond after the response was submitted | The owner still delivers it and records the outcome. The caller MUST NOT assume it failed, and MUST NOT retry. |
| Abandons an interrupt, a release or a shutdown after it was accepted | The owner finishes it. |
| Discards the owner without calling shutdown | The owner requests cleanup of every worker on a best-effort basis and confirms nothing. |

Only an explicit shutdown or session release reports whether providers have
stopped.

## Host requirements

Current behavior (non-normative): on Linux the parent-death request is tied
to the thread that started the provider, so a caller needs to start workers
from a thread that lives as long as they do. Path resolution, the `PATH`
search and reading the schema file are done synchronously inside the
operation.
