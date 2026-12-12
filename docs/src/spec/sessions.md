# Local sessions

`due session` reads the session files that Claude Code and Codex write on the
local machine and reports what each session is doing and who holds it. It
never starts a provider and never writes to provider state. The same
discovery backs the [resume check](lifecycle.md#resume-check), the
`session_*` [MCP tools](surfaces.md#mcp-tools).

A pilot is a provider TUI running in tmux, started by the external `pilot`
script from the agent-rungs experiment or by an older Due build. Due detects
and reports pilots but does not start them.

Current behavior (non-normative): the file layouts, record shapes, process
records and lock files described here are not documented by the providers.
They were derived from the files each provider writes and can change with a
provider release.

## Roots

| Root | Default | Override |
| --- | --- | --- |
| Claude configuration | `.claude` in the home directory | `CLAUDE_CONFIG_DIR` |
| Codex home | `.codex` in the home directory | `CODEX_HOME` |
| Pilot state | `.local/state/pilot` in the home directory | `PILOT_STATE_DIR` |

An override applies when the variable is set and not empty.

| Data | Location |
| --- | --- |
| Claude session files | `projects/PROJECT/ID.jsonl` under the Claude configuration |
| Claude process records | `sessions/PID.json` under the Claude configuration |
| Codex session files | `sessions/YEAR/MONTH/DAY/rollout-TIME-ID.jsonl` under the Codex home |
| Codex archived sessions | `archived_sessions/rollout-TIME-ID.jsonl` under the Codex home |
| Codex writer locks | `thread-writer-locks/ID.lock` under the Codex home |
| Pilot state | One directory per pilot under the pilot state root |

## Session files

A file is a session file when its name matches one of these forms:

| Name | Provider | ID |
| --- | --- | --- |
| `ID.jsonl`, not starting with `rollout-` | Claude | The name without the suffix |
| `rollout-TIME-ID.jsonl` | Codex | The part after the time |
| `rollout-TIME-ID.jsonl.zst` | Codex, compressed | The part after the time |

`TIME` has the shape `YYYY-MM-DDTHH-MM-SS`. A Codex file directly inside
`archived_sessions` is archived. Only regular files are considered. A symbolic
link counts as what it points to.

Enumeration order is Claude files by project and name, then Codex files by
day and name, then Codex archived files. Claude subagent files, which live one
directory deeper, are not sessions and MUST NOT be listed.

When one session has a plain and a compressed file at the same moment, the
first in enumeration order is the session's file.

Enumeration is lenient. A root, project or day directory that is missing or
cannot be read contributes nothing, and an entry whose type cannot be read is
skipped, without an error. A listing can therefore succeed with sessions
missing, and an ID lookup can report that no session matches when the
session's directory is unreadable. The [resume check](lifecycle.md#resume-check)
inherits this: it reports `not_found` in that case.

## Naming a session

Commands that take a session accept:

| Argument | Meaning |
| --- | --- |
| Contains `/`, or ends with `.jsonl` or `.zst` | A path to a session file. It MUST have a session file name and exist. |
| Anything else | A full ID, or a prefix that exactly one session starts with. A full ID match wins over prefix matches. |

When no session or several sessions match, the command is refused with reason
`no-session` and exit code 3.

## Turns

A turn is one prompt, the work that follows, and one final answer. Turns are
numbered from 1 in file order. The implementation MUST derive turns from
records as follows.

### Claude Code records

Records whose `isSidechain` is set are ignored.

| Record | Effect |
| --- | --- |
| `assistant` | Opens a turn when none is open. Each `tool_use` block is a tool call. |
| `assistant` whose `message.stop_reason` is absent, null, `tool_use` or `pause_turn` | The turn continues. Its text blocks are notes. |
| `assistant` with any other `stop_reason` | The message ends the turn with that reason. Its text blocks, joined by a blank line, are the answer. |
| `user` with text, not `isMeta`, not `isCompactSummary` | A prompt. Sent while a turn is open, it is a steer. |
| `user` whose text starts with `[Request interrupted` | Interrupts the open turn, or the prompt that nothing answered yet, with reason `interrupted`. |
| `user` without text | A tool result. No effect. |
| `system` | Completes a pending end. |

One Claude message can span several records with the same message ID. An end
is therefore pending until a record of another message, a `user` record, a
`system` record, the end of a replayed file, or a short period without
writes in a live follow.

The text of a `user` record is its string content, or its text blocks joined
by newlines. System reminder blocks are removed first. Text that then starts
with a tag other than `pasted_content` is tagged with that tag name, and its
display text is the content of its `<summary>` element when present, else the
text with tags removed.

A local command is written as two prompts: a `command-name` record, then a
record tagged `local-command-stdout`, `local-command-stderr`, `bash-input`,
`bash-stdout` or `bash-stderr`. Neither starts a turn.

### Codex records

| Record | Effect |
| --- | --- |
| `event_msg` with payload type `task_started` | Opens a turn. A turn that was still open is lost. The trigger is `payload.turn_attribution.turn_trigger`. |
| `event_msg` with payload type `task_complete` | Ends the turn with reason `task_complete`. The answer is `last_agent_message`, else the last assistant message whose phase is `final_answer`. |
| `event_msg` with payload type `turn_aborted` | Interrupts the turn with `payload.reason`, else `aborted`. |
| `response_item` message with role `user` | A prompt, unless it is blank or starts with `<environment_context>`, `<user_instructions>`, `<INSTRUCTIONS>`, `<turn_aborted>` or `# AGENTS.md instructions`. |
| `response_item` message with role `assistant` | A note, unless its phase is `final_answer`. |
| `response_item` of type `custom_tool_call`, `function_call` or `local_shell_call` | A tool call. |

Claude records the prompt before the turn. Codex records the start before the
prompt, so the first prompt after a start is the turn's prompt and later ones
are steers.

### Turn fields

| Field | Values |
| --- | --- |
| `end` | `ended`, `interrupted`, `open`, or `lost` |
| `from` | `person`, `headless`, `harness`, or null when no prompt is recorded |
| `event` | The tag or trigger that identifies a harness prompt, else null |
| `reason` | The native reason, such as `end_turn`, `task_complete` or `interrupted` |

| Provider | `from` |
| --- | --- |
| Codex | Trigger `composer`, `user`, `remote_ios` or `queue` is `person`. `exec` is `headless`. Any other trigger is `harness`. |
| Claude | A prompt with a tag other than `command-name`, `command-message` or the local command tags is `harness`. Otherwise `headless` when the record's entrypoint is `sdk-cli` or `sdk-ts`, else `person`. |

### Turn state at the end of a file

Status needs only whether the last turn is open. The last record that decides
wins:

| | Claude Code | Codex |
| --- | --- | --- |
| `open` | A prompt. An assistant record whose `stop_reason` is `tool_use`, `pause_turn` or absent. | `task_started` |
| `closed` | An assistant record with any other `stop_reason`. `[Request interrupted`. | `task_complete`, `turn_aborted` |
| No effect | Tool results, meta records, compaction summaries, subagent records, local commands | Everything else |

When no record decides, the turn state is null.

## Holders

A holder is a live process that has the session open.

### Claude Code

Each record `sessions/PID.json` names `sessionId`, `pid`, `procStart`,
`entrypoint`, and optionally `status` and `waitingFor`. A record counts only
when it still identifies the same process: a process with that ID exists and
its start time equals the recorded `procStart`. A record left behind by a
process that ended, or whose process ID now belongs to another process, MUST
be ignored.

| `entrypoint` | Holder kind |
| --- | --- |
| `cli` | `tui` |
| `claude-desktop` | `desktop` |
| `sdk-cli`, `sdk-ts` | `headless` |
| Any other value | That value, verbatim |
| Absent | `?` |

### Codex

The holder of a session is the process that has the session's lock file
open. A lock file that no process has open means nothing. Lock names are 36
characters of lowercase hexadecimal digits and hyphens.

The holder kind is derived from what the holding process is:

| Holding process | Holder kind |
| --- | --- |
| A Codex `exec` invocation | `headless` |
| A Codex terminal interface that holds its own lock | `tui` |
| The app server inside a desktop application bundle | `desktop` |
| An app server whose parent is a Codex terminal interface on a terminal | `tui` |
| An app server with no such client | `server` |

### Compatibility notes: holder probes

Non-normative. The present implementation answers these questions with
system tools, and its results depend on their output formats:

| Question | Probe |
| --- | --- |
| Claude process start time | `ps -o lstart= -p PID` in UTC, compared with `procStart` after collapsing white space |
| Who has a Codex lock open | `lsof -F pn` on the lock directory, or on one lock file for a strict check |
| What a Codex holder is | `ps -o command=` for the holder: no `app-server` and the word `exec` is `headless`, no `app-server` otherwise is `tui`, `app-server` with `.app/` is `desktop`. For other app servers, `ps -o ppid=`, `ps -o tty=` and the parent's command decide between `tui` and `server`. |
| Pilot state | `tmux` commands against the pilot's socket |

### Pilots

A pilot state directory holds the files `provider`, `session-id`, `cwd`,
`pane`, and for Codex `session-file`. Its tmux server uses the socket name
`pilot-NAME`, where NAME is the directory name, and a tmux session named
`pilot`.

| Property | Source |
| --- | --- |
| `live` | The tmux session exists. |
| `dead` | The pane reports that its process has exited. |
| `taken` | A client without the read-only flag is attached, or the client list cannot be read. |
| `watching` | The number of read-only clients. |
| `at_prompt` | See below. |

The pane is at its prompt when all of these hold for the last 8 nonblank
screen lines:

- The lowest line that starts with `❯` or `›` has the mark in the first
  column.
- The text after the mark is not a numbered option such as `1. `.
- No line contains `esc to cancel`, `enter to confirm`,
  `press enter to continue` or `enter to select`, ignoring case.

### Probe failures

| Use | When a probe cannot run |
| --- | --- |
| `list`, `show`, `wait`, MCP session tools | The holder is treated as absent, except that a Codex lock directory without a usable `lsof` is an error. |
| [Resume check](lifecycle.md#resume-check) | Any probe that cannot run is an error. A Claude record whose process exists but cannot be inspected is an error. |

## Status

### State

The first matching row decides.

| Row | Condition | `state` |
| --- | --- | --- |
| 1 | A live pilot whose pane is dead | `exited` |
| 2 | A live pilot that is taken | `taken` |
| 3 | A live pilot that is not at its prompt | `waiting` |
| 4 | A live pilot, turn open | `working` |
| 5 | A live pilot | `idle` |
| 6 | A holder whose recorded status is `busy` | `working` |
| 7 | A holder whose recorded status is `waiting` | `waiting` |
| 8 | A holder with any other recorded status | `idle` |
| 9 | A holder without a recorded status, turn open | `working` |
| 10 | A holder without a recorded status | `idle` |
| 11 | No holder, turn open, file written at most 30 seconds ago | `working` |
| 12 | No holder, turn open | `cut-off` |
| 13 | Otherwise | `at-rest` |

Row 11 exists because a turn that has just begun may not have its holder's
record yet.

### Accepts and refusal

| Row | Condition | Result |
| --- | --- | --- |
| 1 | Live pilot, state `idle` | Accepts `tui` |
| 2 | Live pilot, state `working` | Refusal `turn-open` |
| 3 | Live pilot, state `waiting` | Refusal `not-at-prompt` |
| 4 | Live pilot, state `taken` | Refusal `taken` |
| 5 | Live pilot, any other state | Refusal `exited` |
| 6 | Holder of kind `headless` | Refusal `turn-open` |
| 7 | Any other holder | Refusal `open-elsewhere` |
| 8 | No holder, state `working` | Refusal `turn-open` |
| 9 | Otherwise | Accepts `headless` |

### Origin

| `origin` | Condition |
| --- | --- |
| `pilot` | A pilot state directory names the session, live or not. |
| `ask` | Claude, and the file carries a custom title that starts with `ask-child:`. |
| `headless` | Claude, and the last records' entrypoint is `sdk-cli` or `sdk-ts`. |
| `exec` | Codex, and the first record's originator is `codex_exec`. |
| `yours` | Anything else. |

### Status document

`due session list` and `due session show` print
`{"outcome":"ok","sessions":[...]}` with `--output json`. Each session has:

| Key | Content |
| --- | --- |
| `session_id` | The ID, or null for a new Codex pilot before its first prompt. |
| `provider` | `claude`, `codex` or null. |
| `cwd` | The working directory, when known. |
| `origin`, `state` | As above. |
| `turn` | `open`, `closed` or null. |
| `holder` | Null, or `{kind, pid}`. The kind is `pilot` for a live pilot, else the holder kind. |
| `accepts` | `headless`, `tui` or null. |
| `refusal` | A refusal name or null. Exactly one of `accepts` and `refusal` is non-null. |
| `age_s`, `written_at` | Seconds since the last write, and that time in UTC to the millisecond. |
| `last_prompt` | The first nonblank line of the last prompt, redacted, then cut. |
| `compressed`, `archived` | Booleans. |
| `file` | The file path. Always for `show`. For `list` only with `--files`. |
| `waiting_for` | Present when a holder record exists. Claude's own description of what it waits for. |
| `pilot` | Present when a pilot names the session: `{live, dead, taken, watching, at_prompt}`. |

The last prompt is searched only in a bounded tail of a plain file, so a
very long last turn can report a null `last_prompt`.

## Commands

All five commands accept `--output text|json`. Errors use one shape:

| Failure | JSON on stdout | Text on stderr | Exit |
| --- | --- | --- | --- |
| No single session matches | `{"outcome":"refused","reason":"no-session","message":M,"matches":{"count":N,"session_ids":[...]}}` with at most 5 IDs | `due session CMD: refused (no-session): M` | 3 |
| Anything unreadable | `{"outcome":"failed","message":M}` plus `session_id` when known | `due session CMD: M` | 1 |
| Usage error | none | Usage message | 2 |

### `list`

| Option | Default | Meaning |
| --- | --- | --- |
| `-n N` | 20 | Maximum sessions that are not live pilots. |
| `--hours H` | 24 | Only files written within H hours. Fractions are allowed. |
| `--here` | off | Only sessions whose working directory is the caller's canonical directory. |
| `--state S` | all | Repeatable. Keep sessions in any of the named states. |
| `--exclude ID` | none | Omit this full ID. |
| `--all` | off | Every session file, with no age or count limit. Conflicts with `-n` and `--hours`. |
| `--prompt-chars N` | 160 | Length of `last_prompt` in UTF-16 units, 1 to 255. |
| `--files` | off | Include `file` in JSON. |

Order: every live pilot first, in state directory order, then other sessions
newest first by file modification time. Without `--all`, files with no turn
and no prompt, and Codex sessions started by another Codex session, are
omitted. A file that disappears while it is read is skipped. Any other read
error of a session file fails the list. A directory that cannot be read is
not an error, as described in [session files](#session-files).

### `show`

Prints the status of one session. `last_prompt` is cut to 60 UTF-16 units.

A cut prompt ends in `...`.

### `last`

Prints turns, or with `--types` messages, counting back from the end.

| Option | Default | Meaning |
| --- | --- | --- |
| `-n N` | 1 turn, or 10 messages | How many to print. |
| `--turn K` | none | Consider only turns numbered K or lower. |
| `--no-harness` | off | Skip turns started by the harness. |
| `--types LIST` | none | Comma-separated `prompt`, `answer`, `note`, `tool`. Selects message mode. |
| `--chars C` | 4000 | Cut each text to C UTF-16 units. 0 keeps everything. |
| `--steps` | off | Add `tool_names`, with consecutive repeats collapsed as `NAME xN`. |
| `--no-redact` | off | Skip [redaction](recall.md#redaction). |

JSON output is `{"outcome":"ok","session_id","provider","file",
"turns_total"}` plus `turns`, or plus `types`, `messages_total` and
`messages`.

| Turn key | Content |
| --- | --- |
| `n`, `from`, `event`, `end`, `reason` | As in [turn fields](#turn-fields). |
| `prompt`, `answer` | Text, or null when none is recorded. |
| `prompt_chars`, `answer_chars` | Full lengths in UTF-16 units, before the cut. |
| `steers` | Prompts sent while the turn was open. |
| `started_at`, `ended_at`, `took_s` | UTC times and whole seconds, when known. |
| `tools`, `notes` | Counts. |

| Message key | Content |
| --- | --- |
| `turn`, `type`, `written_at` | Turn number, message kind, time. |
| `text`, `text_chars` | Text and its full length. For a tool, the recorded input. |
| `name` | The tool name, for a tool. |
| `steer` | `true` for a steer. |
| `from`, `event` | For the prompt that started a turn. |

A cut text ends with a new line and `[cut: N more characters]`. Tool inputs
that are JSON are redacted as JSON values.

### `follow`

Live mode follows one session until Due is stopped. The argument MUST be a
path or look like an ID: at least 4 characters of hexadecimal digits and
hyphens. Otherwise the exit code is 2. If no file matches yet, Due waits for
it to appear.

- Existing content, up to the end of the file or to `--from BYTES`, is read
  silently to establish state.
- The file is polled. A file that becomes shorter is an error. A compressed
  file cannot be followed.
- `--quiet-after SECS`, default 30, reports each further period without
  writes during an open turn on stderr.
- `--once` exits 0 when the next turn ends and 1 when it is interrupted. With
  `--from`, an end counts only after a prompt or a start beyond that
  position.

| Event | JSON line on stdout | Text |
| --- | --- | --- |
| Prompt | `{"event":"prompt","at","head","during"}` | Event line on stderr |
| Turn start | `{"event":"started","turn","at"}` | Event line on stderr |
| Tool call | `{"event":"tool","name","at"}` | Event line on stderr |
| Turn end | `{"event":"ended","turn","reason","at","took_s","text"}` | Event line on stderr, the answer on stdout |
| Interruption | `{"event":"interrupted","turn","reason","at","took_s"}` | Event line on stderr |

Notes are not reported by `follow`. `head` is the first nonblank line cut to
80 UTF-16 units.

`--replay` reads each named file from the start, or from `--from`, and prints
one summary per file. `-v` adds the events. The JSON summary is
`{"outcome":"ok","session_id","provider","file","turns","ended",
"interrupted","open","stray","steers","pending"}` plus `events` with `-v`.
`stray` counts ends without an open turn and Codex starts over an open turn.
`pending` is true when a prompt is recorded and nothing has answered it.

### `wait`

Waits for the open turn of a session to end and prints its answer.

| Situation | Result | Exit |
| --- | --- | --- |
| No turn is open | The last turn, at once, with `waited: false`. | By its end: 0 for `ended`, 1 otherwise |
| The open turn ends | That turn, `end: "ended"`. | 0 |
| The open turn is interrupted | `end: "interrupted"`. | 1 |
| No process holds the session any more | `end: "lost"`. | 1 |
| `--timeout` passes first | `end: "open"`. | 124 |

A turn is lost when no holder exists and the file was last written more than
30 seconds ago, or when a live pilot's pane is dead and the file was last
written more than 2 seconds ago. Holders are queried only while nothing is
being written. Without `--timeout` the wait is unbounded. `--timeout 0s`
checks once. A timeout the platform cannot schedule is a usage error.

JSON output is `{"outcome":"ok","session_id","provider","end","text","from",
"started_at","ended_at","took_s","waited","waited_s"}`. `text` is non-null
only for an ended turn. In text mode the answer goes to stdout and the lines
`[session ID]`, `[end E]` and `[waited N s]` go to stderr.

## Redaction in session commands

| Output | Redaction |
| --- | --- |
| `last_prompt` in `list` and `show` | Always redacted. |
| `last` | Redacted unless `--no-redact`. |
| `follow`, `wait` | Not redacted. |

## Compatibility notes

Non-normative. Current polling budgets: a followed file is read about every
200 ms, a pending Claude turn end is taken as complete after 400 ms without
writes, and a wait asks for holders at most every 2 seconds. The last prompt
is searched in the last 16 MiB of a plain file, read in pieces of 256 KiB.
