# Driving a provider TUI

## Pilot

`due pilot` runs one Claude Code or Codex TUI per working directory in a
private tmux server. Build Due with the `pilot` feature and install tmux 3.7 or newer
for bracketed paste. Use `due run` to delegate a headless turn, and choose Pilot
when someone may need to watch or take the keyboard.

| Command | Behavior |
| --- | --- |
| `due pilot start PROVIDER` | Start `claude` or `codex`. Use `-r ID` to resume an existing session by full ID or unique prefix, `-m MODEL` and `-e EFFORT` to choose settings, and repeat `--env NAME` to pass caller variables through the filter. Effort defaults to `medium`. |
| `due pilot say [PROMPT...]` | Paste the prompt into the composer, submit it once, and print the answer. Omit the words to read stdin. With `--timeout 30s`, an open turn exits 124 and can be collected with `due pilot wait`. |
| `due pilot wait` | Read the answer to the last prompt sent by `say`. Use `--timeout 30s` to limit the wait, or `--timeout 0s` to check once. |
| `due pilot screen` | Print the pane, including the last screen of an exited TUI. |
| `due pilot key KEY...` | Send tmux key names and print the pane. |
| `due pilot watch` | Attach read-only. |
| `due pilot take` | Attach with the keyboard. Detach with `C-b d` to hand it back. |
| `due pilot stop` | Stop the TUI and its tmux server and leave the session file available for resume. |
| `due pilot list` | List state for pilots in all directories. |

A Pilot session starts at the caller's `DUE_WORKER_DEPTH` plus one. Due's
SessionStart hook stays silent in that session. The session has one fewer
level available for delegation under `DUE_MAX_WORKER_DEPTH`. With the
default limit of 2, a Pilot at depth 1 can launch a worker at depth 2.

Use one driver at a time. A TUI does not see turns appended by another
process. To move a saved session to a TUI, use
`due pilot start PROVIDER -r ID`. To move back, use `due pilot stop` and
then `due run --provider PROVIDER --resume ID` with a new prompt.

Both providers use the access environment filter at startup. Use
`due pilot start PROVIDER --env NAME` to pass a variable through.
`--output json` reports the environment changes in `env`. The provider can
expose its retained sign-in variables and pass-throughs to commands.

Pilot defaults to read access and `--edit` allows changes in the working
directory. Claude pilot `--net` sets the outbound wildcard and weaker network
isolation. The scoped Unix socket list and local binding setting apply only
to headless `due run --net`. Codex pilot read `--net` selects the same named
profile as headless read and omits the conflicting legacy `sandbox_mode`.
Codex pilot edit uses the workspace-write network flag.
With Claude, `--manual` can show a
dialog for an action the default mode refuses. Approving it can allow an edit outside the working directory or a
network request. `due pilot key` can give that approval.

A piloted Codex is not sandboxed the way a headless child is. It loads
everything in `~/.codex/config.toml`, including MCP servers and profiles,
and loads user allow rules. MCP servers and commands allowed by those
rules run outside the sandbox.
A new Codex session gets its file after the first prompt. Archived or
compressed Codex sessions appear in `due session list` but cannot be
resumed with `-r`.

Pilot uses the screen to check whether it can send a prompt. It reads
turn completion and the answer from the session file. `say` refuses while
a turn is open or a dialog is showing. `say` and `key` yield to a writable
client. Use `screen`, `take` or `key` to see or answer a dialog.
Pilots made by the original script appear in `list` and can be viewed
with `screen` or `watch`. Use the tool that started them to drive or
stop them. To remove stale script-owned state by hand, check the
`cwd` and `state_dir` in `due pilot list --output json`, verify that
the script's pilot has stopped, then remove only that entry directory.
`due pilot stop` removes the socket file named for its server after stopping
it. If the server is already gone, it removes stale Due state and leaves any
socket file to tmux, which replaces a stale one on the next start.
A token mismatch means another server may own that socket.

A draft typed by a person cannot be detected. A prompt can be appended to
it. Due remembers a draft from its own paste if Enter was held. Run the
same `say` to submit it once. Before pressing Enter without another paste,
Due checks that the composer is in the bottom eight non-blank lines, not
counting the draft's own rows. It must show every line of the draft, on
one row each or wrapped over the rows below, or a large-paste placeholder
with the expected number of extra lines or characters. The comparison
ignores whitespace. A row added under the draft, an edit that changes only
whitespace, and a paste of the same size can look identical. A draft too
tall to show in full is refused. If the draft differs, inspect it and clear it with
`due pilot take` or `due pilot key` before sending a new prompt.

| Reason `say` refused | What to do |
| --- | --- |
| `no-session` | Start a pilot in this directory. |
| `open-elsewhere` | Use the tool that owns the pilot. For an ambiguous Codex rollout, check the reported ID, run `due pilot stop`, then `due pilot start codex -r ID` with that ID. |
| `busy` | Retry after the other Due command releases the state lock. |
| `taken` | Wait for the writable client to detach. |
| `exited` | Inspect the final screen, stop the pilot, and resume the saved session. |
| `turn-open` | Wait for the current turn. For an unidentified Codex rollout, use the explicit resume command in the refusal. |
| `not-at-prompt` | Inspect the screen for a dialog or an unconfirmed paste. With `--output json`, `dialog` names the dialog and lists its options. For a remembered Due draft, repeat the same prompt or clear it. A tab or newline requires bracketed paste. |

If paste times out, a draft may be in the composer. If sending Enter times
out, it may already have reached the TUI. Run `due pilot wait` to check
for the new turn.
In text mode `say` reports events to stderr and prompts you to check the
screen after ten seconds of silence.

`start`, `say`, `wait`, `list` and `stop` accept `--output text|json`.
JSON results carry an `outcome` of `ok`, `refused` or `failed` and a
machine-readable `reason` for refusals. Exit statuses are 0 for success,
1 for failure or an interrupted or lost turn, 2 for usage errors, 3 for
refusals, 127 for missing tmux or provider, and 124 for a wait timeout.
See `due skills show pilot` for recovery steps.
