---
name: sessions
description: Use when you need to see which local Claude Code or Codex sessions are active, inspect a recent turn, or wait for its answer.
metadata:
  kind: tool
---

# Read local sessions

When Due MCP tools are available, call `session_list` (for example with
`{"here":true,"n":10}`). Choose the returned session ID and pass it as `id`
to `session_show` for status or `session_last` for redacted turns.
Call `session_wait` with that ID to observe an open turn. Its `timeout_ms` argument
defaults to 1000 and accepts up to 10000. On `end: open`, wait again as needed.
Use the CLI for streaming follow or when these tools are unavailable.
The commands read the provider files under `~/.claude` and `~/.codex`,
or the directories set by `CLAUDE_CONFIG_DIR` and `CODEX_HOME`.

```sh
due session list --here -n 10
due session show 019ac2f4 --output json
due session last -n 3 --steps 019ac2f4
due session follow --replay -v session.jsonl
due session wait --timeout 30s 019ac2f4
```

Use a full ID, a unique prefix, or a session file with `show`, `last`,
`follow`, and `wait`. Use the JSON `session_id` when passing an ID to
another command. List and show return an `outcome` and a `sessions` array
with each session's directory, state, holder, and last prompt.

A pilot session is a provider TUI running in a tmux pane, started by the
external `pilot` script or an older Due build. List puts pilot
sessions first. Its `-n` limit counts only other sessions. `PILOT_STATE_DIR` defaults to `~/.local/state/pilot`.

Use `--state working` to find active work. Repeat `--state` to match any
listed state. MCP accepts the same filter as `state: ["working"]`.

The SessionStart hook supplies the caller's ID in the context line
"This conversation is PROVIDER session ID." Pass it as `exclude`
(CLI `--exclude`) to omit your own session. If the line is unavailable,
leave the filter unset and look for your latest prompt in the results.
Session listing already includes active sessions. When locating one through
Recall search or find instead, pass `include_active: true` (CLI
`--include-active`). Leave ambiguous matches unresolved.

`origin` describes how the session started. `yours` identifies an interactive
session of yours, which could be another window. `pilot` identifies a managed
tmux session, `due` a Claude worker started by `due run --access` (titled
`due-child:DIR`), `ask` a Claude session titled `ask-child:DIR`, `headless` a
Claude CLI or SDK noninteractive session, and `exec` a Codex exec session.
Recall's `--origin` filter uses the provider's entrypoint or source labels
(`cli`, `claude-desktop`, `sdk-cli`, `exec`, `vscode`) instead of these session
classifications.

`last_prompt` previews the latest recorded prompt. It can still describe a
turn that finished hours ago. Use `state` and `turn` for current activity.
List returns the first nonblank prompt line with recognized secrets redacted. Set `--prompt-chars` or `prompt_chars` to keep 1 to 255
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

Last shows one turn by default. Use `--turn K` to start at a particular turn
or `--types prompt,answer,note,tool` to select messages. Recognized secrets in
history are replaced with `[redacted:<kind>]` unless you pass `--no-redact`.
List and show redact only the last prompt preview.
Follow and wait print session content without redaction.

Follow prints events on stderr and answers on stdout in text mode. Record the
file size before sending a prompt, then pass it to `follow --once --from BYTES`
to read through the answer. With `--output json`, live follow emits one JSON
object per event. A live follow waits for the file of a possible ID to appear.
During an open turn, `--quiet-after SECS` reports silence each time that many
seconds pass without a write. The default is 30 seconds. Replay accepts
multiple sessions and emits a summary per file. Use `-v` with replay to
include events.

Wait returns the open turn's answer when it ends. If no turn is open, it
returns the last turn immediately. Use `--timeout 0s` to check once without
waiting. A duration outside the platform's scheduling range exits 2. The text
result goes to stdout and session, end, and elapsed time lines go to stderr.

Exit codes are 0 for success, 1 for failure, 2 for usage, and 124 when
`wait --timeout` expires with the turn open.

**Exit 3** Refused, nothing was done, for a reason the caller can act on.
For `due session`, the lookup found no matching ID or several matches.

A lost or interrupted turn makes wait exit 1. An interrupted turn also makes
`follow --once` exit 1.
