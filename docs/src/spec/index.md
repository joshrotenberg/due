# Specification

This part specifies the observable behavior of Due, independent of how it is
built. A team that implements these pages on another stack, driving the same
provider CLIs, should get the same inputs, outputs, files, exit codes and
process behavior. The pages also put the design in one place so that gaps can
be reviewed. Open design questions are collected in
[review notes](review.md).

Due runs, manages and searches Claude Code and Codex sessions. It starts the
provider CLIs that are already installed and authenticated on the machine. It
does not call model APIs itself.

## Conformance language

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are to be
interpreted as described in RFC 2119.

| Label | Meaning |
| --- | --- |
| Unlabeled statement with a key word | A requirement of a conforming implementation. |
| Current behavior (non-normative) | What the present implementation does. A reimplementation need not match it. |
| Compatibility notes (non-normative) | Provider option inventories tied to provider versions, and internal budgets such as queue and sample sizes. They record what the present implementation uses so that results can be compared. |
| Planned (non-normative) | Stated intent that is not implemented. It cites the document it comes from. |

A table that lists fields, values or exit codes is normative unless its
section is labeled otherwise.

"The implementation" means any program that claims conformance to a target
below. These pages name Due's commands, options, JSON fields, environment
variables, files, MCP tools and RPC methods, and the provider CLI options and
protocols Due relies on, because those are the external contract. They do not
name source files or internal structure.

A JSON Schema printed by `due schema` describes document shape. A page
describes meaning. They can differ in what they accept: the request schema
is stricter than the request reader in one place, stated in
[request file](run.md#request-file). A consumer that validates input with
the schema can therefore reject a document that Due accepts.

## Conformance targets

An implementation claims conformance to one or more targets. A requirement
applies only to an implementation that claims the target that owns it.

| Target | Required | Pages | Depends on |
| --- | --- | --- | --- |
| Core | Yes | [run](run.md), [library operations](library.md), [access](access.md), [lifecycle](lifecycle.md), [results](results.md), [traces](traces.md) | The session discovery that the [resume check](lifecycle.md#resume-check) uses: roots, session files, turn state, holders and status in [sessions](sessions.md) |
| Plugin | Yes, for an implementation that is offered to hosts | [plugin](plugin.md) | Core. The MCP declaration needs the MCP server target. The hook needs the Recall target. |
| Session inspection | Optional | The commands in [sessions](sessions.md) | Core |
| Resident workers | Optional | [workers](workers.md) | Core |
| MCP server | Optional | [MCP server](surfaces.md#mcp-server) | Core. Worker tools need resident workers. Session tools need session inspection. Recall tools need Recall. |
| RPC | Optional | [RPC server](surfaces.md#rpc-server) | Resident workers |
| Recall | Optional | [recall](recall.md) | Session discovery |
| Pilot | Optional | [pilot](pilot.md) | Core, session inspection |

An implementation that does not claim an optional target MUST NOT accept its
commands, tools or methods with different behavior. It reports them as
unknown.

Where surfaces of one target behave differently for the same operation, each
difference is specified on the page that owns that surface. The summary in
[differences between surfaces](surfaces.md#differences-between-surfaces) is
informative.

## Terminology

| Term | Meaning |
| --- | --- |
| Provider | Claude Code or Codex: the CLI that runs the model and its tools. Written `claude` and `codex` in data. |
| Caller | The person or program that invokes Due. The caller owns the assignment, the permission policy it selects, and verification of the result. |
| Host | An agent application that loads Due's plugin: Claude Code or Codex acting as the caller. |
| Worker | A provider process that Due started to do an assignment. |
| Turn | One prompt, the work that follows, and one final answer. |
| Run | One turn requested from Due, with one result. A one-shot run has its own provider process. |
| Session | A provider conversation. Identified by the provider's native ID. |
| Native ID | The provider's session or thread ID. It is what `resume` takes and what `session_id` in a result holds. |
| Resident worker | A worker whose provider process stays alive between turns. |
| Holder | A live process that has a session open. |
| Access mode | `read` or `edit`: a fixed sandbox and permission policy requested from the provider. Absent means inherit. |
| Result | The JSON envelope that reports how a run or turn ended. |
| Trace | The opt-in sequence of progress records for a one-shot run. |
| Journal | The ordered record of a resident session's items. |
| Recall | Indexed search and paging over saved session history. |
| Pilot | Driving a provider's terminal interface inside tmux. |

## Components

| Component | Does | Page |
| --- | --- | --- |
| One-shot run | Resolves a request, starts one provider process, returns one result. | [run](run.md) |
| Library operations | The same run as operations a program calls: plan, execute, observe, cancel, settle. | [library](library.md) |
| Access policy | Chooses the worker's environment and the provider's permission and sandbox arguments. | [access](access.md) |
| Process lifecycle | Starts, bounds, stops and cleans up provider processes. Checks a resume. | [lifecycle](lifecycle.md) |
| Results | The result envelope, error kinds and exit codes. | [results](results.md) |
| Traces | Progress records and their delivery accounting. | [traces](traces.md) |
| Resident workers | Sessions, runs, interactions and the journal. | [workers](workers.md) |
| Local sessions | Discovery, turns, holders and status from provider files. | [sessions](sessions.md) |
| Recall | Index, search, find, transcripts and redaction. | [recall](recall.md) |
| Surfaces | How the CLI, MCP tools and RPC methods expose the above. | [surfaces](surfaces.md) |
| Plugin | Packaging and registration of skills, MCP and the hook in the hosts. | [plugin](plugin.md) |
| Pilot | A provider terminal under tmux. | [pilot](pilot.md) |

How they relate:

- A one-shot run and a resident worker share the access policy, the process
  start and stop rules, and the result envelope.
- Local session discovery reads what providers write. The resume check,
  Recall's turn placement and Pilot all depend on it.
- Recall and local sessions are read-only. Only runs, resident workers and
  Pilot start a provider.
- The MCP server exposes one-shot runs, resident workers, local sessions and
  Recall. The RPC server exposes one resident worker. The plugin installs the
  skills that tell a host how to use them.

## Shared conventions

| Convention | Rule |
| --- | --- |
| Versioned documents | Request files, results, trace records, trace summaries and plugin reports carry `schema_version: 1`. Fields MAY be added within a version. Consumers SHOULD ignore unknown fields. |
| Strict input | Request files, profile catalogs, RPC parameters, and the MCP run, worker and session tool inputs reject unknown keys. The Recall MCP tools are the exception. See [MCP tools](surfaces.md#mcp-tools). |
| Text | All JSON is UTF-8. Lengths described in UTF-16 units are counted that way so that they match what a host displays. |
| Sizes | KiB and MiB are powers of 1,024. |
| Durations | Written as in [run](run.md#request-model). |
| Provider identity | The values `claude` and `codex`, matched exactly. |
| Shell use | Due passes provider arguments for runs and resident workers, and host plugin commands, as an argument list, never through a shell. A shell is involved in three places: the caller's editor command, the session-start hook command that the plugin registers, and the Pilot launch, which gives tmux a quoted `exec` line. |
| No retries | Due never retries a provider turn. |
| Worker depth | Every worker is started one level deeper than its caller. One-shot runs and resident workers refuse to start beyond a limit. See [worker depth](run.md#worker-depth). |
| Bounded delivery | Every queue, journal and capture is bounded. When a bound drops data, the loss MUST be visible to the consumer. The bounds themselves are compatibility notes. |

## Security posture

- Due relies on the provider's sandbox and permission system. It does not
  sandbox anything itself. What an access mode requests, what Due verifies
  and what stays unknown is stated in
  [requested, verified and unknown](access.md#requested-verified-and-unknown).
- The caller's independent verification is part of the design. A successful
  result reports execution, not correctness.
- Text read back from sessions is untrusted data.
- Redaction is pattern based and best effort.

## Non-goals

A conforming implementation is not required to provide, and Due does not
provide:

- Model API access, credentials management, or provider installation.
- Scheduling, queues, concurrency management across invocations, or retries.
- Worktree creation, commits, or review of the work a worker did.
- Validation of a structured answer against its schema.
- A session database. Provider files are the only record of sessions.
- A normalized tree of provider subagents, or cost accounting for them.
- A transport other than stdio for MCP and RPC.

Already provided, and specified here: the requested model and effort and the
model IDs Claude reports, in [provenance](results.md#provenance), and Due's
own build identity, in [command line](surfaces.md#command-line).

Planned (non-normative): the project's own documents name work that is not
implemented and is outside this specification. "Due and native subagents"
calls its items "backlog assessments, not approved runtime additions".

| Topic | Source |
| --- | --- |
| Verified identity of the provider executable that ran, and a reproducible-build attestation for Due | "Due and native subagents", issues #1 and #2. The run chapter says a caller that needs exact identity must record the executable's path, version and digest itself. |
| Answer validation | The same document, issue #5 |
| Attribution of native child agents | The same document, issue #8, "without promising a complete activity ledger" |
| Named live sessions, host lifecycle adapters and an HTTP transport | "Release readiness", which says they "can be evaluated independently of the initial release" |
| Multiplexed subscriptions and cursor replay over RPC | "Release readiness", which keeps the single-session RPC protocol as the compatibility baseline |

## Compatibility notes

Non-normative. Due depends on provider behavior that the providers do not
document as stable: output record shapes, session file layouts, process
records, lock files and option names. The pages state the provider versions
an observation was made with where the source records one. A
reimplementation needs to re-verify these against the provider versions it
supports.
