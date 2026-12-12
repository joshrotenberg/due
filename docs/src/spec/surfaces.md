# Surfaces

Due exposes its operations through a command line and an MCP server. This page maps each surface onto the operations specified
elsewhere and states where the surfaces differ today.

## Operations by surface

| Operation | CLI | MCP tool |
| --- | --- | --- |
| [One-shot run](run.md) | `due run` | `run` |
| Spawn a [resident worker](workers.md) | none | `spawn` |
| Follow up | none | `follow_up` |
| Inspect a run | none | `inspect` |
| Wait for runs | none | `wait` |
| Interrupt | signal to `due run` | `interrupt` |
| Respond to an interaction | none | `respond` |
| Read the journal | none | `read_items` |
| Release a run | none | `release_run` |
| Release a session | none | `release_session` |
| [Session status](sessions.md) | `due session list`, `show` | `session_list`, `session_show` |
| Session history | `due session last` | `session_last` |
| Wait on a session | `due session wait` | `session_wait` |
| Follow a session | `due session follow` | none |
| [Recall](recall.md) search and find | `due recall search`, `find` | `recall_search`, `recall_find` |
| Recall list, show, transcript, text | `due recall list`, `show`, `transcript`, `text` | `recall_sessions` with an `action` |
| Recall index and doctor | `due recall index`, `doctor` | none |
| [Plugin](plugin.md) management | `due plugin` | none |
| Skills | `due skills` | skill listing and resources |
| Contracts | `due schema` | none |
| Trace summary | `due trace summarize` | none |

## Command line

| Command | Purpose | Specified in |
| --- | --- | --- |
| `due run` | One foreground turn. | [run](run.md) |
| `due session` | Read local sessions. | [sessions](sessions.md) |
| `due recall` | Search and read history. | [recall](recall.md) |
| `due mcp` | Serve MCP on stdio. | this page |
| `due repl` | Start an external MCP terminal client against `due mcp`. | below |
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

Current behavior (non-normative): `recall`, `mcp` and `repl` are in the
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

## Differences between surfaces

This section is an informative summary. It adds no requirement. Each cell
restates a rule that is specified, with its normative force, on the page
that owns the surface: [run](run.md), [MCP tools](#mcp-tools),
[workers](workers.md). An
implementation follows the owning page for each
[target](index.md#conformance-targets) it claims. The differences are
listed side by side so that they can be reviewed.

| Aspect | `due run` | MCP `run` | MCP `spawn` |
| --- | --- | --- | --- |
| Default access | inherit | `read` | `read` |
| Access choices | `read`, `edit`, inherit | `read`, `edit`, `inherit` | `read`, `edit`, `inherit`, or fixed by profile |
| Network opt-in | yes | no | no |
| Pass-through names | yes | no | no |
| Default deadline | none | 30 minutes, capped at 4 hours | none |
| Deadline scope | from provider start | from provider start | from admission |
| Working directory | any | inside the server directory | the server directory |
| Executable override | `--binary` | environment variable | environment variable |
| Native arguments | one-shot policy | none | profile only, resident set |
| Answer schema | yes | no | no |
| Ephemeral | yes | no | profile only |
| Resume a saved session | yes, with the resume check | yes, check always enforced | no |
| Fork a saved session | no | no | no |
| Interactions | none | none | `respond` with a generation token |
| Progress | traces | none | journal |
| Dry run | yes | no | no |
| Redaction of output | none | none | none |
| Worker depth limit enforced | yes | yes | yes |

Notes:

- Fork and resume from saved history are part of the
  [worker model](workers.md#admission). No surface exposes fork, and no
  surface exposes resume for a resident worker.
- Session and Recall tools over MCP are always redacted. The CLI has
  `--no-redact` for `session last` and for Recall, and does not redact
  `session follow` or `session wait`.
- `session_wait` over MCP is bounded to 10 seconds. `due session wait` is
  unbounded without `--timeout`.
