# Pilot

Pilot drives a provider's terminal interface inside a private tmux server,
so a person can watch a session or take the keyboard. It sends prompts as
keystrokes and reads answers from the session file. Use a
[one-shot run](run.md) for a headless turn.

Current behavior (non-normative): Pilot is an optional component. It
requires tmux 3.7 or newer and is not in the default build.

## Model

- One pilot per working directory. Its state directory is named by the first
  8 hexadecimal digits of the SHA-256 of the working directory path, under
  the [pilot state root](sessions.md#roots).
- Each pilot has its own tmux server, addressed by the socket name
  `pilot-NAME`, with one tmux session named `pilot` and one pane.
- The state directory records `provider`, `session-id`, `cwd`, `pane`,
  `owner`, and for Codex `session-file`. [Local sessions](sessions.md#pilots)
  reads the same files.
- A pilot is a holder of its session. Only one driver may use a session at a
  time. A [resume check](lifecycle.md#resume-check) refuses a session held by
  a live pilot.

## Commands

| Command | Behavior |
| --- | --- |
| `start PROVIDER` | Start `claude` or `codex` in the current directory. `-r ID` resumes a session by full ID or unique prefix. `-m MODEL`, `-e EFFORT` (default `medium`), `--edit`, `--net`, `--manual`, `--env NAME`. |
| `say [PROMPT...]` | Paste the prompt into the composer, submit it once, wait for the turn and print the answer. Without words, the prompt is read from stdin. `--timeout` bounds the wait, not the provider. |
| `wait` | Print the answer to the last prompt sent by `say`. `--timeout 0s` checks once. |
| `screen` | Print the pane, including the last screen of an exited provider. |
| `key KEY...` | Send tmux key names and print the pane. |
| `watch` | Attach a read-only terminal. |
| `take` | Attach a terminal with the keyboard. |
| `stop` | Stop the provider and its tmux server. The session file stays available for resume. |
| `list` | List pilots in all working directories. |

`start` returns when the pane is at its prompt. Codex first draws a composer
whose footer is only `? for shortcuts`, then replaces it with a dialog, a
resumed session or the finished composer. `start` waits up to 3 seconds for
that.

`start`, `say`, `wait`, `list` and `stop` accept `--output text|json`. JSON
results carry `outcome`: `ok`, `refused` or `failed`, and for refusals a
`reason`.

| Exit code | Meaning |
| --- | --- |
| 0 | Done. |
| 1 | Failure, or an interrupted or lost turn. |
| 2 | Usage error. |
| 3 | Refused. |
| 124 | The wait timed out with the turn still open. |
| 127 | tmux or the provider executable is missing. |

## Sending a prompt

`say` MUST refuse when the session cannot take a prompt. It uses the
[status](sessions.md#status) of the session and the pane's
[prompt detection](sessions.md#pilots).

| Refusal `reason` | Condition |
| --- | --- |
| `no-session` | No pilot in this directory. |
| `open-elsewhere` | Another tool owns the pilot. |
| `busy` | Another Due command holds the state lock. |
| `taken` | A writable client is attached. |
| `exited` | The provider in the pane has exited. |
| `turn-open` | A turn is open. |
| `not-at-prompt` | A dialog is showing, or a pasted draft could not be confirmed. When a dialog is showing, the result has a `dialog` object. |

`dialog` has `kind` and `options`, the labels on screen in order. The kind is
`trust`, `login`, `setup`, `update`, `model`, `permission`, `question`,
`plan`, `menu`, or `unknown` for a dialog that matches no known phrase. The
kind is a hint from the screen text. The message includes the screen.

A prompt is pasted with bracketed paste and submitted with one Enter. Before
pressing Enter, Pilot MUST confirm on screen that the composer shows the
draft it pasted. A draft that cannot be confirmed is left in place and
reported, never submitted blindly. The turn's end and its answer are read
from the session file as in [turns](sessions.md#turns), not from the screen.

A new Codex session has no file until its first prompt. Pilot then identifies
the new file by its start time, working directory and prompt text.

## Access

Pilot applies the [access policy](access.md) with these differences from a
one-shot run.

| Aspect | Pilot |
| --- | --- |
| Default | `read`. `--edit` selects `edit`. There is no inherit mode. |
| Environment | The filtered environment, for the provider and the tmux server. In addition `TMUX` and `TMUX_PANE` are always removed and cannot be passed through. The Claude model and effort variables are removed for both providers. `--net` does not change the filter: unlike `due run --net`, `SSH_AUTH_SOCK` is kept when it passes the filter and can be passed through. |
| Claude arguments | As for a run, without `--permission-prompts none`. `--manual` selects permission mode `manual` in place of `dontAsk`, so the provider can ask in the terminal. |
| Claude `--net` | The outbound wildcard and weaker network isolation only. No socket list and no local binding setting. |
| Codex arguments | `--no-daemon` when the installed Codex has it, because its shared background server runs commands in an unfiltered environment. The `--disable` options and `-c` settings of a run, without `--ignore-user-config`, `--ignore-rules` and `--skip-git-repo-check`, which the interactive Codex does not accept. |
| Session selection | Claude: `--session-id ID` for a new session, with an ID Pilot generates, or `--resume ID`. Codex: `resume ID` for a resume. |
| Effort | Claude: `--effort E`. Codex: `-c model_reasoning_effort="E"`. |

Limits that MUST be stated to users:

- A piloted Codex loads the user's configuration and allow rules. MCP
  servers and commands allowed by those rules run outside the sandbox.
- With `--manual`, approving a dialog can allow an action outside the policy.
- A draft typed by a person cannot be detected. A prompt can be appended to
  it.
- A pilot starts at the caller's [worker depth](run.md#worker-depth) plus
  one. Pilot does not apply the maximum depth. A pilot can be started at any
  depth, and the limit takes effect only when that pilot's provider starts a
  further worker through a run or a resident worker.
- The provider is launched by giving tmux a quoted `exec` command line, so a
  shell interprets it. Every argument is quoted by Due.
