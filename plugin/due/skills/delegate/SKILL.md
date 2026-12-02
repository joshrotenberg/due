---
name: delegate
description: Use when delegating one bounded assignment to Claude Code or Codex and checking its result.
metadata:
  kind: tool
---

# Delegate with Due

State the workspace, inputs, deliverables, permitted changes and stopping
condition in the prompt. The worker starts with its own conversation and provider
settings. Carry the user's authorization into the assignment and check the result
against the requested artifacts.

Before `run` or `spawn`, size the assignment and choose effort and a model tier:

| Assignment | Effort | Model tier |
| --- | --- | --- |
| Mechanical: rename, summarize a file, run a known command | `low` | fast |
| Bounded change with a clear spec and tests | `medium` | standard |
| Ambiguous: unknown cause, design, cross-cutting change | `high` | strongest |
| Review of another worker's change | `medium` or `high` | another provider when available, else strongest |

Start at the sized tier and raise effort or the tier after a failure, rather
than starting high. The operator maps tiers to models. For `due run`, use
one request file per tier. Pass its path with `--request FILE` or use the
tier as a profile name, for example `--profile standard`. A profile can carry
standing instructions for `due run`. `configure/SKILL.md` builds a profile
set with the user. For `spawn`, use one entry per tier in
a `due mcp --profiles` catalog. Without a mapping, set only `effort` (MCP
`run` or `--effort`) and leave the model to the provider default. `spawn`
without a catalog uses provider defaults.
Record the choice with the assignment so it can be compared with
`provenance.requested`, `provenance.configured` and `provenance.cli` in
the result.

When the host offers the Due MCP `run` tool, call it for one turn. For example:

```json
{"provider":"codex","prompt":"Read README.md and summarize the installation steps.","access":"read"}
```

- Choose `claude` or `codex` for `provider`. The provider must be installed and
  authenticated where Due runs.
- `read` (default) permits reads and sandboxed commands. `edit` also permits
  changes in the working directory. `inherit` uses the provider's permissions and
  inherited environment. Optional `cwd` must resolve inside the server's working
  directory or to that directory itself.
- MCP `run` defaults to 30 minutes. For a longer turn, pass `timeout_ms` in
  milliseconds, up to 14400000 (4 hours). The host may move a long call to the
  background. Collect its result when it finishes.
- Read `status`, the answer and any error in the result. A direct run returns no
  run reference and needs no release. Pass its native `session_id` as `resume` on
  a later `run` with the same provider and workspace to continue persisted
  history.
- For a provider-native answer schema use the CLI fallback with
  `--schema FILE --output json`. MCP `run` has no schema input. Validate the
  returned `structured_output` against the requested schema before using it.

For multi-turn work, live items or approval replies, call `spawn` with a prompt
and provider. It defaults to `access: read`. Use `edit` to allow changes within
the working directory. Use `inherit` to select provider default permissions
and inherit the server environment after calling-session markers are removed.
On a server with named profiles, pass `profile` and `prompt` to use the
profile's access. Follow-ups keep that access. Keep the run and session
references. Call `wait` with the run in `runs`, then `inspect` for the result or
a pending interaction. An expired wait leaves the worker active. Use `read_items`
on the session for progress and `respond` with the exact interaction and
authorized response. After settlement, collect the result, then use `follow_up`
on the idle session for another turn or `release_session` when finished.
`release_run` frees a finished run slot while keeping the worker.

When the tools are unavailable, run
`due run --provider codex --access read --cwd . -p 'Summarize README.md' --output json`.
Select the assignment's provider and access. Use `--resume ID` for a saved
follow-up. Check the exit code, result status and actual effects even after
failure or timeout. If an earlier call may have started the work, resolve its
outcome before retrying.

## References

File paths are relative to the skills root, the plugin's `skills/` directory.
For a path `PATH`, use `due skills show PATH` in the CLI or `skill://due/PATH`
over MCP.

- `delegate/references/run.md` covers CLI flags, saved sessions and execution limits.
- `delegate/references/resident.md` shows where to find an approval token and how to
  reply for each provider.
- `configure/references/requests.md` covers request files, named profiles and
  overrides. `configure/SKILL.md` covers access, environment and plugin options.
- `delegate/references/contracts.md` describes structured answers and typed failures.
- `delegate/references/observe.md` covers progress traces and cancellation.
- `delegate/references/use-cases.md` compares session lifecycles and assignment types.
