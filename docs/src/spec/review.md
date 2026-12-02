# Review notes

This page records what reviews of the specification and of the
implementation found, and where each item stands. It is not normative. An
item is "addressed in this specification" when a page now states the
behavior, "tracked" when an issue covers a change to Due, and "open" when
neither is true.

Issue numbers refer to
[joshrotenberg/due](https://github.com/joshrotenberg/due/issues).

## Design findings

| Finding | Status |
| --- | --- |
| The specification had no conformance targets, and its surface comparison was labeled non-normative while requiring conformance. | Addressed in this specification: [conformance targets](index.md#conformance-targets), [differences between surfaces](surfaces.md#differences-between-surfaces). |
| The core was specified only as a command line. Operations a program calls, and who owns the provider when a caller abandons a pending operation, were missing. | Addressed in this specification: [library operations](library.md). |
| Access modes were described by what they prevent, without separating what Due requests from what it verifies. | Addressed in this specification: [requested, verified and unknown](access.md#requested-verified-and-unknown), [resident Codex verification](workers.md#access). |
| Provider option inventories and internal budgets were mixed into requirements. | Addressed in this specification: the compatibility notes on the [run](run.md#compatibility-notes-native-options), [access](access.md#compatibility-notes), [lifecycle](lifecycle.md#compatibility-notes-stop-timing), [traces](traces.md#compatibility-notes-trace-budgets), [workers](workers.md#compatibility-notes-journal-budgets), [sessions](sessions.md#compatibility-notes), [recall](recall.md#compatibility-notes-revision-samples), [surfaces](surfaces.md#compatibility-notes-mcp-budgets) and [plugin](plugin.md#compatibility-notes-package-internals) pages. |
| Plugin installation was specified by its digest recipe, not by what persists after a failure and whether a rerun converges. | Addressed in this specification: [install and update](plugin.md#install-and-update). |
| The result page did not say which outcome wins when several coincide, or whether a retry could repeat work. | Addressed in this specification: [coinciding outcomes](results.md#coinciding-outcomes). |

## Missing capabilities

| Capability | Why it is missing today | Status |
| --- | --- | --- |
| Tighten a reusable profile for one assignment | `--no-net` turns off networking a profile grants, and `--no-env` clears its pass-through list. See [resolution](run.md#resolution-and-precedence). | Addressed in [#310](https://github.com/joshrotenberg/due/issues/310) |
| Require a positively checked resume | `--resume-check require` blocks the run on `not_found` and `unavailable`, including when unreadable session directories yield `not_found`. See [resume check](lifecycle.md#resume-check). | Addressed in [#311](https://github.com/joshrotenberg/due/issues/311) |
| Recover a run result after a lost stdout | `due run --result-file` atomically publishes the result before writing stdout. See [coinciding outcomes](results.md#coinciding-outcomes). | Addressed in [#312](https://github.com/joshrotenberg/due/issues/312) |
| Hand selected history to a fresh run on another provider | A resume is provider-specific, and Recall output is not an input to a run. | Tracked in [#313](https://github.com/joshrotenberg/due/issues/313) |
| A portable session reference across session, Recall, Pilot and run | Each takes a different form: a path or prefix, a prefix with a provider, a prefix, and a full ID only. See [naming a session](sessions.md#naming-a-session). | Tracked in [#314](https://github.com/joshrotenberg/due/issues/314) |
| A capability check before submitting work over MCP, and the delegate skill's choice of surface | A caller learns that a tool, an access mode or a provider is unavailable only from a failed call. | Tracked in [#306](https://github.com/joshrotenberg/due/issues/306) |
| Session status that recognizes Claude workers started with `due run --access` | The origin rule looks for a different title than the one such workers get. See [origin](sessions.md#origin). | Tracked in [#309](https://github.com/joshrotenberg/due/issues/309) |
| One definition of searchable text and of paging units in Recall | Offsets and budgets use characters, bytes, records or UTF-16 units depending on the command, and matching is defined by the present index engine. See [units](recall.md#units) and [matching examples](recall.md#matching-examples). | Open |

## Gaps noted while writing

| Gap | Where specified | Status |
| --- | --- | --- |
| Stopping a running provider waits the full grace period even when the provider exits at once. | [Stop timing](lifecycle.md#compatibility-notes-stop-timing) | Open |
| One-shot cleanup reporting can miss processes that start and detach between samples. Resident workers and MCP `release` have no equivalent report. | [Cleanup guarantees](lifecycle.md#cleanup-guarantees) | Surface parity is tracked in [#306](https://github.com/joshrotenberg/due/issues/306). |
| A one-shot Codex run is stopped with SIGINT so it can clean up its tools. A resident Codex worker is stopped with SIGTERM. | [Launch and timing](workers.md#compatibility-notes-launch-and-timing) | Open |
| The resume check guards `due run` and the MCP `run` tool. The CLI and library expose the check policy. An RPC session opened with `resume` has no check, and the check is not atomic with the provider start. | [Resume check](lifecycle.md#resume-check) | Surface parity is tracked in [#306](https://github.com/joshrotenberg/due/issues/306). |
| A signal that arrives before the cancellation handlers are installed ends Due with no result, and a trace file can already exist. | [Signals](lifecycle.md#signals) | Open |
| Credential, rate-limit and cap failures are recognized by phrases in provider output. | [Normalizing Claude Code output](results.md#normalizing-claude-code-output) | Open |
| The worker model has fork and resume from saved history. No MCP tool exposes them. | [Differences between surfaces](surfaces.md#differences-between-surfaces) | Open |
| An RPC reply names a request by ID only. The MCP reply uses a token that also identifies the generation. | [Interactions](workers.md#interactions) | Open |
| Redaction differs by surface: worker journals are never redacted, MCP session and Recall tools always are, and `session follow` and `session wait` on the command line are not. | [Redaction](recall.md#redaction) | Open |
| Default access differs by surface: inherit for `due run`, `read` for MCP and Pilot, none for RPC. | [Differences between surfaces](surfaces.md#differences-between-surfaces) | Open |
| A missing lock-inspection tool fails a session listing, while other failed holder probes mean "no holder". | [Probe failures](sessions.md#probe-failures) | Open |
| An intake rejection reports `access: "inherit"` even when the request asked for an access mode. | [Result envelope](results.md#result-envelope) | Open |
| The MCP server uses the default worker limits and offers no way to change them. | [Limits](workers.md#limits) | Open |
| Claude workers that Due starts under an access mode are not recognized by session status. | [Origin](sessions.md#origin) | Tracked in [#309](https://github.com/joshrotenberg/due/issues/309) |

## Found during the accuracy review

These are behaviors of the implementation that the review surfaced. The
specification now states each of them. None has an issue yet.

| Behavior | Where specified | Status |
| --- | --- | --- |
| Pilot increments the worker depth but does not apply the maximum, and `--net` does not exclude `SSH_AUTH_SOCK` there. | [Pilot access](pilot.md#access) | Open |
| The request schema is stricter than the request reader for `access` and `env_mode`. | [Request file](run.md#request-file) | Open |
| The Recall MCP tools ignore unknown input fields. Every other tool rejects them. | [MCP tools](surfaces.md#mcp-tools) | Open |
| A stale journal cursor is an error over MCP and a flag over RPC. | [Journal](workers.md#journal) | Open |
| Resident Codex verification accepts a policy report that omits network access, the `/tmp` exclusion or the writable roots. | [Workers access](workers.md#access) | Open |
| A resident deadline is not checked while the provider is being opened. | [Deadlines](workers.md#deadlines) | Open |
| A killed plugin command leaves its lock behind, and later commands fail until it is removed. | [Sequence and partial results](plugin.md#sequence-and-partial-results) | Open |
| The last part of a session text keeps `truncated` and drops only `next_offset`. | [Session text](recall.md#session-text) | Open |
| Search pages are not a snapshot. Totals can change between pages. | [Search](recall.md#search) | Open |
| A rewrite between the sampled regions of a session file is not detected, even during a read. | [Revisions](recall.md#revisions) | Open |
| A session directory that cannot be read looks empty to listings and to the resume check. | [Session files](sessions.md#session-files) | Open. Related to [#311](https://github.com/joshrotenberg/due/issues/311). |
| A trace can contain a settings file path, and pre-trace notices carry Due's error message verbatim, without `--trace-detail`. | [Content limits](traces.md#content-limits) | Open |
| The result fields `duration_ms` and the requested model depend on which caller ran the turn. | [Library operations](library.md#execute) | Open |
