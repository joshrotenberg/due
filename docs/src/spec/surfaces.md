# Surfaces

Due exposes its operations through a command line, an MCP server and a
JSON-RPC server. This page maps each surface onto the operations specified
elsewhere and states where the surfaces differ today.

## Operations by surface

| Operation | CLI | MCP tool | RPC method |
| --- | --- | --- | --- |
| [One-shot run](run.md) | `due run` | `run` | none |
| Spawn a [resident worker](workers.md) | none | `spawn` | `session.open` then `turn.start` |
| Follow up | none | `follow_up` | `turn.start` |
| Inspect a run | none | `inspect` | `turn.read` |
| Wait for runs | none | `wait` | `turn.read` with `wait_ms` |
| Interrupt | signal to `due run` | `interrupt` | `turn.interrupt` |
| Respond to an interaction | none | `respond` | `interaction.reply` |
| Read the journal | none | `read_items` | `session.read`, `session.item` notifications |
| Release a run | none | `release_run` | none |
| Release a session | none | `release_session` | `session.close` |
| [Session status](sessions.md) | `due session list`, `show` | `session_list`, `session_show` | none |
| Session history | `due session last` | `session_last` | none |
| Wait on a session | `due session wait` | `session_wait` | none |
| Follow a session | `due session follow` | none | none |
| [Recall](recall.md) search and find | `due recall search`, `find` | `recall_search`, `recall_find` | none |
| Recall list, show, transcript, text | `due recall list`, `show`, `transcript`, `text` | `recall_sessions` with an `action` | none |
| Recall index and doctor | `due recall index`, `doctor` | none | none |
| [Pilot](pilot.md) | `due pilot` | none | none |
| [Plugin](plugin.md) management | `due plugin` | none | none |
| Skills | `due skills` | skill listing and resources | none |
| Contracts | `due schema` | none | none |
| Trace summary | `due trace summarize` | none | none |

## Command line

| Command | Purpose | Specified in |
| --- | --- | --- |
| `due run` | One foreground turn. | [run](run.md) |
| `due session` | Read local sessions. | [sessions](sessions.md) |
| `due recall` | Search and read history. | [recall](recall.md) |
| `due mcp` | Serve MCP on stdio. | this page |
| `due rpc` | Serve JSON-RPC on stdio. | this page |
| `due repl` | Start an external MCP terminal client against `due mcp`. | below |
| `due pilot` | Drive a provider terminal. | [pilot](pilot.md) |
| `due plugin` | Install, remove or inspect the plugin. | [plugin](plugin.md) |
| `due skills` | Print embedded guides. | [plugin](plugin.md#skills) |
| `due schema CONTRACT` | Print a JSON Schema: `request`, `result`, `trace` or `trace-summary`. | [run](run.md), [results](results.md), [traces](traces.md) |
| `due trace summarize` | Summarize a saved trace. | [traces](traces.md#trace-summary) |
| `due build-info` | Report the compiled version, source revision and features. | below |

Conventions for every command:

- Results go to stdout. Diagnostics and progress go to stderr.
- A usage error prints to stderr and exits 2.
- Exit 3 means refused: the requested action was not started, for a reason
  the caller can act on. Files written before the refusal, such as a trace
  file, remain. Exit 124 means a wait or deadline expired, 127 that a required
  executable is missing, 130 that the command was cancelled.
- `NO_COLOR` suppresses color in help and usage errors.
- `due schema` exits 0 when the schema was written and 1 when stdout failed.

`due build-info --output json` prints `{"schema_version":1,"package":{name,
version},"source":{status, revision, tree},"features":[...]}`. The values are
fixed when the executable is built. `status` is `recorded`,
`no_git_metadata`, `git_unavailable`, `not_repository_root` or `git_error`.
`tree` is `clean`, `dirty` or `unknown`.

`due repl` starts the external program `mcp-repl`, chosen by `--mcp-repl`,
then `DUE_MCP_REPL`, then `PATH`, with `due mcp` as its server. `--cwd` and
`--profiles` are passed to the server. A missing or non-executable program
exits 127. Otherwise the program supplies the exit status.

Current behavior (non-normative): `pilot` and `rpc` are optional components
and are not in the default build. `recall`, `mcp` and `repl` are in the
default build. `repl` and `--editor` exist on Unix only. A command that is
not built is an unrecognized subcommand.

## MCP server

`due mcp` serves one MCP connection on stdin and stdout, as newline-delimited
JSON, until stdin closes or Due receives SIGINT, SIGTERM or SIGHUP.

| Option or variable | Meaning |
| --- | --- |
| `--cwd DIR` | The server's working directory. Default: the process directory. |
| `--profiles FILE` | Named-profile mode. See [profiles](#named-profiles). |
| `DUE_MCP_CLAUDE_BINARY`, `DUE_MCP_CODEX_BINARY` | Provider executables. Default: `PATH` lookup. |

The server's working directory is the directory of every resident worker, the
directory used by `session_list` with `here`, and the default and boundary for
`run`.

Guard: when the resolved working directory is at or below `plugins/cache`
under the Claude configuration or the Codex home, `spawn` and `run` MUST
return `invalid_input`. A host that starts the server from a plugin cache
would otherwise run workers there.

The server identifies itself as `due-mcp`. It sends no unsolicited
notifications.

### MCP tools

| Tool | Input | Result |
| --- | --- | --- |
| `run` | `provider`, `prompt`, optional `access`, `model`, `effort`, `cwd`, `timeout_ms`, `resume` | The [result envelope](results.md#result-envelope) plus `timeout_ms`, and `timeout_clamped: true` when the request was capped. The answer text is the text content. |
| `spawn` | `prompt`, `provider` or `profile`, optional `access`, `timeout_ms` | A [run snapshot](workers.md#run-snapshot). |
| `follow_up` | `session`, `prompt`, optional `timeout_ms` | A run snapshot. |
| `inspect` | `run` | A run snapshot. |
| `wait` | `runs`, optional `any`, `timeout_ms` | `{condition_met, runs}`. |
| `interrupt` | `run` | A run snapshot. |
| `respond` | `interaction`, `response` | `{interaction}`. |
| `release_run` | `run` | `{"released":true}`. |
| `release_session` | `session` | `{"released":true}` plus `exit_error` when the provider had exited abnormally. |
| `read_items` | `session`, optional `after`, `limit` | A [journal](workers.md#journal) page. |
| `session_list` | `n`, `hours`, `here`, `state`, `exclude`, `prompt_chars`, `files`, `all` | The [status document](sessions.md#status-document). |
| `session_show` | `id` | The status document for one session. |
| `session_last` | `id`, `n`, `turn`, `steps`, `chars`, `types`, `no_harness` | The [`last`](sessions.md#last) document. |
| `session_wait` | `id`, optional `timeout_ms` | The [`wait`](sessions.md#wait) document. |
| `recall_search`, `recall_find` | The [search](recall.md#search) options, with `order` in place of `--recent` | The search or find result. |
| `recall_sessions` | `action`: `list`, `show`, `transcript` or `text`, with that operation's options | That operation's result. |

Unknown input fields are rejected by `run`, by the worker tools and by the
`session_*` tools. The `recall_*` tools ignore unknown fields, so a
misspelled filter is silently not applied. Every result is returned both as
structured content and as its JSON text, except `run`, whose text is the
answer.

Tool errors are results marked as errors whose structured content is
`{"error":{"kind":K,"message":M}}`.

| `kind` | Source |
| --- | --- |
| `invalid_input`, `worker_depth_limit` | Input rejected before any work. `run` returns these without a result envelope. |
| `busy` | A concurrency limit below, or a session with an active run. |
| `cancelled` | The request was cancelled or the server is shutting down. |
| Worker operation errors | See [admission](workers.md#admission) and [operations](workers.md#operations). |
| `refused`, `failed` | A session tool could not name or read a session. The error also carries the fields of the [session error document](sessions.md#commands). |
| `index_unavailable` | Recall cannot use its cache directory. Other tools are unaffected. |

A `run` that started and did not succeed is not a tool error of this shape.
It returns the full result envelope with the error flag set.

Resources: `session://PROVIDER/ID` returns a session's Recall metadata and
`session://PROVIDER/ID/transcript` the first transcript page without noise.
Skills are listed and read as in [plugin](plugin.md#skills).

### Tool specifics

| Tool | Rule |
| --- | --- |
| `run` | `access` defaults to `read`. `inherit` selects no access mode. |
| `run` | `cwd` is resolved against the server's working directory and MUST be that directory or inside it. |
| `run` | `timeout_ms` defaults to 1,800,000 (30 minutes) and is capped at 14,400,000 (4 hours). |
| `run` | A wall-clock backup stops the run when its budget has passed on the wall clock and the wall clock is more than 2 seconds ahead of the monotonic clock, as after system sleep. The result is `timed_out`. |
| `run` | The [resume check](lifecycle.md#resume-check) is always enforced. There is no network option, pass-through list, answer schema, native argument list, ephemeral flag, trace or dry run. |
| `run` | It can be called directly or as an MCP task. A direct call returns no run reference. |
| `spawn` | `access` defaults to `read`. The assignment timeout is optional and unbounded. |
| `wait` | `timeout_ms` defaults to 1,000 and MUST be at most 10,000. Zero polls. Cancelling the call leaves the runs active. |
| `spawn` | If the call is cancelled before the references are returned, the worker is interrupted and released. |
| `session_*` | `id` is a full ID or unique prefix, never a path. The whole document is redacted, and there is no option to turn that off. |
| `session_wait` | `timeout_ms` defaults to 1,000 and MUST be at most 10,000. An expired wait returns `end: "open"`. |
| `recall_*` | Output is always redacted. |

### MCP limits

A call that would exceed a limit MUST fail at once with `busy` or `capacity`.
It MUST NOT be queued behind other calls. The limits on waits and controls
MUST leave room for a `respond` call while other calls are blocked.

| Limit | On excess |
| --- | --- |
| Active `run` calls | `busy`. |
| Pending session queries | `busy`. |
| Pending Recall queries | `busy`. |
| Pending `wait` calls with a nonzero timeout | `busy`. |
| Pending waits, interrupts and session releases together | `busy`. |
| Worker limits, see [limits](workers.md#limits) | `capacity`. |
| Requests in flight on the connection | Transport back-pressure. |

### Compatibility notes: MCP budgets

Non-normative. Current values: 8 active `run` calls, 4 session queries, 1
Recall query, 14 pending waits, and 15 pending waits and controls together.

The number of requests in flight on the connection is not one fixed value.
In named-profile mode it is 16. Otherwise it is 16 plus the allowances for
`run`, session queries and, when Recall is built, Recall queries: 29 with
Recall and 28 without.

### Named profiles

`--profiles FILE` restricts `spawn` to workers defined by the host.

- The file is a regular JSON file of at most 1 MiB:
  `{"schema_version":1,"profiles":[...]}` with at least one profile.
- Each profile has `name` and `provider`, and optionally `model`, `effort`,
  `access` (default `read`), `ephemeral`, `native_args` and
  `interaction_mode`. Unknown keys are rejected.
- Names are 1 to 64 characters of ASCII letters, digits, `-` and `_`, and
  MUST be unique.
- Every profile is validated as a [worker
  configuration](workers.md#worker-configuration) before any tool is served.
  A profile with `read` or `edit` access cannot carry native arguments.
- `spawn` takes `profile` and MUST NOT take `provider` or `access`.
- The server serves only the worker tools. `run`, the `session_*` tools, the
  `recall_*` tools and the session resources are not served.

### MCP shutdown

On end of input or a signal the server stops admitting work, cancels pending
calls, runs the worker [shutdown](workers.md#operations), and waits a bounded
time, currently 5 seconds, for active `run` calls to settle. Exit code 0
means a clean shutdown, 1 a start-up, transport or cleanup failure, and 2 a
usage error.

## RPC server

`due rpc` hosts one resident session per process for a custom client. It is
the same worker model with one session, one active turn, and its own wire
names.

### Wire contract

- Input and output are UTF-8 JSON objects, one per line. There is no
  handshake.
- The envelope is JSON-RPC 2.0 with named parameters. Batches and positional
  parameters are rejected.
- A request ID is a string, an integer or null. A message without `id` is a
  notification and never gets a response, even when it fails.
- Responses can arrive out of order.

| Code | Meaning | Response `id` |
| --- | --- | --- |
| -32700 | The line is not JSON. | null |
| -32600 | Not a valid single request object. | null, even when the object had an ID |
| -32601 | Unknown method. | The request ID |
| -32602 | Invalid parameters, including an invalid profile. | The request ID |
| -32000 | A session operation failed. | The request ID |
| -32001 | More requests in flight than the limit. | The request ID |

A turn that fails is not an RPC error. It is a result whose `status` is not
`succeeded`. When `session.open` is refused by the [worker
depth](run.md#worker-depth) limit, the error is -32000 with
`data: {"kind":"worker_depth_limit"}`.

### RPC methods

| Method | Parameters | Result |
| --- | --- | --- |
| `session.open` | See below | `protocol_version: 1`, `session_id`, `provider`, `native_session_id`, `capabilities`, `stream`, `resolved_options` |
| `turn.start` | `session_id`, `prompt` | `{turn_id, session_id}`, returned at once |
| `turn.read` | `session_id`, `turn_id`, optional `after`, `wait_ms` | The turn snapshot below |
| `session.read` | `session_id`, optional `after`, `limit` | `{session_id, items, cursor, latest_cursor, has_more, items_lost, dropped_items}` |
| `turn.interrupt` | `session_id`, `turn_id` | `{"interrupt_requested":true,"turn_id":ID}` |
| `interaction.reply` | `session_id`, `turn_id`, `request_id`, `response` | `{"replied":true,"request_id":ID}` |
| `session.close` | `session_id` | `{"closed":true,"native_session_id":ID,"session_error":E}` |

Unknown parameters are rejected. `limit` is 1 to 256 and defaults to 64.
`wait_ms` is 0 to 10,000 and defaults to 0. `session_id` here is Due's
handle, not the provider's ID.

`session.open` parameters:

| Parameter | Meaning |
| --- | --- |
| `request` | Path of a [request file](run.md#request-file) used as defaults. At most 1 MiB, a regular file, not `-`. |
| `provider` | Required after merging. |
| `model`, `effort`, `cwd`, `resume`, `timeout` | Override the file. An explicit null clears the file's value. |
| `binary` | Provider executable. |
| `ephemeral` | Overrides the file. Conflicts with `resume`. |
| `stream` | Send `session.item` notifications. Default false. |
| `native_args` | Replaces the file's list. Subject to the [resident native options](workers.md#native-options). |

A request file used here is rejected when it would configure something a
resident session does not have. The test is on the effective value, not on
the presence of the key:

| Key | Rejected when |
| --- | --- |
| `prompt` | It is present. |
| `access` | It is present. |
| `net` | It is `true`. `false` is accepted. |
| `env` | It is a nonempty list. `[]` is accepted. |
| `schema` | It is a string. `null` is accepted. |
| `resume_check` | It is present. |

Paths resolve from the server's process directory. `timeout` is a
deadline per turn. When it passes, the turn is `timed_out`, the session
fails, and the handle accepts no more turns.

`capabilities` is `{multi_turn, interrupt, interaction_reply, steer,
session_read, session_stream}`, where `steer` is false. `resolved_options`
echoes the merged options with the canonical working directory.

Turn snapshot from `turn.read`:

| Key | Content |
| --- | --- |
| `turn_id`, `native_session_id` | Identity. |
| `state` | `running`, `awaiting_input` or `finished`. |
| `cursor`, `events` | The event cursor and the retained events after `after`, each `{cursor, event}`. |
| `events_lost`, `dropped_events` | Whether events after `after` were dropped, and the total dropped. |
| `interactions` | Pending requests as `{request_id, request}`. |
| `result` | The turn result once finished, else null. |
| `session_error` | The first session failure, else null. |

Only the latest turn is retained. With `wait_ms`, the call returns early when
anything changes.

Journal items have the shape
`{session_id, turn_id, cursor, kind, data}` with the kinds of the
[journal](workers.md#journal). `session.read` never fails for a cursor that
is older than the oldest retained item. It returns what is retained and sets
`items_lost: true`. This differs from the MCP `read_items` tool, which
returns a `lagged` error. With `stream`, each item is also sent as a
notification with method `session.item` whose parameters are the item plus
`push_dropped`, the number of notifications dropped so far.

### RPC limits

| Limit | On excess |
| --- | --- |
| Sessions per process: 1 | `session.open` fails with -32000. |
| Active turns: 1 | `turn.start` fails with -32000. |
| Input line size | The connection ends. |
| Requests in flight | -32001. |
| One response, and the queued response backlog | The connection ends. |
| Events retained per turn | Oldest dropped, reported by `events_lost` and `dropped_events`. |
| Notification queue | Oldest dropped, reported by `push_dropped`. |
| Stalled output | The connection ends. |

Output is never allowed to block the session. Every bound that drops data
reports it.

### Compatibility notes: RPC budgets

Non-normative. Current values: 1 MiB per input line, 16 requests in flight,
8 MiB per response and for the queued backlog, 256 events and 1 MiB retained
per turn, 256 items and 8 MiB in the notification queue, and 5 seconds of
stalled output. At shutdown, in-flight requests get 2 seconds and output 5
seconds.

### RPC shutdown

End of input, a handled signal, or an output failure ends the server. It
closes the session and waits for the provider to settle, gives in-flight
requests and pending output a bounded time, then exits 0 on success and 1 on
any failure. A client SHOULD call `session.close`, read to end of output,
and wait for the process to exit.

## Differences between surfaces

This section is an informative summary. It adds no requirement. Each cell
restates a rule that is specified, with its normative force, on the page
that owns the surface: [run](run.md), [MCP tools](#mcp-tools),
[workers](workers.md), [RPC methods](#rpc-methods) and [pilot](pilot.md). An
implementation follows the owning page for each
[target](index.md#conformance-targets) it claims. The differences are
listed side by side so that they can be reviewed.

| Aspect | `due run` | MCP `run` | MCP `spawn` | RPC | Pilot |
| --- | --- | --- | --- | --- | --- |
| Default access | inherit | `read` | `read` | inherit only | `read` |
| Access choices | `read`, `edit`, inherit | `read`, `edit`, `inherit` | `read`, `edit`, `inherit`, or fixed by profile | none | `read`, `edit` |
| Network opt-in | yes | no | no | no | yes |
| Pass-through names | yes | no | no | no | yes |
| Default deadline | none | 30 minutes, capped at 4 hours | none | none | none |
| Deadline scope | from provider start | from provider start | from admission | per turn, ends the session | wait only |
| Working directory | any | inside the server directory | the server directory | any | the current directory |
| Executable override | `--binary` | environment variable | environment variable | `binary` | none |
| Native arguments | one-shot policy | none | profile only, resident set | resident set | none |
| Answer schema | yes | no | no | no | no |
| Ephemeral | yes | no | profile only | yes | no |
| Resume a saved session | yes, with the resume check | yes, check always enforced | no | yes, no check | yes |
| Fork a saved session | no | no | no | no | no |
| Interactions | none | none | `respond` with a generation token | `interaction.reply` by request ID | keyboard |
| Progress | traces | none | journal | journal, event window, notifications | screen |
| Dry run | yes | no | no | no | no |
| Redaction of output | none | none | none | none | none |
| Worker depth limit enforced | yes | yes | yes | yes | no |

Notes:

- Fork and resume from saved history are part of the
  [worker model](workers.md#admission). No surface exposes fork, and only
  RPC exposes resume for a resident worker.
- The RPC reply does not check the interaction generation. The MCP token
  does.
- RPC journal items use `session_id` and `turn_id`. MCP items use `session`
  and `run` and add `interaction`.
- Session and Recall tools over MCP are always redacted. The CLI has
  `--no-redact` for `session last` and for Recall, and does not redact
  `session follow` or `session wait`.
- `session_wait` over MCP is bounded to 10 seconds. `due session wait` is
  unbounded without `--timeout`.
