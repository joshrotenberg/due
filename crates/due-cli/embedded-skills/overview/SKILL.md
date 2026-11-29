---
name: overview
description: Choose an interface, including REPL, MCP, and raw RPC in builds that provide them. Get started offline, find installed help and guides, and troubleshoot or report problems.
---

# Due overview

Due delegates a bounded assignment to Claude Code or Codex. The caller states the
scope and decides acceptance; the provider CLI keeps its own authentication,
settings and permissions. Due adds no authorization and does not make the two
providers' permission policies equivalent. A worker's success report is evidence
to check, not proof.

Everything here is read-only guidance shipped inside this binary. It needs no
source checkout, website or provider process.

## Discover what this build offers

Builds can be reduced, so confirm before relying on a command:

```sh
due -h                          # Short help: the commands in this build
due --help                      # Long help: examples and cross-references
due COMMAND --help              # Options for a command available in this build
due skills                      # Guide names and descriptions
due skills list --output json   # Same catalog for automated selection
due skills show NAME            # One complete guide
due skills show NAME --output json
due schema request              # Also: result, trace, trace-summary
```

`-h` is the compact reference; `--help` adds examples and detail. A command or
guide missing from `due -h` or `due skills` is not available in this build. In
particular, `repl`, `mcp`, and `rpc` and their guides depend on how Due was built.
`repl` is available on Unix builds.
Do not guess flags: read `due COMMAND --help`.

Guides in the full catalog:

| Guide | Read it to |
| --- | --- |
| `overview` | Choose a mode, set up, troubleshoot, report (this guide) |
| `use-cases` | Decide whether Due fits a task and pick a pattern, with one provider or two |
| `work-loop` | Carry out an order larger than one assignment through several workers |
| `run` | Run one bounded turn, resume it, verify the effects |
| `profiles` | Write a JSON profile and reuse it across run and RPC |
| `contracts` | Interpret the result envelope, typed errors and exit codes |
| `observe` | Watch a `due run` through content-limited traces |
| `mcp` | Configure a stdio MCP client to manage workers (requires `mcp-stdio`, enabled by default) |
| `repl` | Use Due's MCP tools in a terminal on Unix (requires `mcp-stdio` and a separate installation of mcp-repl) |
| `rpc` | Write a raw stdio JSON-RPC client (requires the opt-in `rpc` feature) |

Load only what the task needs.

## Choose a mode

| Need | Use |
| --- | --- |
| One bounded task, one answer | `due run` (`due skills show run`) |
| Follow-up using saved native context, separate processes | `due run --resume ID` |
| Run turns and browse sessions interactively in a terminal | `due repl` on Unix if this build includes `mcp-stdio` and mcp-repl is installed (guide `repl`) |
| An MCP client starts workers, follows up, reads items, or replies to approvals | `due mcp` (guide `mcp`) |
| Your own program drives a resident session in any language | `due rpc` with the opt-in `rpc` feature (`due skills show rpc`) |

Choose the mode that fits the assignment. A resident session supports ongoing
observation and caller-owned follow-up decisions. `due run` is one foreground
invocation; the caller and the OS own concurrency, scheduling and retries.
`due rpc` holds one session and one active turn per Due process.

Due is useful with either provider alone; a fresh session of the same provider
is a valid independent reviewer. For patterns such as review and revise,
independent assignments, structured extraction, embedding Due in a program, and
when direct work or the provider's interactive CLI is simpler, read
`due skills show use-cases`. It also lists session lifecycle support by surface
and links to a runnable, provider-free author/reviewer example.

## Get started

Provider-free checks first. None of these starts a provider:

```sh
due --version
due run --help
due run --provider codex -p 'Say hello' --dry-run --output json
```

Expect `status: "planned"`. A dry run validates the merged request, the working
directory and schema JSON. It does not check login, model availability or the
provider's own option support.

Then one real turn. Send the prompt on stdin and ask for the result envelope:

```sh
due run --provider claude --cwd "$PWD" --stdin --output json <<'PROMPT'
Read README.md and summarize the project in three sentences. Do not change files.
PROMPT
```

State the deliverable, working directory, allowed changes and stopping point in
the prompt. After it returns, check the exit status, `status`, and the real
artifacts or diff yourself. Next: `due skills show run` and
`due skills show contracts`.

## Set up

- Install and authenticate the provider CLI (`claude` or `codex`) in the host
  that launches Due. For launch failures, compare both commands from the same
  command tool.
- `due plugin install --dry-run` previews installing the bundled agent plugin;
  `due plugin install` applies it (`--host claude` or `--host codex` for one
  host). `due plugin status` reports where it is installed and at which version;
  `due plugin uninstall` removes it. None of them starts model work or changes
  permissions or credentials.
- Reusable settings live in JSON profiles you own: `due skills show profiles`.

## Give workers consistent instructions

Start in the checkout that contains the project's instructions. Each provider
uses its normal rules to discover repository instructions and settings there.
For MCP, the server's working directory selects that checkout. Codex also loads
the account's global `$CODEX_HOME/AGENTS.md`; see Troubleshooting.

Keep reusable working preferences in a file you control. Compose that text
with the assignment when you launch a fresh worker. Include the task's
deliverable, allowed changes, and acceptance check. This gives both providers
the same explicit instructions, even when their native configuration differs.

Set `work_style`, `task`, `profile`, and `workspace` to paths you manage.
The first two files supply the prompt. The JSON profile selects the provider
and execution settings.

```sh
{
  printf '%s\n' 'Working instructions'
  cat "$work_style"
  printf '\n\n%s\n' 'Assignment'
  cat "$task"
} | due run --request "$profile" --cwd "$workspace" --stdin --output json
```

Compose the same prompt in a resident client. Pass it to the `prompt` field of
RPC `turn.start` or the `prompt` field of MCP `spawn`. On a follow-up, state any
changed instructions in the new prompt.
See `due skills show profiles` for execution settings.

## Troubleshooting

Preserve the result, stderr, any trace file and partial edits before a follow-up.
Do not retry automatically; failure, timeout and cancellation do not roll back
changes.

| Symptom | First checks |
| --- | --- |
| `due` not found | PATH of the shell that launched the agent; `command -v due` |
| Exit 127 | The provider executable is missing or not on PATH; `--binary PATH` selects one |
| Exit 2, `invalid_input` | Flag conflicts, bad profile JSON, empty prompt; `--dry-run` shows the merge |
| `authentication` error | Run the provider CLI directly in the normal host; a sandbox-only "not logged in" is not proof of expiry. Login is the human's step; never copy credentials |
| Claude Desktop child reports `ECONNREFUSED` or waits without a reply | Compare direct Claude and Due through the same Bash tool with the same executable, options and host policy. A Code-tab terminal is a separate control |
| Exit 124 | `--timeout` elapsed; it is absolute and not extended by activity |
| Exit 130 | Cancelled by SIGINT, SIGTERM or SIGHUP |
| Task command denied | Native permissions blocked it; report the check as blocked rather than widening grants |
| Claude allowlist denial | Workers use account settings/hooks; allowlists must match hook rewrites. In `due run`, `permission_denials` names the denied tool. Allow only assignment-permitted commands as run |
| Codex worker follows instructions absent from the assignment | Codex loads the account's global `$CODEX_HOME/AGENTS.md` into every run, delegated ones included (seen on codex-cli 0.165). Read it. If it tells the agent to read another file that the sandbox blocks, a command that chains that read with the task command can fail, for example `git diff` in a review |
| Resume fails | Wrong provider, wrong workspace, or a session that was ephemeral |

Exit codes for `due run`: 0 success or plan, 1 execution failure, 2 invalid
input, 124 timeout, 127 missing executable, 130 cancellation. See
`due skills show contracts`.

## Report a Due problem

When Due itself behaves wrongly or confusingly, capture the command line (without
secrets), exit status, `due --version`, the provider CLI version, and a minimal
sanitized reproduction. Do not include credentials, private task content or raw
provider logs. File an issue only if the user's scope allows it; otherwise hand
over a draft. Inspect partial effects before any follow-up.
