---
description: Read when writing a request file or named profile, checking precedence, or checking which permissions a profile grants.
---

# Write and reuse request files and profiles

A request file is a version-1 JSON file you own. A named profile is the same
file saved as `NAME.json` in the profile directory. Use either in a one-shot
run or a raw RPC resident session:

- `due run --profile NAME` loads `NAME.json` from the selected profile directory.
- `due run --request FILE` takes an explicit path.
- `session.open` takes `"request": "FILE"` in a raw `due rpc` client.

## Named profiles

Due checks `DUE_PROFILES_DIR`, then `$XDG_CONFIG_HOME/due/profiles`, then
`$HOME/.config/due/profiles`, and uses the first configured location, even
if the directory does not exist. The selected base variable must be
absolute; a relative or empty value fails with `invalid_input`. Set
`DUE_PROFILES_DIR` if none is set. Due has no other configuration store.

Names use 1 to 64 ASCII letters, digits, underscores or hyphens, without the
`.json` extension. Use `--profile=NAME` for a leading hyphen. Due follows
symlinks and requires regular files. `--profile` and `--request` conflict and
share the same schema, merge rules and validation. A missing profile exits 2
and reports the attempted filename and up to 20 available names.

```sh
due run --list-profiles
due run --list-profiles --output json
```

The listing prints the selected directory, then sorted names one per line.
JSON output is `{"dir": "...", "profiles": [...]}`. A missing or empty
directory gives an empty list. Listing accepts only `--output` and starts no
provider. A selected profile appears as `invocation.profile` in the JSON
dry-run plan, `profile: NAME` in the text plan, and `profile` on the
`run_started` trace record.

Omit permission options to use the provider's ordinary user, project and
managed settings for the worker. Profiles do not copy the calling session's
effective permission mode or temporary grants. Add native controls only when
the assignment calls for them.

Keep profiles in a caller-owned location. If a profile carries permission
settings, store it outside every directory the worker can write, so the worker
cannot edit its own limits.

## Fields

Only `"schema_version": 1` is required in the file. Unknown or duplicate keys,
wrong JSON types, malformed JSON and unsupported versions are rejected, even if a
flag or parameter would have replaced the field.

| Field | Value |
| --- | --- |
| `provider` | `claude` or `codex` (never null) |
| `prompt` | Literal string (never null). RPC rejects this profile field and takes prompts on turns |
| `instructions` | Non-blank standing instructions for `due run`, at most 1 MiB of UTF-8. RPC rejects this field |
| `model` | Nonempty native model string, or null for the provider default |
| `effort` | `low`, `medium`, `high`, or null |
| `access` | `read` or `edit` for `due run`. Resident sessions reject this field |
| `net` | Boolean for `due run`, default false. True requires a merged access mode |
| `env_mode` | `filter` (default) or `allowlist`, for `due run` only. An explicit value requires a merged access mode |
| `env` | Array of caller variable names to pass through with a merged access mode |
| `cwd` | Directory string or null |
| `timeout` | Positive duration such as `30s` or `5m`, or null for no deadline |
| `schema` | Answer-schema file path, or null. Used by `due run` only; RPC rejects a non-null value |
| `resume` | Nonempty native session ID, or null |
| `resume_check` | `enforce` (default), `require`, or `skip`. Applies to resumes with `due run`. Resident sessions reject this field |
| `ephemeral` | Boolean, default false. True conflicts with a non-null `resume` |
| `native_args` | Ordered array of strings, default empty |

`due schema request` prints the installed structural schema. A partial profile is
normal:

```json
{"schema_version":1,"provider":"codex","effort":"medium","ephemeral":false}
```

## Precedence

Highest to lowest, per field: an explicit flag or parameter, then the profile
file, then the default. Omission inherits; nothing is merged key by key inside
`native_args`.

| Surface | Override source | Clearing a profile value |
| --- | --- | --- |
| `due run` | CLI flags (`--provider`, `--model`, `--effort`, `--access`, `--cwd`, `--timeout`, `--schema`, `--resume`, `--prompt`/`--stdin`) | Remove the field or use null where accepted; `--no-ephemeral` overrides `ephemeral: true`; `--clear-native-args` empties the list |
| `due rpc` | Named parameters of `session.open` | Pass `null` for `model`, `effort`, `cwd`, `timeout`, `resume`; `"ephemeral": false`; `"native_args": []` |

## Standing instructions

`instructions` holds guidance shared by every task run with the profile.
Due prepends it to the final prompt, with a blank line between them. The
combined input must fit in 1 MiB. With `--editor`, only the request `prompt`
is shown initially, and the instructions are added after editing. Use
`--no-instructions` to skip them for one run. The JSON dry-run plan and the
`prompt_ready` trace record report `instructions_bytes` when instructions
apply, and `stdin_bytes` or `prompt_bytes` count the complete input. Due does
not copy the text into results or traces, but provider output can quote it.
RPC session profiles reject the field.

## Other overrides

Set `resume_check` with or without a `resume` ID in the profile.
`--resume-check` and `--no-resume-check` both override it and require a resume
ID after merging. They conflict.

`due run`'s timeout is an absolute limit from provider start. A profile
`timeout` applies whenever `--timeout` is omitted. For RPC sessions, it sets
a per-turn deadline.

In a resident session, expiry also fails the native session: the `timed_out`
turn result is followed by `session_failed`, and another turn on that handle is
rejected. Close the failed handle before opening another session. Resume
requires saved, non-ephemeral native history; otherwise start fresh. A session's
successful cleanup does not restore usability.

Native arguments replace as a whole list everywhere. Supplying `-- ARGS` to
`due run`, or `native_args` to `session.open`, discards the profile's list,
including any permission grants and restrictions. Copy the complete intended
list when you change one entry.

`--net` sets `net` to true for a one-shot run. `--no-net` sets it to false.
The two flags conflict. Resident sessions reject `net: true`.

`--env-mode` overrides the profile's environment policy. Use `filter` to
select the default policy for a run with access. Resident sessions reject
`env_mode` in profiles.

Repeated `--env NAME` flags replace the entire profile `env` list. Use
`--no-env` to clear it for one run. The two options conflict. With neither
option, the run inherits the profile's list.

Switching `provider` keeps the inherited `native_args` and validates them for the
new provider; Due never silently drops an option. Review inherited policy when
you change provider.

## Paths

- `due run`: `cwd` and `schema` in the file resolve from the caller's current
  directory, not from the profile's directory. `--request -` reads the whole
  document from stdin and cannot be combined with `--stdin`.
- `due rpc`: the `request` path and `cwd` resolve from the directory Due was
  started in. `request: "-"` is rejected because stdin carries RPC. The file must
  be a regular UTF-8 file of at most 1 MiB, read once at open.

Prefer absolute paths in profiles you share between callers.

## Native options per surface

`native_args` carries provider options through unchanged. The surfaces accept
different sets.

`due run` forwards any provider option after the shared ones. Due reserves prompt
transport, output, cwd, session selection, persistence, help and version, and
rejects a native model, effort or schema option when the shared equivalent is set.
Passthrough takes options only, not a command or positional prompt. It is not a
security boundary.

Resident sessions through `due rpc` accept only an audited set, and
reject anything else before the provider starts:

- Codex: `-c` / `--config` with one `key=value` TOML assignment per use. Allowed
  keys: `sandbox_mode`, `approval_policy`, `agents.enabled`,
  `features.multi_agent_v2`, `features.multi_agent`, and
  `sandbox_workspace_write.network_access`, `.writable_roots`,
  `.exclude_slash_tmp`, `.exclude_tmpdir_env_var`.
- Claude: `--allowedTools` / `--allowed-tools`, `--disallowedTools` /
  `--disallowed-tools`, `--permission-mode` and `--tools`, one value each
  (`--tools` also accepts an empty value), plus the switches `--restricted` and
  `--strict-mcp-config`, which take no value. Join several tool patterns with
  commas. Modes: `default`, `acceptEdits`, `plan`, `dontAsk`,
  `bypassPermissions`.

So a profile written for `due run` that uses `--max-turns`,
`--permission-prompts` or other Codex config keys works for `run` but fails to
open a resident session. Keep a separate profile for each surface when needed.
Native permissions stay in force and are not made equivalent between providers.
Do not add bypass modes as a default.

## Examples

For a one-shot review, save the following profile as `review.json`.

```json
{"schema_version":1,"provider":"claude","access":"read"}
```

`due run --request review.json -p 'Review the parser.'` inherits read access.
Use `due run --request review.json --access edit -p 'Fix the parser.'` to allow
working-directory edits. To clear the policy, remove `access` from the file.
The command line can switch between the two modes.

Saved as `review.json` in the profile directory, an illustrative profile
with standing instructions and a deadline:

```json
{
  "schema_version": 1,
  "provider": "codex",
  "effort": "medium",
  "access": "read",
  "timeout": "20m",
  "instructions": "Do not change files. Report each finding with its file and line."
}
```

`due run --profile review --stdin --dry-run --output json < task.txt` shows
the merge, with `invocation.profile` and `instructions_bytes` in the plan.

Codex workspace profile with no extra writable roots, no network and no default
temporary grants. It uses keys accepted by both `due run` and `due rpc`:

```json
{
  "schema_version": 1,
  "provider": "codex",
  "ephemeral": false,
  "native_args": [
    "-c", "sandbox_mode=\"workspace-write\"",
    "-c", "approval_policy=\"never\"",
    "-c", "agents.enabled=false",
    "-c", "features.multi_agent_v2=false",
    "-c", "sandbox_workspace_write.network_access=false",
    "-c", "sandbox_workspace_write.writable_roots=[]",
    "-c", "sandbox_workspace_write.exclude_slash_tmp=true",
    "-c", "sandbox_workspace_write.exclude_tmpdir_env_var=true"
  ]
}
```

Keep caller-owned profiles, answer schemas and evidence outside worker-writable
roots. This profile excludes the inherited TMPDIR write grant; commands needing
temporary files may need an explicitly authorized workspace-local TMPDIR on
those commands. Do not export a worker-writable TMPDIR to Due when protecting
its own temporary schema/output files.

It grants workspace edits and sandboxed commands, not a single file. Provider API
access, inherited native rules and managed requirements remain separate.

In a git worktree, `.git` is a file naming the worktree's own git directory,
`<base>/.git/worktrees/<name>`, which holds its index and `HEAD`. Objects and refs
are in the shared `<base>/.git`. Both directories are outside the workspace, so
the profile permits file edits while protecting repository metadata. To commit from a linked worktree, a worker needs write access to both git
directories. Run `git rev-parse --path-format=absolute --git-common-dir --git-dir` in that worktree
to identify them. Supply their absolute paths in
`sandbox_workspace_write.writable_roots` if the assignment permits it. The
common directory contains objects and refs shared by other worktrees.

Claude profile that permits reading and one test command, and
denies anything else that would need approval. Resident sessions require one
comma-joined value per option, as here; check the provider's help for how your
installed Claude CLI parses it:

```json
{
  "schema_version": 1,
  "provider": "claude",
  "native_args": [
    "--permission-mode", "dontAsk",
    "--allowedTools", "Read,Bash(python3 -B -m unittest -v)"
  ]
}
```

The allowlist must match the command as it runs after any hook rewrites it.
For example, a hook that adds a flag could turn `git status` into
`git --no-pager status`. Probe with a one-line `due run` using the profile:
ask the worker to run one allowed command and check that the command ran.
`permission_denials` appears only in `due run` results; when present it names
the denied tool, and a detailed trace can show the Bash input checked if
Claude reported it. Its absence does not prove the command ran, and the trace
does not audit what a hook executed.

A Claude worker limited to file tools and a Bash allowlist of build and test
commands cannot delete a file: the file tools have no delete and `rm` is not
allowed. For an authorized deletion of tracked files, the Claude Bash allowlist
entry `Bash(git rm:*)` permits `git rm`, which also stages the deletion. The
sandbox must permit writes to the worktree and index.

Use the profile from each surface:

```sh
# One-shot: flags override the file, native args after -- replace the whole list.
due run --request /caller-owned/claude.json --cwd "$PWD" --stdin --dry-run --output json < task.txt
due run --request /caller-owned/claude.json --cwd "$PWD" --stdin --output json < task.txt
due run --request /caller-owned/claude.json --stdin --effort high --timeout 30m < task.txt
```

```json
{"jsonrpc":"2.0","id":1,"method":"session.open","params":{"request":"/caller-owned/claude.json","cwd":"/path/to/authorized/project","effort":"high","stream":true}}
```

The RPC success result and its `session_opened` item carry
`resolved_options`: the merged options, canonical cwd and the complete native
argument list. Keep it in your receipt. It records what was requested, not the
provider's effective permissions. Use `due run --dry-run` to inspect a merge
before a one-shot run; there is no dry run for `session.open`.

## Checklist

1. Start from `{"schema_version":1,"provider":"..."}` and add only what you need.
2. If the assignment needs explicit permission settings, use `native_args`.
3. Compare the file with `due schema request`, then preview a `due run` merge
   with `--dry-run --output json`.
4. Check required restrictions with a harmless probe on the actual surface,
   including its cwd and hooks. Resident sessions reject some options that
   `due run` accepts. See `configure/references/providers.md` and the native
   permissions section of `delegate/references/run.md`.
5. See `delegate/references/run.md` and `setup/references/rpc.md` (RPC builds).
