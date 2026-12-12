# Searching session history

## Recall

`due recall` searches and reads local Claude Code and Codex archives. Use
`due recall list` to browse historical sessions with filters and paging.
`due session list` shows what local sessions are doing now, including live
holders and whether they can receive a prompt. The default build includes
Recall through the `recall` Cargo feature.

The [Recall guide](../generated/guides/recall.md#find) walks through finding
an earlier session and reading the relevant transcript.

| Command | Behavior |
| --- | --- |
| `due recall search QUERY` | Scan indexed history widely and cheaply. |
| `due recall find QUERY` | Locate where something was said. Place each match in a turn when possible. Defaults to 5 sessions and 3 matches per session. |
| `due recall list` | Browse sessions newest first. |
| `due recall show ID` | Show metadata, resumability, and the resume command. |
| `due recall transcript ID` | Read one transcript page. Accepts `--offset`, `--limit`, and `--expected-revision`. |
| `due recall text ID` | Read the session as plain text inside JSON. Accepts `--offset` and `--expected-revision`. |
| `due recall index [--rebuild]` | Refresh the entire index without a time budget. `--rebuild` discards and recreates it. |
| `due recall doctor` | Report archive paths and counts, index status, and settings. |

The hidden `due recall hook session-start [--provider claude|codex]` command
reads a host SessionStart payload from stdin and returns JSON context with the
provider, session ID and search arguments to exclude that session. Invalid
input produces no output and exits successfully, and hook configuration is
separate from `due plugin install`. Pass `--provider codex` when
the Codex transcript path lacks a `.codex` component or the payload omits
`transcript_path`.

The `resumable` field in `due recall show` reflects transcript size only.
`due session show ID` reports who holds the session. `due run --resume ID`
refuses a held session.

Pass the find or search query as one argument. In default mode all terms
must match. Keep double quotes inside the query to match a phrase, as in
`due recall find '"connection reset" retry'`. Both commands refresh the
index within its search budget. Find reads each returned session file to
place matches. Search answers from the index without those session reads.

| List, find, and search filter | Meaning |
| --- | --- |
| `--provider claude\|codex` | Restrict results to one provider. Show, transcript, and text also accept this flag. |
| `--project TEXT` | Match a project path substring, ignoring ASCII case. |
| `--origin ORIGIN` | Select how the session started, such as `cli`, `claude-desktop`, `sdk-cli`, `exec`, or `vscode`. |
| `--since TIME`, `--until TIME` | Filter on last activity. Since is inclusive and until is exclusive. Accepts RFC 3339 timestamps, dates at midnight UTC, or relative durations such as `36h`, `2d`, and `1w`. |
| `--archived true\|false` | Select archived Codex threads or exclude them. Omit for both. |
| `--include-automated[=false]` | Include `claude -p` and `codex exec` sessions. They are hidden by default. An explicit `--origin` bypasses the automated-session exclusion. |
| `--include-subagents[=false]` | Include sessions started by another session. These are hidden by default. |
| `--limit N`, `--offset N` | Set the page size and the number of matching sessions to skip. Find defaults to 5 sessions. Search and list default to 20. All start at offset 0. |

Find and search also accept `--include-active[=false]` for sessions active within
the configured window (default 600 seconds), `--exclude-session FULL_ID`,
`--per-session N` (default 3),
`--recent` (newest first in place of relevance), `--fts` (FTS5 expressions),
and `--regex` (case-insensitive regular expressions). `--fts` and `--regex` are
mutually exclusive. Both hide active sessions by default.
`--exclude-session` takes a full session ID. Supply optional boolean values
with an equals sign, as in `--include-active=false`.

Search and find return compact session hits by default. Use `--detail` or
MCP `detail: true` to include `open_with`, `resource`, and any recorded
`pull_requests`. You can also retrieve these fields with `show`.

Each match has a plain `excerpt` and a `match_offsets` array. Each
`{start, end}` pair gives a range of UTF-8 bytes in that excerpt, starting
at zero and excluding the end. For example, matching `café` in `🐈 café`
gives `{"start":5,"end":10}`. Literal brackets and whitespace are preserved.
If redaction removes the match, the array can be empty. Use `--output text`
with search or find to highlight matches on a terminal that supports color.
Text output also reports `exhaustive` and the hidden session counts.

Find adds `turns_total` to each session and a one-based `turn` to each
placed match. Use `due session last --turn K ID` to read the prompt, steers,
and answer. Use `-n N --turn K` to read up to N turns ending at K. The
default view cuts text at 4000 UTF-16 units. Use `--chars 0` for uncut text.
Add `--types note,tool` for notes and tool calls in the message view
through K. Check each message's turn and increase `-n N` if needed.
For any other record type, including tool output, reasoning, system,
attachment, and compaction records, use `due recall transcript ID --offset INDEX`
with the match's `index`. Unplaced matches carry a machine-readable `reason`.
The turn count is null when the session file could not be used.

Find has a separate placement budget across the page after the index query.
When it runs out, the result includes a note and remaining matches have
`reason: budget`. For a file that grew after indexing, placement and the
turn count use the indexed prefix.

Use `next_offset` as `--offset` for the next list, find, search, or transcript page.
Use `truncated.next_offset` for text. Transcript offsets count records and
text offsets count characters. Pass the returned `revision` as
`--expected-revision` when continuing a transcript or text read. The positional
ID for `show`, `transcript`, and `text` accepts an unambiguous prefix.

With an explicit offset, the transcript returns that exact record first,
including at offset zero. Returned harness noise has `noise: true`.
Transcript pages otherwise skip omitted attachments, output-style reminders,
and data-flow records by default. Every page reports `skipped_noise`, the number
of projected records skipped on that page. A consecutive run already grouped
into one omitted record counts once. The limit counts returned records.
Indexes, offsets, and the final `total` count the full projection. To read
all surrounding noise too, pass `--all-records` or MCP `include_noise: true`.
The `session://{provider}/{id}/transcript` resource always skips harness
noise and returns the first page.

By default, a result uses one JSON document on stdout, with
diagnostics and progress on stderr. Exit status 0 means success, 1 means
an operation failed, and 2 means a command-line usage error or refusal to use
trovador's index directory. Session lookup and query errors exit 1. Doctor
can print a report with errors and exit 1.

JSON results and errors reported by the command replace recognized secrets
with `[redacted:<kind>]` by default. The group-level `--no-redact` disables
that output redaction. By default, queries match the original indexed text.
Searching for a redacted value still finds its session, and regex or FTS prefix
queries can confirm the value. Set `DUE_RECALL_INDEX_REDACT=1` to redact
recognized secrets before indexing and prevent those matches. Excerpts and
metadata read from that index stay redacted with `--no-redact`.

Find and search read excerpts from SQLite. At index time, Recall applies the
same JSON key redaction as `transcript` and `text` to tool arguments and
results, Claude structured output attachments, and unrecognized records. This
includes strings that parse as a whole JSON object or array. Key names match
case-insensitively when they end in `token`, `secret`, `password`, `passwd`, `api_key`,
`access_key`, `private_key`, or their plurals. The key endings with an
underscore also accept a hyphen or no separator. A string under a matching
key, including within a nested array or object, is replaced if it has at least
six characters, contains no whitespace, is more than ASCII digits alone, and
does not already start with `[redacted:`. This can hide ordinary values such
as a `nextPageToken` cursor or design tokens. Use `--no-redact` to see the
original content within the usual output limits when available.

### Index and settings

Recall caches its index at `~/.cache/due/recall/index-*.db` (the name carries the
index format version, so Due versions sharing a cache keep separate files), or
`$XDG_CACHE_HOME/due/recall/index-*.db` when `XDG_CACHE_HOME` is absolute.
Set `DUE_RECALL_HOME` to override the cache directory. You can safely delete
the Recall cache directory. The next `due recall find`, `due recall search`, or
`due recall index` rebuilds the index from the provider archives. Trovador's default index is
separate at `~/.trovador/index.db`.
`due recall doctor` reports the configured home and effective limits.

On an empty cache, the first `due recall find` or `due recall search` builds
the index before printing its one JSON result. `DUE_RECALL_INDEX_BUDGET_MS` defaults to
15000 ms. Once the budget expires, workers stop starting new files and
finish work already in progress, which can run past the budget.
`due recall index` builds the whole index without a time budget.
On a terminal, progress on stderr starts after `DUE_RECALL_PROGRESS_AFTER_MS`
(default 1000 ms), when a worker returns. With stderr redirected,
progress is off unless enabled by `DUE_RECALL_PROGRESS`.

On a fresh cache, `due recall doctor` creates no index, omits the `index`
field, reports the warning `no search index yet`, and exits 0 if an archive
is readable. With no readable archive, it reports an error and exits 1.

For tunables, Recall checks `DUE_RECALL_*` first and falls back to matching
`TROVADOR_*` names. Recall uses `TROVADOR_HOME` only to reject a cache path
that points to trovador's home. Log filters retain the
original target names, as in `DUE_RECALL_LOG=trovador=debug`.

| Environment variables | Settings |
| --- | --- |
| `DUE_RECALL_HOME` | Override the Recall index directory. |
| `DUE_RECALL_CLAUDE_ARCHIVE`, `DUE_RECALL_CODEX_ARCHIVE`, `DUE_RECALL_CODEX_ARCHIVED` | Archive roots. Defaults are `~/.claude/projects`, `~/.codex/sessions`, and `archived_sessions` beside the Codex session root. |
| `DUE_RECALL_LOG`, `DUE_RECALL_PROGRESS`, `DUE_RECALL_PROGRESS_AFTER_MS` | Diagnostic filter (default `warn`), progress (on at a terminal), and progress delay (1000 ms). |
| `DUE_RECALL_INCLUDE_ACTIVE`, `DUE_RECALL_INCLUDE_AUTOMATED`, `DUE_RECALL_INCLUDE_SUBAGENTS`, `DUE_RECALL_ACTIVE_WINDOW_S` | Default visibility and the activity window used by find and search. Include flags override the configured defaults. |
| `DUE_RECALL_INDEX_REDACT`, `DUE_RECALL_INDEX_REASONING`, `DUE_RECALL_INDEX_BUDGET_MS` | Index redaction (off), reasoning (on), and the index refresh time budget for find and search (15000 ms). |
| `DUE_RECALL_FIND_BUDGET_MS` | Turn placement time budget across one find page (3000 ms). |
| `DUE_RECALL_RESPONSE_MAX_CHARS`, `DUE_RECALL_RECORD_CHARS`, `DUE_RECALL_TOOL_CHARS`, `DUE_RECALL_INDEX_TOOL_CHARS`, `DUE_RECALL_UNRECOGNIZED_CHARS` | Response, record, and tool text size limits. |
| `DUE_RECALL_PAGE_SIZE`, `DUE_RECALL_LIST_DEFAULT`, `DUE_RECALL_LIST_MAX`, `DUE_RECALL_SEARCH_DEFAULT`, `DUE_RECALL_SEARCH_MAX`, `DUE_RECALL_PER_SESSION`, `DUE_RECALL_PER_SESSION_MAX`, `DUE_RECALL_LIST_LOOKAHEAD`, `DUE_RECALL_OFFSET_MAX` | Paging defaults, ceilings, and list lookahead. |
| `DUE_RECALL_RESUME_LIMIT`, `DUE_RECALL_HEAD_BYTES`, `DUE_RECALL_HEAD_MAX_BYTES`, `DUE_RECALL_TITLE_SCAN_MAX_BYTES` | Resumable file size and metadata scan limits. |
