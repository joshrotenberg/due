# Provider options

## Native options

The first `--` separates Due's options from the provider's. Remaining tokens go
directly into the query/exec/resume invocation, after generated options and before
native positionals. Due never evaluates a shell command string.

```sh
due run --provider claude --stdin -- --permission-mode acceptEdits --max-turns 5
due run --provider codex --stdin -- -c 'approval_policy="never"' -c 'sandbox_mode="workspace-write"'

# Provider-only effort values are allowed when the common --effort is absent.
due run --provider claude -p "Review this" -- --effort xhigh
due run --provider codex -p "Review this" -- -c 'model_reasoning_effort="xhigh"'
```

Due reserves prompt transport, output format/final-message destination, cwd,
session selection, persistence, help, and version controls. Use shared options for
those operations. Native model/effort options conflict only when their shared
equivalent is present in the merged task. The same rule applies to common `--schema`
versus Claude `--json-schema` or Codex `--output-schema`. Checks cover aliases,
attached short values, `--flag=value`, and Codex `-c`/`--config` overrides,
including quoted TOML keys.

Passthrough accepts options, not another prompt or command. A second `--`, a bare
leading operand, or an unexpected extra positional is rejected. Known native
options consume their normal values, including flag-looking values for a required
single-value option:

```sh
due run --provider claude -p "Summarize" -- --system-prompt '-respect input'
```

Unknown options may consume one ordinary separated value. Use `--new-option=value`
when that value starts with a hyphen; use repeated or attached options for new
multi-value syntax. Due cannot infer the arity of every future provider option,
so the native CLI owns remaining syntax and compatibility checks. Passthrough
validation is not a security boundary. Native settings files and profiles can
also affect execution. Permissions, tools, MCP configuration, schemas, and budget
controls remain provider-specific; Due does not claim equivalent policy behavior.

### Unattended Codex permissions

For unattended local work, combine a writable workspace sandbox with approval
policy `never`. This permits sandboxed edits and tests while rejecting requests
for additional approval. It is a workspace boundary, not Claude's exact-command
or individual-file allowlist. The prompt still defines the task's narrower scope;
independently verify which files changed.

The reusable [Codex workspace profile](https://github.com/joshrotenberg/due/blob/main/examples/codex-workspace-profile.json)
sets `sandbox_mode="workspace-write"`, `approval_policy="never"`,
`agents.enabled=false`, `features.multi_agent_v2=false`, and these
`sandbox_workspace_write` values:
`network_access=false`, `writable_roots=[]`, `exclude_slash_tmp=true`, and
`exclude_tmpdir_env_var=true`. All eight settings are native `-c` overrides. The explicit v2 disable closes
the precedence exception in the [versioned native control audit](../internals/native-control-audit.md).
`ephemeral: false` allows persistence; the profile contains no task-specific
cwd, prompt, session, answer schema, model, effort, deadline, or credentials.

This requests no additional writable roots or usual `/tmp` and `$TMPDIR` write
grants. Choose a trusted, authorized Git checkout as `--cwd`. If the task's tests
need temporary files, instruct those test commands to use a workspace-local
directory, for example `TMPDIR="$PWD/test-tmp" python3 -m unittest` from the task
cwd. Do not export workspace-local `TMPDIR` to Due itself: its temporary schema
snapshot and final-message file must stay outside every worker writable root.
Other writable locations require explicit authorization.
Workspace-write does not restrict all reads to that directory. Network restrictions
here apply to sandboxed commands; the provider's model connection and connected
tools have separate controls. Inherited native execution rules and managed policy
still apply. Disabling built-in agents does not prevent every subprocess launch.
Do not add bypass flags or enable network access just to make a denied check pass.
See the [native sandbox guide](https://learn.chatgpt.com/docs/sandboxing) and
[configuration reference](https://learn.chatgpt.com/docs/config-file/config-reference).

Due forwards these settings; it does not independently enforce or validate the
sandbox. A dry run checks the merged request and Due's reserved-option conflicts,
not native CLI capability or the host's effective policy. In particular, a dry
run can succeed with `--sandbox workspace-write` even though native
`codex exec resume` rejects that option. Due does not strip incompatible flags
or weaken permissions to make a run pass.
Verify each machine with a disposable task and harmless negative controls:
observe an actual denied write outside the writable roots, then independently
check the target is unchanged. A worker declining to attempt the write does not
by itself demonstrate sandbox enforcement. Record denied checks separately from
execution status: the agent can finish successfully after an expected denial.

In the profile acceptance below, Due's trace omitted the denied write as a failed
activity (known issue #6). The caller matched the actual `PermissionError` in
native session tool output and checked unchanged canaries. This batch did not
inspect raw native `exec --json` before parsing, so it does not establish where
the event was lost. Zero failed activities or zero dropped trace records does
not prove that no permissions were denied. A later [correlated capture](../internals/native-trace-evidence.md)
reproduced one inline-command omission in native stdout before Due parsing,
while separate script controls emitted failures correctly.

### Reusable Codex workspace profile

Use the same [version 1 profile](https://github.com/joshrotenberg/due/blob/main/examples/codex-workspace-profile.json) for
both commands below. Codex CLI **0.162.0** exposes `-c/--config` on `exec` and
`exec resume`, but `--sandbox` only on `exec`.

Caller live acceptance with installed Due **0.1.0**, Codex **0.162.0**, and
**macOS 27 arm64** used the earlier seven-setting profile for two same-workspace turns
with new prompts and separate results/traces, supplying the answer schema per turn. The native session ID stayed
the same, and the follow-up recalled a token absent from its prompt. Receipt edits
and unit tests passed in both turns. One outside write per turn raised a native
`PermissionError`; both canaries remained unchanged. The 18/19-record traces were
contiguous and complete with no reported drops, subject to the denial gap above.
Native contexts recorded workspace-write, approval `never`, networking disabled,
and both excluded temporary-directory grants true. All seven original requested settings
were forwarded, but the native record did not expose `agents.enabled` or explicit
`writable_roots`: their effective values were not independently confirmed.
No delegation was observed; that does not confirm effective agent disabling.
The profile now additionally disables `features.multi_agent_v2`, which takes
precedence over `agents.enabled` in published Codex 0.162.0 source. The revised
eight-setting profile was accepted in fresh/resumed 0.162.0 trace probes with
workspace writes and denied outside controls; this does not establish a runtime
tool inventory. See [the control audit](../internals/native-control-audit.md) and
[the correlated trace evidence](../internals/native-trace-evidence.md).

This establishes CLI acceptance and observed effects on that version and host,
not a security guarantee for every system. Confirm settings in native effective
context where available and report unsupported or unexposed settings rather than
silently removing them. Automated fake-provider tests establish only Due's routing
and result/trace contracts; actual history continuity was checked separately above.

The following shell recipe uses `jq`. Replace the paths with an existing
authorized Git checkout and protected caller-owned copies of this profile and
answer schema, outside every worker writable root. Prepare `first-task.txt` and
`follow-up.txt` with separate bounded assignments in the caller-owned
`input_root`, outside every worker writable root.
Keep both turns in that same workspace; cross-workspace resume has not been
established. Paths in a request profile resolve from the caller's directory,
not the profile directory. Absolute paths here avoid that ambiguity. Codex's
normal Git-repository/trust check remains enabled; initialize an authorized
disposable Git repository first when using a new smoke workspace. The Git
preflight below does not override native trust rules. Do not add
`--skip-git-repo-check` automatically. Any authorized new native option belongs
in a copy of the profile's **complete** `native_args` list: passing it alone
after `--` replaces all eight settings.

Use a canonical workspace path (`pwd -P`) for native grants. An outer host that
rejects symlinked writable roots before process creation needs a supported host
workspace/permission correction; changing this profile cannot fix that launch
failure. See [troubleshooting](../troubleshooting.md).

Choose an existing, caller-writable `artifact_root` outside every worker writable
root. Each Due invocation below sets its own `TMPDIR` to the protected artifact
directory, keeping schema snapshots and final-message files outside those roots.
This per-command environment value does not widen worker grants: the profile
excludes the `TMPDIR` write grant. Keep caller-owned profiles, schemas and prompts
outside worker writable roots too. Set test-command temporary paths inside the
workspace separately; do not export that path to Due. Worker commands inherit
the protected `TMPDIR` and cannot write there, so set a workspace-local `TMPDIR`
on any command that needs temporary files, including tests.

```sh
input_root=/absolute/path/to/caller-owned-inputs
profile="$input_root/codex-workspace-profile.json"
answer_schema="$input_root/answer.schema.json"
workspace=/absolute/path/to/authorized-git-checkout
artifact_root=/absolute/path/to/caller-owned-artifacts-outside-workspace
workspace=$(cd "$workspace" && pwd -P) || exit 1
git -C "$workspace" rev-parse --git-dir > /dev/null || exit 1
artifacts=$(mktemp -d "$artifact_root/due-run.XXXXXX") || exit 1
mkdir -p "$workspace/test-tmp" || exit 1

fresh_status=0
TMPDIR="$artifacts" due run --request "$profile" --cwd "$workspace" --stdin --output json \
  --schema "$answer_schema" --trace --trace-file "$artifacts/fresh.jsonl" \
  < "$input_root/first-task.txt" > "$artifacts/fresh.result.json" || fresh_status=$?
printf '%s\n' "$fresh_status" > "$artifacts/fresh.exit"
[ "$fresh_status" -eq 0 ] || exit "$fresh_status"
```

Before continuing, the calling agent independently validates `structured_output`
against `answer_schema` and checks the intended task, actual cwd, permissions,
and effects. Use observed checks and artifacts; a native session record is
optional extra evidence when accessible. Report missing evidence or denied
checks without claiming they passed. These are caller-owned checks, which can
be automated within existing authorization; no human approval or manual ID paste
is required. Due does not independently validate the answer or effective policy.

After those checks, the next block selects the ID from this fresh result only,
checks its run ID against every trace record, and matches all emitted session
IDs. This trace-enabled recipe requires a `session_started` marker and completed
trace; if either is missing, investigate before follow-up. It then sets
`verified_session_id` programmatically. Due neither selects the last session
nor manages a separate session database.

```sh
session_id=$(jq -er '
  select(.provider == "codex" and .status == "succeeded" and
         .structured_output_present == true) |
  .session_id | select(type == "string" and length > 0)
' "$artifacts/fresh.result.json") || exit 1
run_id=$(jq -er '.run_id | select(type == "string" and length > 0)' \
  "$artifacts/fresh.result.json") || exit 1
jq -es --arg run "$run_id" --arg id "$session_id" '
  length > 0 and .[0].event == "run_started" and
  .[-1].event == "run_finished" and .[-1].status == "succeeded" and
  .[-1].exit_code == 0 and
  all(.[]; .run_id == $run and .provider == "codex") and
  any(.[]; .event == "session_started") and
  all(.[] | select(.event == "session_started" or has("session_id"));
      .session_id == $id)
' "$artifacts/fresh.jsonl" > /dev/null || exit 1
verified_session_id=$session_id
printf '%s\n' "$verified_session_id" > "$artifacts/native-session-id.txt"
resume_status=0
TMPDIR="$artifacts" due run --request "$profile" --cwd "$workspace" --resume "$verified_session_id" \
  --stdin --output json --schema "$answer_schema" \
  --trace --trace-file "$artifacts/resumed.jsonl" \
  < "$input_root/follow-up.txt" > "$artifacts/resumed.result.json" || resume_status=$?
printf '%s\n' "$resume_status" > "$artifacts/resumed.exit"
[ "$resume_status" -eq 0 ] || exit "$resume_status"
jq -e --arg id "$verified_session_id" '
  .provider == "codex" and .status == "succeeded" and
  .structured_output_present == true and .session_id == $id
' "$artifacts/resumed.result.json" > /dev/null || exit 1
```

The profile stays unchanged and no arguments after `--` replace its grants.
Each invocation supplies its own prompt, schema, cwd, result, and fresh trace
path; the second adds only an explicit native resume ID. Save each execution
status before running `due trace summarize` or an independent answer validator,
which have their own exit codes. Require `structured_output_present`, validate
`structured_output` against the supplied schema, and inspect effects separately:
`answer_schema_validation: "not_performed"` is not a validation pass. Inspect
resumed native cwd/permissions as well; successful execution does not prove a
denied check ran or passed. Report blocked checks as blocked and preserve the
policy, including inherited denials.

### Unattended Claude permissions

With `due run --access read` or `--access edit`, Due carries Claude Code's
`permissions.deny` entries into its generated settings. Claude gives a matching
deny precedence over Due's tool grants. Due checks the following settings files.

* `$CLAUDE_CONFIG_DIR/settings.json`, defaulting to `~/.claude/settings.json`.
* `.claude/settings.json` and `.claude/settings.local.json` in the run's working
  directory and at its repository root when those directories differ.
* `/Library/Application Support/ClaudeCode/managed-settings.json` on macOS or
  `/etc/claude-code/managed-settings.json` on Linux. Due then reads non-hidden
  `*.json` files from the adjacent `managed-settings.d/`, in filename order.
  Drop-ins also apply when the main managed file is absent.

In a file-tool rule such as `Read(/secrets/**)`, a single leading slash is
relative to the settings scope. Due anchors user rules at the Claude config
directory. Project and local rules use the directory containing their `.claude`
folder. Managed rules use the run's working directory. When settings scopes
share a file, Due reads it once and gives user scope priority. Claude interprets `//` as the
filesystem root and `~/` as the user's home. Shell rules retain their command
patterns.

The JSON result's `deny_files` entries give each applied path and rule count.
Text dry runs list the files. Text runs warn on stderr for each skipped file.
Pilot applies the same rules and reports applied and skipped files on stderr.

User, project and local files must belong to the caller. Managed files and the
drop-in directory must belong to root or the caller and must have no group or
world write permission. Due skips symlinked files and settings directories
and reports the reason for each skip. A malformed or unreadable settings file stops the
run. Due also refuses files over 8 MiB or generated settings that would exceed
128 KiB including the argument terminator. Dry runs perform the same checks
and hide the settings argument when it contains inherited rules.

Codex uses its own native execution rules. The Codex profile above inherits
native rules and managed policy. With a Due access mode, `codex exec` receives
`--ignore-rules` and `--ignore-user-config`.

`--tools` controls which built-in tools Claude can call; it does not approve their use.
`acceptEdits` permits file edits, but shell commands such as tests still need an
allow rule. Due forwards these native settings and does not answer approval
requests.

For a bounded repair to `receipt.py` with Python unit tests, use a partial profile:

```json
{
  "schema_version": 1,
  "provider": "claude",
  "ephemeral": true,
  "native_args": [
    "--permission-mode", "dontAsk",
    "--permission-prompts", "none",
    "--tools", "Read,Edit,Bash",
    "--allowedTools", "Edit(/receipt.py)", "Bash(python3 -B -m unittest -v)"
  ]
}
```

Save as `claude-profile.json`, then supply the repository and assignment:

```sh
due run --request claude-profile.json --cwd /path/to/repo --stdin \
  --output json --trace --trace-file run.jsonl < task.txt > result.json
```

Adapt the file and command grants to the authorized task. Tell the worker to run
that exact test command from the supplied cwd, without wrappers or redirects.
In CLI permission rules, `/receipt.py` is anchored to Claude's starting directory
(Due's `--cwd`), not the filesystem root. Quote each rule when passing it through
the shell. Arguments after `--` replace a profile's **whole** native argument list.

`dontAsk` denies actions that would need approval; ordinary permitted reads and
inherited allows still apply. Matching deny and ask rules are evaluated against
the input Claude checks. A PreToolUse hook can rewrite that input before
matching, so test any required block with the actual worker settings and a
harmless command. A Due dry run previews arguments only. See
`due skills show run` for the permission probe and denial evidence.
`--permission-prompts none` also tells Claude nobody can answer prompts or approve
retries; it requires Claude Code 2.1.259 or later. Check the installed native CLI
before reusing a profile on another machine. See Claude's
[permission rules](https://code.claude.com/docs/en/permissions) and
[unattended-run guidance](https://code.claude.com/docs/en/headless#turn-off-permission-prompts-in-unattended-runs).

These grants supplement native policy; they are not an isolated sandbox. An
approved test command executes repository code with the process's existing
filesystem/network restrictions. Only grant commands appropriate to that task.
No global settings changes or permission bypass flags are needed.

Inspect the result envelope and actual effects after the run. A successful Due
execution can still contain blocked tests: require the expected checks to have
run, validate their reported result, and independently inspect the diff and tests.
If permission is denied, report the partial outcome instead of changing policy
or retrying automatically. A dry run validates Due's invocation, not Claude's
permission decisions.
