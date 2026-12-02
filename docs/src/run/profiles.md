# Request files and profiles

## JSON requests and profiles

A request file supplies defaults for one invocation. Explicit execution flags
replace its values; omitted flags retain them. This supports both complete tasks
and reusable partial profiles:

```json
{"schema_version":1,"provider":"codex","ephemeral":true}
```

```sh
due run --request examples/profile.json --stdin --output json < task.txt
due run --request examples/profile.json --provider claude -p "Review the diff" \
  --dry-run --output json
due run --request task.json --timeout 30m --output json   # explicit time budget
due run --request task.json --no-ephemeral --resume native-session-id \
  --stdin --output json < follow-up.txt
cat task.json | due run --request - -p "Use this replacement prompt" --output json
```

`due skills show requests` covers the same files for `due run` and raw RPC,
including the narrower native options resident sessions accept.
`due skills show configure` walks through defining a profile set with a user.

Only `schema_version: 1` is required in the file. Supply a provider and a
non-whitespace prompt through the request or CLI flags.
The [request schema](../generated/schemas/request.md) describes the profile's
structural shape; `due schema request` exports the installed version offline.
The [full request](https://github.com/joshrotenberg/due/blob/main/examples/run-request.json) and [profile](https://github.com/joshrotenberg/due/blob/main/examples/profile.json)
are examples.

## Named profiles

Save the same JSON as `review.json` in the profile directory to run the
following commands.

```sh
due run --list-profiles
due run --profile review --stdin --dry-run --output json < task.txt
```

Due selects one directory using the first applicable source below.

1. `DUE_PROFILES_DIR`, when set. Its value must be an absolute path.
2. `$XDG_CONFIG_HOME/due/profiles`, when `XDG_CONFIG_HOME` is set. Its value
   must be an absolute path.
3. `$HOME/.config/due/profiles`, when `HOME` is set to an absolute path.

The first set variable selects the directory even if it does not exist. A
relative or empty value for that variable fails with `invalid_input`. Set
`DUE_PROFILES_DIR` if none of the three variables is set. A missing profile
fails with `invalid_input` (exit 2) and reports the attempted filename and up
to 20 available names from the selected directory.

Names have 1 to 64 ASCII letters, digits, underscores or hyphens. Use the name
without the `.json` extension. Use `--profile=NAME` if the name starts with a
hyphen. Due follows symlinks and requires the target to be a regular file.
`--profile` conflicts with `--request` and uses the same schema, merge rules
and validation. Relative `cwd` and `schema` paths resolve from the caller's
directory.

`--list-profiles` prints the directory followed by sorted names, one per line.
With `--output json` it prints an object such as
`{"dir":"/home/me/.config/due/profiles","profiles":["review"]}`. A missing or
empty directory produces an empty list. Listing accepts only `--output` and
starts no provider.

A named profile appears as `invocation.profile` in the JSON dry-run plan,
`profile: NAME` in the text plan, and `profile` on the `run_started` trace
record. For execution results, see `provenance.requested` for the resolved model
and effort.

| Field | Accepted final value or default |
| --- | --- |
| `provider` | `claude` or `codex`; may be omitted but cannot be null. |
| `prompt` | Non-whitespace literal string; may be omitted but cannot be null. |
| `instructions` | Optional non-blank string for `due run`, at most 1 MiB of UTF-8 less 3 bytes, so the separator and a prompt still fit. RPC session profiles reject this field. |
| `model` | Nonempty native model string; omitted or null keeps the provider default. |
| `effort` | `low`, `medium`, `high`, or null. |
| `access` | `read` or `edit`, for `due run` only. Remove the field from the profile to clear it. |
| `net` | Boolean, default false. True enables networking and requires a merged access mode. |
| `env_mode` | `filter` (default) or `allowlist`, for `due run` only. An explicit value requires a merged access mode. `--env-mode` overrides it. |
| `env` | Array of caller variable names to pass through, default empty. Requires a merged access mode. Repeated `--env NAME` replaces the entire list. |
| `cwd` | Working directory string or null; defaults to the caller's directory. |
| `timeout` | Positive duration string such as `30s` or `5m`, or null for no deadline. Omitting `--timeout` inherits it. |
| `schema` | Answer-schema filename string or null. |
| `resume` | Nonempty native session ID string or null. |
| `resume_check` | `enforce` (default), `require`, or `skip`. Applies when a resume ID is supplied. |
| `ephemeral` | Boolean, default false; true conflicts with a non-null `resume`. |
| `native_args` | Ordered array of strings, default empty. |

Unknown or duplicate keys, unsupported versions, malformed JSON, and wrong JSON
types fail before merging, even if a flag would replace the field. The names in
a request's `env` list are also checked before merging: an empty name, a name
containing `=` or NUL, a calling-session marker, a Claude model or effort
override, or a variable Due sets fails even when `--env` replaces the list or
`--no-env` clears it. The `--net` exclusions for `TMUX`, `TMUX_PANE` and
`SSH_AUTH_SOCK` apply to the merged list only. Other semantic checks apply
after merging. For example, `--timeout 2m` can replace a profile's
invalid duration string. The request schema therefore documents structure;
`--dry-run` also validates the resolved task. Duration parsing is not approximated
with a schema regex.

`--ephemeral` and `--no-ephemeral` explicitly override the profile's boolean.
`--resume-check` or `--no-resume-check` overrides the profile's `resume_check`
policy and requires a resume ID after merging. The profile field may be set
without a resume ID to supply a policy for future resumes with the profile.
`--net` sets `net` to `true` for the run. `--no-net` sets it to `false`.
The two flags conflict.
Native arguments after `--` replace the **entire** `native_args` list; they do not
append. `--clear-native-args` provides an empty replacement. A bare `--` inherits
the list. Replacement removes permission grants and restrictions too; supply the
complete intended list if replacing it. Switching providers keeps inherited
policy and other values, which must remain valid for the selected provider;
Due does not silently discard options.

Repeated `--env NAME` flags replace the entire `env` list. Use `--no-env` to
clear it for one run. The two options conflict. With neither option, the run
inherits the profile's list. To use native access defaults, omit `access`
and `env_mode` from the profile and clear any pass-through or network grants.

`--prompt` or `--stdin` replaces the profile prompt. `--editor` uses it as
the initial text. `--request -` reads all stdin as JSON and can be combined
with `--prompt` or `--editor`.

Use `instructions` for standing guidance shared by all tasks using the
profile. Due sends it before the final prompt, inserting two newline bytes
between the two strings. The complete input must fit in 1 MiB. The editor
shows the request prompt as its initial text and Due adds the instructions
after editing. Use `--no-instructions` to skip them for one run.
The JSON dry-run plan and `prompt_ready` trace record report
`instructions_bytes` when instructions are applied. The plan's `stdin_bytes`
and the trace's `prompt_bytes` count the complete input. Due does not copy the
instruction text into results or traces, but provider output can quote it.

Request `cwd` and `schema` paths resolve from the caller's directory, not the
request file's directory. Native argument paths follow the native CLI's rules.
`schema` names the model-answer schema, distinct from Due's request schema.

`--output`, `--dry-run`, `--binary`, and tracing flags are local CLI controls,
not request fields. Output still defaults to text. Request intake errors in JSON
mode use the result envelope with `provider: null`, `error.kind: invalid_input`,
and exit 2. After resolution, runtime errors identify the selected provider.
Clap syntax errors use stderr and exit 2. Intake precedes tracing, so intake
failures may create no log. With `--trace=json`, Due reports intake failures
as `run_error` JSON lines on stderr. `--editor` uses `editor_run_error` for
its notices. Without JSON tracing, Due prints plain-text intake diagnostics.

## A calling-agent workflow

Save a bounded assignment as `task.txt`, choose a fresh trace path, then validate
and execute the same merged input:

```sh
due run --request examples/profile.json --stdin --dry-run --output json \
  < task.txt > plan.json
due run --request examples/profile.json --stdin --output json \
  --trace --trace-file run.jsonl < task.txt > result.json
run_status=$?
due trace summarize run.jsonl --output json > trace-summary.json
# Retain run_status alongside result.json; the summarizer has its own exit status.
```

Inspect the run exit/status first. If the task requests structured data, check
`structured_output_present` and independently validate `structured_output` against
the answer schema. Then inspect the actual diff/artifacts and run the relevant
checks. The trace explains observed activity; neither it nor a successful answer
proves the changes are correct. A reviewer is a separate explicit Due invocation
with its own prompt, result, and trace. The caller owns any follow-up or repair.
