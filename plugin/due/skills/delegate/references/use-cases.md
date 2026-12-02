---
description: Read when choosing between fresh, resumed and resident sessions or coordinating independent assignments.
---

# Use cases and patterns

Due gives a caller a separate Claude Code or Codex session with its own context,
working on an assignment the caller wrote and returning a result the caller
checks. That is useful with only one provider installed: a fresh session of the
same provider has none of the caller's conversation, so it can work on a narrow
brief, carry a large context the caller does not want to hold, or review work it
did not write. Using the other provider as well is an option for a second
opinion, not a requirement.

The patterns below apply to any kind of work the provider can do with the tools
and permissions it already has. Coding, document drafting, research and data
handling are examples, not separate modes. This guide chooses a pattern and
points to the guide that holds the mechanics; it does not repeat them.

## When something else is simpler

- **Do it directly** when the task is small, depends on what you already know
  from this conversation, or would take longer to brief than to do.
- **Use the provider's interactive CLI** (`claude` or `codex`) when a person
  wants to steer turn by turn, answer prompts as they come, or explore without a
  defined deliverable or stopping point.
- **Use Due** when the work can be written as a self-contained assignment with a
  deliverable and a stopping condition, and the caller (agent, script or person)
  will judge the result from artifacts rather than from the worker's report.

## Patterns

| Pattern | Typical shape | Start with |
| --- | --- | --- |
| Bounded delegation | One assignment, one answer or change | MCP `run` or CLI `due run`; `delegate/references/run.md` |
| Context-heavy specialist | Several turns building on what the worker already read | `due run --resume ID`, or a resident session; `delegate/references/run.md`, `delegate/references/resident.md`, `setup/references/rpc.md` (RPC builds) |
| Independent assignments | Several unrelated tasks at once | Concurrent MCP `run` calls, resident workers with `spawn`, or separate `due run` processes |
| Structured extraction or transformation | Output another step consumes | `due run --schema FILE --output json`; `delegate/references/contracts.md` |
| Embedding in a caller | A program or pipeline uses Due as a step | `--output json` and exit codes, profiles, or `due rpc`; `delegate/references/contracts.md`, `configure/references/requests.md`, `setup/references/rpc.md` (RPC builds) |

Use `due skills list --all` to see the files included in this build. Reduced builds support one-shot assignments and saved-context
follow-ups with `due run` and `--resume`; live resident supervision requires a
build that includes `mcp` or `rpc`.

### Choose a session lifecycle

| Surface | Fresh | Live reuse | Saved resume | Saved fork |
| --- | --- | --- | --- | --- |
| Due MCP | `run` or `spawn` | `follow_up` on a resident session | `run` with `resume` | Unavailable |
| `due run` | Run without `--resume` | Unavailable | `--resume NATIVE_ID` | Unavailable |
| `due rpc` | `session.open` without `resume` | Start another turn on the open session | `session.open` with `resume: NATIVE_ID` | Unavailable |
| Rust `due_core::Engine` (resident feature) | `spawn` | `follow_up(SessionRef, ...)` | `follow_up(SavedSession, ...)` | `fork(SavedSession, ...)` |

Fresh starts a new conversation. Live reuse keeps the open native process and
its context. Saved resume opens another process on the same persisted native
history. Saved fork starts a new native history from an existing one, with a
new Due handle and native ID.

For saved operations, use the same provider and intended workspace, and keep the
source idle with persisted history. An ephemeral worker can take live follow-ups
where supported. It has no saved history to resume or fork. Use the native
session or thread ID for CLI and RPC resume. A Due handle is scoped to
the owner that created it.

The Rust fork adapter supports Claude and Codex. The installed provider must
accept the fork for the requested history. Due reports native rejection as a
failed run with the provider diagnostic and requires a distinct native ID before
offering a saved descriptor for the branch. A fork carries conversation context.
Workspace files are shared when both workers use the same workspace.

### Bounded delegation

Write the workspace, inputs, deliverable, allowed changes and stopping point
into one prompt, run it, then inspect the exit status, `status` and the real
artifacts. Examples: fix one failing test; summarize a folder of meeting notes
into a decision log; draft a changelog from the commits on a branch.

### Context-heavy specialist

Have one worker read a large body of material once, then ask it follow-ups.
`due run --resume ID` continues the saved native session from a previous
result in a separate process; it needs the same provider, persisted history
(not ephemeral) and the intended workspace. Use a resident session through
`due rpc` or `due mcp` when you also need live items, permission replies or
interruption of an active turn. Examples: a worker that has read a codebase's
storage layer answering a series of design questions; a worker that has read a
contract set answering clause-by-clause queries.

Resuming requires the explicit native session ID from a result. Due keeps no
session registry and has no way to attach to another process's live session;
named sessions and live attachment are experimental and not part of this build.

### Check a result

A regression test can succeed even if it never exercises the change. With the
new test present, reverting the implementation in a disposable copy should make
that test fail. Run it with the change applied to confirm that it passes.

A worker checking a plan can propose a wider task than the one requested.
Compare its findings with the original scope before acting on them. For a CLI
review run captured with `--trace-file`, use
`due trace summarize FILE --output json` to check what the reviewer actually
did. The `activities.by_kind` counts show recorded commands and tool calls.
Check the trace's coverage and the actual test results before accepting a claim.

### Independent assignments

Send concurrent MCP `run` calls for independent turns. If a worker will need
follow-ups, use `spawn` and keep its run and session references. With the CLI,
start one `due run` per assignment and collect each result and exit status
separately. Due has no scheduler, worker pool or queue: the caller and the OS
own concurrency, rate limits and retries. Due does not isolate concurrent
workers from each other. Give writing workers separate workspaces (for example
separate checkouts or output directories) and keep shared inputs read-only.
`due rpc` holds one session per process, so concurrent RPC workers use
separate processes.

```sh
mkdir -p results
for task in tasks/*.txt; do
  name=$(basename "$task" .txt)
  ( status=0
    due run --request worker.json --stdin --output json \
      < "$task" > "results/$name.json" || status=$?
    printf '%s\n' "$status" > "results/$name.exit" ) &
done
wait
```

Examples: triage ten unrelated issues read-only; convert several independent
data files, each into its own output path.

### Structured extraction or transformation

Ask for an answer that matches a JSON Schema the caller owns, then validate
`structured_output` yourself before anything depends on it. Due passes the
schema to the provider and does not validate, repair or retry. Examples:
extract fields from invoices into records; classify log excerpts; turn
free-form findings into a typed review verdict. Read `delegate/references/contracts.md`.

### Embedding in a caller

A shell script, CI job or program can call `due run --output json` and branch
on the exit code and `status`, keeping each result even when a run fails.
Versioned JSON profiles carry provider and native settings between calls
(`configure/references/requests.md`). A program that needs to hold a session and react
to streamed items can speak the stdio JSON-RPC protocol directly. See
`setup/references/rpc.md` (RPC builds). Observe progress with traces (`delegate/references/observe.md`).

## What stays with the caller

Due adds no authorization, sandbox, scheduler, central session broker or retry policy. Provider
authentication and permissions apply as configured. The caller writes the
scope, chooses the provider, decides concurrency, verifies effects and decides
whether to follow up. Preserve results, stderr and partial edits from failed or
cancelled runs before acting on them.

For a suggested workflow for an order with several pieces, see `work-loop/SKILL.md`.
