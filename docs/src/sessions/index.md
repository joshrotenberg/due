# Reading local sessions

## Sessions

`due session` reads local Claude Code and Codex session files from
`CLAUDE_CONFIG_DIR` and `CODEX_HOME`, which default to `~/.claude` and
`~/.codex`. A pilot session is a provider TUI run inside tmux by the external
`pilot` script from the agent-rungs experiment or by an older Due build. Due
reads pilot state from
`PILOT_STATE_DIR`, which defaults to `~/.local/state/pilot`. The commands
are available in every Due build.

| Command | Behavior |
| --- | --- |
| `due session list` | List pilot sessions first, then up to 20 other sessions written in the last 24 hours, newest first. Adjust the limits with `-n N` and `--hours H`. The `-n` limit counts only the other sessions. Use `--here` to filter by the current directory or `--all` to include every file. |
| `due session show ID` | Show the status of one session. Use a full ID, a unique prefix, or a session file. |
| `due session last ID` | Print the latest turn. Use `-n N` to show more, `--turn K` to count back from turn K, `--steps` to show tool names, and `--no-harness` to omit harness turns. With `--types prompt,answer,note,tool`, select message kinds and show up to 10 messages by default. `--chars C` sets the text limit in UTF-16 units, 4000 by default, with 0 for unlimited text. |
| `due session follow ID\|FILE` | Follow one live session. Use `--once` to return after one turn. Record the file size before sending a prompt and pass it as `--from BYTES` to include events written before follow starts. Use `--quiet-after SECS` to report silence in an open turn each time that many seconds pass without a write. The default is 30 seconds. Use `--replay` for one summary per file or ID and `-v` with replay to include events. |
| `due session wait ID` | Wait for the open turn's answer or return the last turn immediately when no turn is open. Set a deadline with `--timeout 30s` or `--timeout 5m`. Use `--timeout 0s` to check once without waiting. A duration outside the platform's scheduling range exits 2. |

| Column | JSON field | Meaning |
| --- | --- | --- |
| STATE | `state` | `exited`, `taken`, `waiting`, `working`, `idle`, `cut-off`, or `at-rest`. |
| WHERE | `cwd` | Session directory, shown by its final path component in text. |
| CLI | `provider` | `claude` or `codex`. |
| ID | `session_id` | Session ID, shortened in the table to distinguish it from the other rows. |
| OPEN IN | `holder` | Who has the session, such as a TUI, desktop, headless process, or pilot. |
| ASK | `accepts`, `refusal` | The driver that could accept a prompt now or the reason for refusal. |
| FROM | `origin` | `pilot`, `due`, `ask`, `exec`, `headless`, or `yours`. |
| AGE | `age_s`, `written_at` | Time since the last write. |
| LAST PROMPT | `last_prompt` | First nonblank line of the last prompt, with recognized secrets redacted before truncation. List keeps 160 UTF-16 units by default (configurable). Show keeps 60. Both append `...` when truncated. |

Use `--state working` to find active work. Repeat `--state` to match any
listed state. Pass your full session ID to `--exclude` to omit your own
session. MCP accepts the same filters as `state: ["working"]` and `exclude`.
List returns the first nonblank line of the last prompt, with recognized
secrets redacted. Set `--prompt-chars` or `prompt_chars` to keep 1 to 255
UTF-16 units (default 160), followed by `...` if more text remains.
List JSON omits the transcript path by default. Use `--files` or `files: true`
to include `file`.

| Field | Value | Meaning |
| --- | --- | --- |
| `state` | `exited` | The provider exited but its pilot pane remains. |
| `state` | `taken` | A person has the keyboard in the pilot pane. |
| `state` | `waiting` | The provider needs input or the pilot shows a dialog. |
| `state` | `working` | A busy provider or an open turn held or written recently. |
| `state` | `idle` | A live holder appears ready or inactive. |
| `state` | `cut-off` | An unheld turn is open over 30 seconds after its last write. |
| `state` | `at-rest` | No holder or open turn was found. |
| `turn` | `open` | The latest turn started and has no recorded end. |
| `turn` | `closed` | The latest recorded turn finished or was interrupted. |
| `turn` | `null` | No record establishes the turn state. |
| `holder` | `null` | No live holder was found. |
| `holder.kind` | `pilot` | A live pilot pane holds the session. |
| `holder.kind` | `tui` | A terminal client holds the session. |
| `holder.kind` | `desktop` | A desktop client holds the session. |
| `holder.kind` | `headless` | A noninteractive CLI or SDK holds the session. |
| `holder.kind` | `server` | A Codex app-server has no identified client. |
| `holder.kind` | `?` | Claude recorded a holder without an entrypoint. |
| `holder.kind` | `<entrypoint>` | Claude reports this entrypoint verbatim. |
| `refusal` | `turn-open` | A turn or headless process already has the session. |
| `refusal` | `not-at-prompt` | The pilot pane is away from its prompt. |
| `refusal` | `taken` | A person controls the pilot pane. |
| `refusal` | `exited` | The provider in the pilot pane has exited. |
| `refusal` | `open-elsewhere` | Another client holds the session. |
| `refusal` | `null` | The accepts field names the available driver. |

All five commands accept `--output text|json`. List and show return an
`outcome` and a `sessions` array in JSON. Text follow sends events to stderr
and answers to stdout. JSON follow emits one object per live event or replayed
file. Live follow prints `[waiting for NAME]` and polls when a possible ID
has no match yet. A possible live ID has at least four characters, each a
hexadecimal digit or a hyphen. Text wait prints the answer on stdout and
`[session ID]`, `[end E]`, and `[waited N s]` on stderr. The end is
`ended`, `interrupted`, `lost`, or `open`. A lost turn is open in the
transcript after its holder has gone.

Last replaces recognized secrets in history with `[redacted:<kind>]` by
default, including secrets in structured tool arguments. Pass `--no-redact`
to see the original content. List and show redact only the last prompt preview.
Follow and wait print session content without redaction.

| Exit status | Meaning |
| --- | --- |
| 0 | The command completed successfully. |
| 1 | The command failed, wait detected an interrupted or lost turn, or follow with `--once` detected an interrupted turn. |
| 2 | Usage error. |
| 3 | Refused, nothing was done, for a reason the caller can act on. |
| 124 | The wait deadline passed with the turn still open. |

A `due session` lookup refuses when it finds zero or multiple matches. Live
follow waits for a possible ID with zero matches.
A lookup refusal or read failure prints one stderr line in text mode. In
JSON mode it emits an object with `outcome` set to `refused` or `failed`.
