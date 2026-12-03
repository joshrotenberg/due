---
name: pilot
description: Use when a person needs to watch or take over a provider TUI, or agents need direct access to the same interactive session at different times.
metadata:
  kind: tool
---

# Drive a provider TUI

Use `due pilot` when a person needs to watch or take over a provider TUI,
or when agents need direct access to the same session from time to time.
Pilot is a CLI command. For a headless turn, use the Due MCP `run` tool
when available, or `due run`. Pilot requires the `pilot` build feature
and tmux 3.7 or newer for bracketed paste.

Start in the working directory with `due pilot start claude` or
`due pilot start codex`. Send a prompt with `due pilot say`, hand over the
keyboard with `due pilot take`, and finish with `due pilot stop`.

A Pilot session starts at the caller's `DUE_WORKER_DEPTH` plus one. Due's
SessionStart hook stays silent in that session. The session has one fewer
level available for delegation under `DUE_MAX_WORKER_DEPTH`. With the
default limit of 2, a Pilot at depth 1 can launch a worker at depth 2.

Use one driver at a time. A TUI does not see turns another process appends
to its session. To move a saved session to a TUI, finish the headless turn
and run `due pilot start PROVIDER -r ID` from the working directory. To
move back, run `due pilot stop`, then `due run --provider PROVIDER --resume ID`
with a new prompt. Archived or compressed Codex sessions appear in
`due session list` but cannot be resumed with `-r`.

## Send a turn or hand over the keyboard

- `due pilot say PROMPT` sends a prompt and prints the answer. Omit the
  words to read the prompt from stdin. Use `--timeout 30s` to return while
  the turn continues, then collect the answer with `due pilot wait`. Text
  output reports events and tells you to check the screen after 10s of silence.
- `due pilot wait` prints the answer to the last prompt sent by `say`.
  Use `--timeout 30s` to limit the wait while the turn continues.
- `due pilot screen` shows the TUI. `due pilot key KEY...` sends tmux
  key names such as `Escape`.
- `due pilot watch` attaches read-only. `due pilot take` gives a person
  the keyboard. Detach with `C-b d` to give it back. While a writable
  client is attached, both `say` and `key` send nothing.
- `due pilot list` finds pilots in all directories. The other commands
  use the current working directory.

Due reads turn completion and the answer from the session file. It uses
the screen to check the composer and to show dialogs. A new Codex TUI's
session ID becomes available after the first prompt recorded by `say`.
If the pilot cannot identify a new Codex rollout in this directory, check the
session ID in the refusal. Run `due pilot stop`, then
`due pilot start codex -r ID` with the reported ID to select that session explicitly.

Pilot defaults to read access. `--edit` allows edits in the working directory.
With `--net`, Claude pilot requests outbound access and weaker network
isolation. Only headless `due run --net` adds Claude's scoped Unix socket list
and local binding setting. Codex read pilot and headless runs both select a
named permission profile with unverified network behavior. Codex edit uses the
workspace-write network flag.

Both providers start with a filtered environment. Repeat `--env NAME` on
`due pilot start` to pass caller variables through. The provider can expose
those variables and its own sign-in and endpoint variables to commands.
Start with `--output json` to see filtered, passed and absent names.

With Claude, `--manual` can show a dialog for an action the default mode
refuses. Approving it can allow an edit outside the working directory or a
network request. `due pilot key` can give that approval.

A piloted Codex is not sandboxed the way a headless child is. It loads
everything in `~/.codex/config.toml`, including MCP servers and profiles,
and loads user allow rules. MCP servers and commands allowed by those
rules run outside the sandbox.

## Refusals

A refusal exits 3. With `--output json`, the result commands report
`"outcome": "refused"` with a reason.

| Reason | What to do |
| --- | --- |
| `taken` | Have the person detach with `C-b d`. |
| `busy` | Retry after the other Due command finishes updating state. |
| `unsupported-tmux` | Install tmux 3.7 or newer. |
| `not-at-prompt` | Inspect `due pilot screen`. With `--output json`, `dialog.kind` and `dialog.options` name the dialog and its choices. Do not accept an `update` dialog: it updates the CLI and ends the session. A dialog, an unconfirmed paste, or an earlier Due draft can hold Enter. Answer the dialog or resolve the draft before retrying. A prompt with a tab or newline requires bracketed paste. |
| `turn-open` | Wait for the turn. Use `due pilot wait` for the last prompt sent by `say` or `due session wait ID` for another turn. If the turn has been cut off and stays open, stop and resume the session. |
| `exited` | Inspect the last screen, stop the pilot, then start it again. Resume the saved ID if available. |
| `open-elsewhere` | Close the other holder before resuming. If the pilot was started by the original script or another tool, use that tool to drive or stop it. Due can list and inspect it. |
| `no-session` | Start a pilot in this directory, send a prompt before using `wait`, or supply a full matching ID when a resume prefix is missing or ambiguous. |

A timeout exits 124 and reports an open turn. A lost or interrupted turn
exits 1. Run `due pilot --help` for the command and exit-code reference.

A draft typed by a person cannot be detected. A prompt can be appended to it.
If Due held Enter after its own paste, it remembers the prompt. Repeat the
same `say` to submit the visible draft once. Due checks the composer in the
bottom eight non-blank lines again just before Enter. Every line of the draft
must be there, on one row each or wrapped over the rows below. For a large
paste, Due compares the placeholder's extra line count or character count.
A row added under the draft, or a replacement with the same count, can look
identical.
If the draft differs, clear it in `due pilot take` or with `due pilot key`. If paste times
out, inspect the composer. If Enter times out, run `due pilot wait` to see
whether a turn started.

Due checks a token on the live server before driving it. `due pilot stop`
removes its named socket after stopping the server. If the server is already
gone, it removes stale Due state. For stale script-owned
state, inspect the entry's `state_dir` in `due pilot list --output json`.
Check its `cwd` and verify that the script's pilot has stopped. Remove
only that entry directory by hand. A token mismatch can mean another
server now owns the socket. Leave that server to its owner.
