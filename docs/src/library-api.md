# Rust library API audit

This document records an audit of the `due-core` public API and a proposal
for the surface a stable 0.x release would commit to. It covers the first step
of [issue #95](https://github.com/joshrotenberg/due/issues/95). The decisions
on a stable API and on crates.io publication remain open.

## 2026-11-29 update

The input validation issues from the audit were fixed. One-shot now checks
the shared prompt, model, native argument and resume ID limits before invoking
a provider. Resume IDs that would be parsed as native options are rejected.
[#206](https://github.com/joshrotenberg/due/issues/206)
[#207](https://github.com/joshrotenberg/due/issues/207)

`RunOptions` gained `access` and `resume_check`, and
`RunResult` gained `resume_check`. The new `due-session` crate reads local
session state, including for the one-shot resume check.

This revision replaces the audit findings about missing Rust one-shot tests,
unmarked public types and missing parsing, formatting and error traits.
Both crates enable the `missing_docs` lint. `due-core` has crate-level
examples for one-shot execution and the resident engine, and `due-session`
has a crate-level session lookup example. The input validation table retains
the original observations.

## Audit baseline

The audit was made against commit `b789e97` with the pinned wrappers
`claude-wrapper 0.14.11` and `codex-wrapper 0.4.9`, Claude Code 2.1.317 and
codex-cli 0.165.0 on macOS. The baseline for source consumers is
[Core library spike](internals/core-spike.md#source-use-and-api-status).

## Entry points

| Entry point | Feature | Unit | Returns |
| --- | --- | --- | --- |
| `oneshot::execute(&RunOptions, prompt, observer, cancel)` | `oneshot` | one native turn in a child process | `RunResult`, never an `Err` |
| `Engine::new(Limits)` | `resident` (default) | an owner of resident workers on the current Tokio runtime | `Result<Engine, Error>` |
| `Engine::spawn`, `follow_up`, `fork` | `resident` | one assignment on a fresh, live or saved worker | `Result<RunRef, Error>` |
| `Engine::inspect`, `wait`, `interrupt` | `resident` | observation and control of runs | `RunSnapshot`, `WaitResult` |
| `Engine::subscribe`, `respond` | `resident` | session item stream and native interaction replies | `SessionStream`, `ResponseReceipt` |
| `Engine::release_run`, `release_session`, `shutdown` | `resident` | reclaiming capacity and settling workers | `Result<(), Error>` |

Consumers in this repository: the `due` CLI uses `oneshot::execute` for
`due run` and the hidden `legacy` module for RPC sessions. `due-mcp` and the
`due-core-compare` example use `Engine`.

The `due-session` entry points work with local files and host probes.

| Entry point | Returns |
| --- | --- |
| `Roots::from_env`, `Roots::new` | Locations of provider files and pilot state |
| `all`, `find` | Session file descriptors, with exact or unique-prefix lookup through `find` |
| `turn_at_end`, `end_of` | The last turn's state and available prompt metadata |
| `Holders::read`, `claude_live`, `codex_live`, `pilots` | State observed from native holder records, processes and pilot |
| `sessions`, `status_of`, `status_of_checked` | List or individual status snapshots, including whether a session can accept a prompt |
| `replay`, `Follow::open`, `Follow::next` | Decoded events from historical or growing session files |
| `last`, `messages` | Turn history and its per-message projection |
| `Wait::open`, `Wait::poll`, `Wait::give_up` | Progress or outcome of waiting for a local turn |

`due-cli` and `due-mcp` use these entry points for session queries.

## Findings

### Input validation

At the time of the audit, the resident engine validated more inputs than
one-shot and Rust callers of one-shot did not get the CLI's extra checks.
The table describes that baseline.

| Input | `Engine` | `oneshot::execute` | Issue |
| --- | --- | --- | --- |
| Empty or whitespace prompt | rejected | rejected | |
| Prompt over 1 MiB | rejected | accepted | [#207](https://github.com/joshrotenberg/due/issues/207) |
| Empty Codex model | rejected | panics in `codex-wrapper` | [#207](https://github.com/joshrotenberg/due/issues/207) |
| Empty or whitespace model or resume ID | rejected | passed to the native CLI | [#207](https://github.com/joshrotenberg/due/issues/207) |
| Model or native arguments over 1 MiB, more than 4096 arguments | rejected | accepted | [#207](https://github.com/joshrotenberg/due/issues/207) |
| Resume ID starting with `-` | rejected by `fork` only | passed to the native CLI | [#206](https://github.com/joshrotenberg/due/issues/206) |
| Zero or overflowing timeout | rejected | rejected | |
| Resume together with ephemeral | rejected | rejected | |
| Non-UTF-8 paths, missing cwd | rejected | rejected | |
| Native argument policy | resident allowlist (`session/policy.rs`) | passthrough with reserved options (`oneshot/policy.rs`) | intentional, documented |

The one-shot rows were observed with dry runs. A resume ID starting with `-`
was placed as its own argv token. Claude declares `-r, --resume [value]` with
an optional value and Codex declares `[SESSION_ID]` as a positional, so both
CLIs parse such an ID as an option. Before #206, this could bypass the native
argument allowlist for resident Claude workers and RPC sessions.

Two smaller differences are not filed as defects:

- A missing executable is an `ErrorKind::NotFound` result in one-shot. The
  resident engine defers it to launch, where it becomes a failed run.
- One-shot error messages name CLI flags (`--cwd must name a directory`,
  `pass the prompt with --prompt or --stdin`, `use --resume or --ephemeral
  before --`). Library callers set fields, not flags.

### Runtime and cleanup ownership

| Question | `oneshot::execute` | `Engine` |
| --- | --- | --- |
| Runtime | a Tokio runtime with process, I/O and time drivers enabled, used by the wrappers and the local resume check | captures the current runtime in `Engine::new`; fails with `ErrorKind::Runtime` outside one |
| Caller cancellation | the `cancel` future: the wrapper sends SIGINT, waits 2 seconds, then kills the process group | `interrupt`, the assignment timeout, or `shutdown` |
| Dropping the future | the wrapper's `kill_on_drop` and group-kill guard send SIGKILL to the process group, without the grace period | dropping `wait` or a response future leaves work running; dropping `Engine` requests best-effort cleanup on the captured runtime |
| Confirmed cleanup | the returned `RunResult` | `shutdown`, `release_session_with_report` |
| Blocking work | `Context::resolve` canonicalizes paths, searches `PATH` and reads the schema file synchronously inside the async function | admission validation is synchronous inside async functions |

Start workers on a long-lived runtime thread. On Linux, the kernel kills a
direct Codex worker or a buffered one-shot Claude worker when its spawning
thread exits, including when the host receives SIGKILL. Streaming and
resident Claude workers can survive. macOS has no equivalent signal. Tools
started by either provider can outlive it on both platforms.

The resident guarantees are covered by `crates/due-core/tests/core.rs`.
The CLI's process tests cover one-shot behavior. The library integration tests
in `crates/due-core/tests/oneshot.rs` cover success, failure and prompt delivery
through stdin for both providers. They also verify by PID that the fake provider
is reaped after cancellation or dropping the pending future.

### Provider parity

Both one-shot providers map wrapper timeouts and cancellations to the same
`ErrorKind` values and fill the same `RunResult` fields. Differences found:

- With an observer (streaming), a successful Codex run has empty
  `diagnostics`, because the wrapper's streaming API discards stderr on
  success. Buffered Codex runs and Claude runs keep stderr. The code notes
  this in `oneshot/codex.rs`.
- A Codex dry run creates and removes a temporary directory for the final
  message path. A Claude dry run touches nothing.
- In the resident engine, Codex resume and fork go through app-server
  JSON-RPC parameters, and Claude resume goes through argv. This difference
  limited the resident impact of #206 to Claude.

### Public surface

These items constrain what can change without breaking a consumer:

- Extensible enums and public option and result structs in both crates are
  `#[non_exhaustive]`. Callers use constructors or defaults and assign public
  option fields. The two `Provider` enums and `Effort` remain exhaustive.
- There are two public `ErrorKind` types. `due_core::ErrorKind` (operation
  errors, re-exported from the resident module by a glob) and
  `due_core::result::ErrorKind` (run failures). With the `resident` feature
  off, `due_core::ErrorKind` does not exist.
- `RunError` implements `Display` and `std::error::Error`. Its `kind`
  remains public and its `exit_code` method returns the CLI's process exit
  code mapping.
- `RunResult` carries the CLI JSON contract: `schema_version`, `trace`,
  `invocation`, `answer_schema_validation`, and a hand-written `Serialize`
  implementation that defines the wire shape. It has no `Deserialize`.
- `Provider`, `Effort` and `Access` implement `FromStr` and `Display`.
  The `parse_ignore_case` helpers preserve optional ASCII case folding.
  `types::parse_timeout` parses CLI duration strings.
- `RunOptions::schema` is a path. A library caller must write a JSON schema to
  disk to request structured output.
- `diagnostics`, `provenance` and `legacy` are `pub` but `#[doc(hidden)]`.
  `due-cli` re-exports `diagnostics` and `legacy`.
- `WorkerOptions` and `SavedSession` implement `Deserialize` with
  `deny_unknown_fields`. A caller that persists a `SavedSession` and reads it
  with a different Due version fails when a field was added or removed.
  `RunRef`, `SessionRef` and `InteractionRef` also deserialize, so their
  serialized form is part of the surface.
- `RunObserver` gives every method a default body, so methods can be added
  without breaking implementors.

`due-session` exports the file, holder, status, event, turn and wait types
used by the entry points above, along with query options and typed errors.
Its public `redact` module masks recognized secrets in text and JSON.

- The documents built by `json::status`, `json::last`, `json::wait` and
  `json::error` are a shared wire contract for the CLI and MCP tools. Rust
  compatibility markers do not change those documents. The typed labels
  returned by methods such as `State::name` are used in them. The fixed-size
  `Kind::ALL` array also exposes the current count of message kinds to Rust
  callers.
- File discovery and state inspection depend on provider-owned formats.
  Claude stores per-project JSONL and per-process holder records. Codex
  stores JSONL rollouts, including compressed and archived files, and uses
  thread-writer locks. `Host` abstracts process and tmux probes such as
  `ps`, `lsof` and `tmux`.
- Pilot integration reads one directory per TUI under `Roots::pilot_state`,
  with files including `provider`, `session-id`, `session-file`, `cwd`
  and `pane`. It queries the tmux socket named `pilot-<directory>` to
  determine whether the TUI is live, held by a person or ready for input.

## Proposal

This proposal is input for the decision in #95, not the decision.

### Surface

A stable 0.x API would cover:

- `Provider`, `Effort`, and `Access`, with `FromStr` and `Display`.
- `oneshot::{execute, RunOptions, RunObserver, ActivityKind, ActivityStatus}`.
- `Engine` and its methods as listed above, with `WorkerOptions`,
  `Assignment`, `FollowUp`, `Limits`, `InteractionMode`, `WaitOptions`,
  `WaitUntil` and the snapshot, reference, stream and error types.
- A library result type: status, text, structured output, native session ID,
  usage, cost, duration, error, diagnostics and provenance.
- The `due-session` entry points listed above for locating files, inspecting
  turns and holders, querying status, replaying and following events, reading
  history, and waiting for a turn.

It would leave out or move to `due-cli`:

- `RunError::exit_code`, `types::parse_timeout`, the `RunResult` wire
  serialization, `schema_version`, `invocation` and `trace`.
- The hidden `diagnostics`, `provenance` and `legacy` modules. `legacy`
  can remain hidden until the RPC adapter moves to `Engine`.

### Compatibility rules

- The revision marks extensible public enums and option, result and snapshot
  structs in both crates. Options retain public fields and have a
  constructor or default for external callers.
- The operation error and run failure both implement `std::error::Error`.
  Distinct names for their two category enums remain an open decision.
- Persisted types keep their existing serde configuration. Field defaults
  and unknown-field handling remain open decisions.
- The proposal treats MSRV increases from 1.90 and feature renames as
  breaking changes in a 0.x minor release. This revision keeps the MSRV
  and feature names.

### Open decisions

- `Effort` and both `Provider` enums stay exhaustive. Their variants define
  the product, and callers match on them. `Effort` is the likeliest to grow,
  so revisit marking it `#[non_exhaustive]` before publication.
- Decide whether to separate the library result from the CLI JSON contract
  carried by `RunResult`, including its serialization and wire-only fields.
- Decide whether to move `RunError::exit_code` and `types::parse_timeout`
  to `due-cli`.
- Decide how to distinguish the two public types named `ErrorKind`.
- Decide whether `RunOptions::schema` should accept schema data directly
  instead of requiring a path.
- Decide which persisted fields get `#[serde(default)]` and whether
  `deny_unknown_fields` stays on `SavedSession` and `WorkerOptions`.
  If saved sessions remain tied to the version that wrote them, document
  that compatibility policy.
- Decide the stable surface and which hidden bridge modules can move to
  `due-cli`. The audit proposed waiting for the RPC adapter to move to
  `Engine` before removing the hidden `legacy` module.
- Decide publication after the revised API has a consumer outside this
  repository. The workspace uses `publish = false`, pins both wrappers
  exactly, and pins `tower-mcp = 0.25.0` in `due-mcp`. Decide whether
  consumers should share those exact versions or be able to use caret
  requirements. The crates.io API returned 404 for `due-core`, `due-mcp`
  and `due` on 2026-11-12. Decide the names if publishing.
