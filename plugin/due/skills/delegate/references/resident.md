---
description: Read when starting resident workers, waiting for results, replying to interactions or releasing a session.
---

# Run and release concurrent workers

`spawn` defaults to `access: read`. Use `edit` to also allow edits in the
working directory. Both modes filter secret-looking server variables. Use
`inherit` for provider default permissions and the inherited server
environment, with calling-session markers and host integration variables
removed. A named profile supplies its own access, defaulting to `read`.

For independent resident assignments, call `spawn` for each before waiting.
Pass `provider` and `prompt`, or `profile` and `prompt` on a server with named
profiles. After admission, each call returns run and session references scoped
to the connection, along with `access`, `env`, Claude `deny_files` and the
`native_policy` Due requested. Use `inspect` for Codex `reported_policy` after
the thread opens. Under `read` and `edit`, the run fails if Codex reports a broader policy or omits either field.
A session accepts one active run at a time and keeps its access for each
`follow_up`.

Profiles using `read` or `edit` reject all resident native policy arguments.
Set `access: inherit` to keep native arguments in a profile. As with one-shot
runs, `read` and `edit` require readable, well-formed Claude settings. `spawn`
returns `invalid_input` for an unreadable or malformed file. Due automatically
denies Claude tool permission requests and records those denials. With
`inherit`, Claude uses native settings for memory, background tasks, MCP
servers and plugins.

The Codex app server cannot ignore user configuration or exec rules. With
`inherit`, resident Codex loads both, and configured MCP servers, plugins,
hooks and notify commands can run. For `read` and `edit`, Due turns off
plugins, apps and hooks, and turns off each MCP server that Codex lists for
the worker's directory. Notify commands and exec rules still apply, and a
matching allow rule can run a command outside the sandbox. Due sends the
sandbox and approval policy as thread parameters and fails the run before
starting a turn if Codex reports a broader policy.

Observe several runs in one call, for example with
`{"runs":["<first run>","<second run>"],"any":true,"timeout_ms":1000}`. Remove
finished runs from the next `any` wait. Check pending interactions with `inspect`
and respond only within your authority. The caller verifies each result against
the work. The connection allows at most 14
positive-duration waits and 15 calls total across those waits, `interrupt`, and
`release_session`. Extra calls return `busy` so a control awaiting settlement
doesn't use the last slot needed by `respond`. Use `timeout_ms: 0` to poll, or
retry a control rejected as `busy` after an admitted call settles.

A `wait` timeout only ends the observation. Use `timeout_ms` on `spawn` or
`follow_up` to set an execution deadline for that assignment. If a run is
waiting for approval, inspect the request before answering. Call `respond` with
two fields:

- `interaction`: copy the entire token object from `inspect.interactions[].id`
  or `read_items.items[].interaction` for that pending request.
- `response`: for Claude tool permission under `inherit`, send `{"behavior":"allow"}` or
  `{"behavior":"deny","message":"Outside the assignment."}`. For Codex, use the
  shape expected by the request method. Command approvals commonly accept
  `{"decision":"accept"}`, `{"decision":"decline"}` or `{"decision":"cancel"}`.

A receipt confirms acceptance for delivery. Check subsequent items and the run
result. You can also interrupt the run. If the provider still awaits a response
during an interrupt, answer within your authority. If an interrupt returns
`settlement`, use `inspect` to track the run until it finishes. Check the run's
terminal status even if the interrupt call succeeded. Continue monitoring other
workers while one is waiting for input or settlement.

Use `read_items` with the session and an exclusive `after` cursor to page
through its journal. Use `follow_up` with the idle session and a new prompt to
start another run.

To keep a worker for follow-ups, collect a finished run's result and finish
any waits that include it. Call `release_run` with `{"run":"<run reference>"}`.
Success returns `{"released":true}` and frees a slot in the connection's
retained-run budget. The session reference and journal cursor still work.
An active run returns `busy`. Later lookups and waits still observing a
released run return `unknown_run`.

When done with a worker, wait for it to finish or interrupt it. Collect results
and session items and finish any waits that refer to its runs before calling
`release_session` with `{"session":"<session reference>"}`. Success returns
`{"released":true}` and expires the session and its run references. Other
workers on the connection remain available. When the wrapper confirms an
abnormal provider exit, release still succeeds and includes the diagnostic in
`exit_error`. A settlement error retains the records and capacity reservation.

To end the whole stdio connection, close stdin, keep reading stdout through
EOF, and await the Due process. Disconnect starts cleanup for all workers still
owned by the connection. An unsettled worker does not prevent cleanup of its
siblings.

