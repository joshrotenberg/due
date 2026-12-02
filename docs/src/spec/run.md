# One-shot run

`due run` executes one foreground provider turn and returns one result. This
page specifies how the request is assembled, validated and turned into a
provider invocation. Process handling is in [lifecycle](lifecycle.md), the
access policy in [access](access.md), and the output in [results](results.md)
and [traces](traces.md).

## Request model

A run is defined by the fields below. Execution fields can come from the
command line or from a request file. Control fields exist only on the command
line.

| Field | CLI option | Request key | Type | Default |
| --- | --- | --- | --- | --- |
| Provider | `--provider claude\|codex` | `provider` | string | none, required |
| Prompt | `-p`, `--prompt TEXT`, `--stdin`, `--editor` | `prompt` | string | none, required |
| Model | `--model ID` | `model` | string or null | provider default |
| Effort | `--effort low\|medium\|high` | `effort` | string or null | provider default |
| Access | `--access read\|edit` | `access` | string | none (inherit) |
| Network | `--net`, `--no-net` | `net` | boolean | `false` |
| Environment policy | `--env-mode filter\|allowlist` | `env_mode` | string | `filter` with access |
| Pass-through names | `--env NAME` (repeatable), `--no-env` | `env` | array of strings | empty |
| Working directory | `-C`, `--cwd DIR` | `cwd` | string or null | caller directory |
| Deadline | `--timeout DURATION` | `timeout` | string or null | none |
| Answer schema | `--schema FILE` | `schema` | string or null | none |
| Resume ID | `--resume ID` | `resume` | string or null | none |
| Ephemeral | `--ephemeral`, `--no-ephemeral` | `ephemeral` | boolean | `false` |
| Native arguments | tokens after `--`, `--clear-native-args` | `native_args` | array of strings | empty |
| Request file | `--request FILE\|-` | none | path | none |
| Named profile | `--profile NAME` | none | name | none |
| List profiles | `--list-profiles` | none | flag | off |
| Skip instructions | `--no-instructions` | none | flag | off |
| Resume check | `--resume-check enforce\|require\|skip`, `--no-resume-check` | `resume_check` | string | `enforce` |
| Output format | `--output text\|json` | none | choice | `text` |
| Result file | `--result-file PATH` | none | path | none |
| Correlation label | `--correlation-id TEXT` | none | string | none |
| Dry run | `--dry-run` | none | flag | off |
| Executable | `--binary PATH` | none | path | provider name on `PATH` |
| Stderr trace | `--trace[=text\|json]` | none | choice | off |
| Trace file | `--trace-file PATH` | none | path | none |
| Heartbeat period | `--trace-interval DURATION` | none | duration | `5s` |
| Trace detail | `--trace-detail` | none | flag | off |

A `DURATION` is one or more `<integer><unit>` terms, optionally separated by
spaces, whose sum is the value. The implementation MUST accept the units `ns`,
`us`, `ms`, `s`, `m`, `h`, `d`, `w`, `M` (30.44 days) and `y` (365.25 days). A
duration MUST be greater than zero and MUST be representable as a deadline on
the platform's monotonic clock.

Current behavior (non-normative): long unit spellings such as `sec`, `min`,
`hours` and `days` are also accepted.

## Command-line syntax

The following rules are checked while parsing arguments. A violation is a
usage error: the message goes to stderr, nothing goes to stdout, and the exit
code is 2, in both output formats.

- `--provider` and one prompt source are required unless `--request`,
  `--profile` or `--list-profiles` is present. At most one of `--prompt`,
  `--stdin` and `--editor` may be given.
- `--request` conflicts with `--profile`.
- `--profile` requires a name. Use `--profile=NAME` for names that start with
  a hyphen.
- `--list-profiles` accepts `--output` and conflicts with all run options
  and native arguments.
- `--resume` conflicts with `--ephemeral`. `--ephemeral` conflicts with
  `--no-ephemeral`.
- `--no-resume-check` is shorthand for `--resume-check skip` and conflicts
  with `--resume-check`.
- `--clear-native-args` conflicts with native arguments after `--`.
- `--trace-detail` requires `--trace` or `--trace-file`.
- `--model` and `--resume` reject an empty value. `--prompt` accepts a value
  that starts with a hyphen.
- `--trace` takes its value only in the `--trace=VALUE` form. Bare `--trace`
  means `text`.
- `--timeout` and `--trace-interval` must be valid durations.

## Request file

`--request FILE` reads a JSON document. `--request -` reads it from stdin and
MUST be rejected when combined with `--stdin`. The document MUST be a single
JSON object with these properties:

- `schema_version` is required and MUST equal `1`.
- Unknown keys, duplicate keys, wrong JSON types and trailing content MUST be
  rejected.
- `provider`, `prompt`, `instructions`, `access`, `env_mode` and
  `resume_check` may be omitted but MUST NOT be `null`.
- `instructions` is a string for CLI request files, including named
  profiles. RPC session profiles MUST reject it. Library callers provide
  their own composed prompt through the existing execution API.
- `model`, `effort`, `cwd`, `timeout`, `schema` and `resume` may be `null`,
  which means the same as omitting them.
- `net` and `ephemeral` are booleans. `env` and `native_args` are arrays of
  strings.
- Every `env` entry MUST pass the name checks of the [pass-through name
  rules](access.md#pass-through-names) when the file is read, even if the
  command line later replaces the list. The additional exclusions that apply
  with `net` are checked later, against the merged list only. A request entry
  such as `SSH_AUTH_SOCK` is therefore accepted when `--env` replaces the
  list.

The string fields `provider`, `effort`, `access`, `env_mode`, `timeout` and
`resume_check` are interpreted only when they supply the merged value. An unknown
`provider` or `access` value in the file is accepted when `--provider` or
`--access` is given. A request file is also called a profile when it omits
the prompt.

Relative `cwd` and `schema` paths in a request file resolve from the caller's
working directory, not from the directory of the file.

`due schema request` MUST print a JSON Schema for this document.

### Named profiles and discovery

`--profile NAME` reads `NAME.json` from the selected profile directory and
then applies the request file schema, merging and validation rules. The
directory is the first of `DUE_PROFILES_DIR`, `$XDG_CONFIG_HOME/due/profiles`
or `$HOME/.config/due/profiles` with its base variable set. The selected
variable MUST contain an absolute path. A missing directory MUST NOT
trigger lookup in a lower-priority directory. If no variable is set, the
error message MUST tell the caller to set `DUE_PROFILES_DIR`.
Names MUST match `[A-Za-z0-9_-]{1,64}`. Due follows symlinks and MUST check
for a regular file before opening it. Relative `cwd` and `schema` paths resolve
from the caller's directory.

Invalid names, invalid directory configuration and missing or non-regular
profiles MUST report `invalid_input` with exit 2. A non-regular file
message names the attempted file. A missing profile message names the
attempted file and reports up to 20 available names in sorted order when the
directory can be listed.

`--list-profiles` runs no provider. It lists regular files (including
symlinks to regular files) with valid names and the `.json` extension, sorted
by name and shown without the extension. A missing directory is an empty list.
Text output gives the directory first, then one name per line. JSON output
is `{"dir": "...", "profiles": [...]}`.

The printed schema specifies allowed values for `access` and `env_mode`.
Overriding an unknown string in either field can produce a valid merged run
even when the original document fails schema validation.

## Resolution and precedence

After parsing, each field is resolved once. Rows apply top to bottom, except
that request `instructions` are validated before prompt sources are read.

| Field | Resolution |
| --- | --- |
| Provider | `--provider`, else request `provider`, else invalid input. Request values match `claude` and `codex` exactly. |
| Prompt | With `--editor`, the edited text; the request `prompt` is the initial text. With `--stdin`, all of stdin. Otherwise `--prompt`, else request `prompt`, else invalid input. |
| Instructions | Omitted with `--no-instructions`. Otherwise request `instructions`, if present. |
| Model, resume, cwd, schema | The flag, else the request value. |
| Effort, access, timeout | The flag, else the request value parsed with the same grammar as the flag. |
| Net | True with `--net`. False with `--no-net`. Otherwise request `net`. The two flags conflict. |
| Environment policy | `--env-mode`, else request `env_mode`, else `filter` with an access mode. An explicit value requires a merged access mode. |
| Pass-through names | Empty with `--no-env`. The `--env` list when at least one is given. Otherwise request `env`. Lists are not merged, and the two flags conflict. |
| Ephemeral | True with `--ephemeral`. False with `--no-ephemeral`. Otherwise request `ephemeral`. |
| Native arguments | Empty with `--clear-native-args`. The tokens after `--` when at least one is given. Otherwise request `native_args`. A bare `--` inherits. |
| Resume check | `--resume-check` or `--no-resume-check`, else request `resume_check`, else `enforce`. Either flag requires a merged resume ID. The request field may supply a policy without a resume ID and applies only to resumes. |

A provider default is whatever the provider CLI selects when Due passes no
model or effort option. Due does not read provider configuration to learn it.

## Prompt sources

- The prompt MUST contain a non-whitespace character and MUST be at most
  1 MiB (1,048,576 bytes) of UTF-8.
- The prompt is always delivered to the provider on its standard input and
  MUST NOT appear in the provider's arguments.
- With `--stdin`, native arguments are validated before stdin is read.
- Applied instructions MUST contain a non-whitespace character and be at most
  1 MiB of UTF-8 less 3 bytes, leaving room for the separator and a prompt.
  Due MUST preserve both strings and insert exactly two
  newline bytes between them. The combined text MUST fit within 1 MiB.
  A size error MUST identify the oversized part or the combined text.
  Due reports only byte counts in plans and prompt trace metadata and MUST
  NOT add the instruction text to its own results, traces or diagnostics.
  Provider output can still quote it: the answer, and provider stderr that
  Due reports as diagnostics.

### Editor

`--editor` is supported on Unix only. Elsewhere it is invalid input.

1. Before the editor opens, the implementation MUST plan the run as a dry run
   with a placeholder prompt and stop if the plan fails. This covers stages
   3, 5, 6 and 7 of [validation](#validation), including the resume check,
   which therefore runs twice.
2. The controlling terminal is opened directly. Due MUST be in the terminal's
   foreground process group. Otherwise the run fails with invalid input.
3. A directory with mode `0700` is created under the system temporary
   location, holding `due-prompt.md` with mode `0600` and the initial text.
   The initial text is the request's `prompt`, if present. Due adds any
   instructions after the editor returns.
4. The editor command is the first non-blank value of `VISUAL`, then `EDITOR`,
   then `vi`. The value is interpreted by `/bin/sh` with the file path
   appended as one argument, so it may contain arguments. The editor runs in
   Due's own working directory, in its own process group, as the terminal's
   foreground group, with all three streams attached to the terminal.
5. While the editor runs, Due MUST ignore SIGINT and SIGQUIT. On SIGTERM or
   SIGHUP, Due sends SIGTERM to the editor's process group, waits 2 seconds,
   sends SIGKILL, restores the terminal, keeps the directory, and exits 130.
6. A nonzero editor exit, or text that is empty or only whitespace, is invalid
   input (exit 2) and the directory is removed.
7. Editing time is excluded from `duration_ms`, from the deadline, and from
   trace timing.

After a nonempty edit, a run that does not exit 0 MUST keep the directory and
report the path of the saved prompt on stderr. A successful run or dry run
removes it. See [pre-trace notices](traces.md#notices-outside-the-run-sequence)
for the JSON form.

## Validation

Every check below runs before a provider is started. A failure ends the run
with kind `invalid_input` unless stated otherwise.

The checks are grouped into stages. Stages run in the order given, and a
caller can rely on that order. Within a stage the order of checks is not part
of the contract unless the stage states one, so when one stage has several
violations the reported one is otherwise unspecified.

| Stage | Checks | Side effects by the end of the stage |
| --- | --- | --- |
| 0. Result file reservation | If requested, the path is created exclusively as an empty file before intake. The parent directory must exist. Failure reports `invalid_input` through the normal intake output channels. | The reserved file exists. |
| 1. Intake | First, the optional correlation ID must contain 1 to 256 UTF-8 bytes with no control characters. Then the request file must be readable, well formed and version 1, with valid `env` names. Provider and prompt are present after merging. A prompt from `--prompt` or the request is not blank. Applied instructions are non-blank and at most 1 MiB less 3 bytes. `model` and `resume` are not empty. `resume` conflicts with `ephemeral`. `--resume-check` and `--no-resume-check` each require a resume ID. Merged request `effort`, `access`, `env_mode`, `timeout` and `resume_check` parse. `net`, an explicit `env_mode`, and pass-through names require an access mode, and the merged names pass the `net` exclusions. | A request given as `-` has been read from stdin. |
| 2. Trace setup | `--trace-detail` and `--trace-interval` have a sink. The trace file is created. A creation failure is kind `io`. | The trace file exists. |
| 3. Native options | The [native argument policy](#native-argument-policy). | None. |
| 4. Prompt | With `--stdin`, stdin is read to its end. With `--editor`, the editor runs after a full plan of stages 3, 5, 6 and 7 with a placeholder prompt. The prompt is not blank. When instructions apply, Due checks the prompt and combined sizes before composing the input. | Stdin has been consumed, or the editor has run. |
| 5. Sizes and identifiers | Native arguments: at most 4,096 tokens and 1 MiB in total. Model: not blank, at most 1 MiB. Prompt: at most 1 MiB. Resume ID: not blank, at most 1 MiB, does not start with `-`, no control characters. The timeout is positive and fits the clock. | None. |
| 6. Resolution | In this order: [worker depth](#worker-depth), skipped for a dry run, kind `worker_depth_limit`; working directory and executable, see [paths](#paths), kinds `invalid_input` and `not_found`; the [answer schema](results.md#structured-answers) file; for a resume that is not a dry run, the resolved executable exists, kind `not_found`; the environment plan and, for Claude with access, the [deny rules](access.md#claude-deny-rules). | The schema file has been read and copied, also when the resume executable is then found missing. |
| 7. Resume check | For a resume, apply the [resume check policy](lifecycle.md#resume-check). A refused session is kind `session_busy`. A required check that yields `not_found` or `unavailable` is kind `resume_unverified`. | Unless skipped, process and file probes have run as needed. |

What callers can rely on:

- A requested result path is reserved after argument parsing, before Due
  reads a request, consumes prompt input, or creates a trace file.
- A correlation or intake failure creates no trace file and consumes no
  prompt input. A file reserved in stage 0 receives the rejection result.
- Once trace setup succeeds, a requested trace file exists. Use a fresh
  result or trace path when retrying.
- A native option conflict is reported without reading a prompt from stdin.
- The resume check is the last check. Nothing after it can fail before the
  provider starts except starting the provider itself.

Failures before trace setup are intake rejections with `provider: null`.
Later failures name the provider. Due keeps `correlation_id` in its own result
and trace and does not pass it to the provider. See
[results](results.md#result-envelope).

## Paths

- The working directory is `cwd` resolved against the caller's directory and
  made canonical. It MUST exist and be a directory.
- The executable is `--binary`, or the provider name `claude` or `codex`. An
  absolute path is used as is. A relative path with more than one component
  resolves against the caller's directory, not against `cwd`. A bare name is
  looked up on `PATH`.
- A bare name that is not on `PATH` fails with `not_found`, except in a dry
  run, which reports the bare name.
- For a resume that is not a dry run, the resolved executable MUST exist
  before the resume check runs. Otherwise the kind is `not_found`.
- The working directory and executable paths MUST be valid UTF-8.

## Worker depth

Every worker Due starts, on any surface, receives `DUE_WORKER_DEPTH` set to
the caller's depth plus one. The caller's depth is the value of
`DUE_WORKER_DEPTH` in Due's own environment, or zero when it is absent or not
a nonnegative integer.

The maximum is `DUE_MAX_WORKER_DEPTH`, or 2 when it is absent or invalid. A
one-shot run, a resident worker and an RPC session MUST NOT be started when
the caller's depth is greater than or equal to the maximum. The failure kind
is `worker_depth_limit`. A maximum of zero blocks every such worker. Dry runs
skip this check.

Current behavior (non-normative): [Pilot](pilot.md) sets the incremented
depth for the provider it starts but does not apply the maximum. A pilot can
be started at any depth.

## Native argument policy

Tokens after `--` are passed to the provider without a shell. Due validates
only the boundary it owns. This policy is not a security boundary.

General rules:

- A token equal to `--` is rejected.
- Each token in option position MUST start with `-` and MUST NOT be `-`
  alone. A positional token is rejected.
- A token of the form `--name=value` carries its own value.
- Otherwise the option's arity decides how many following tokens are its
  values. An option known to take one value takes the next token even when it
  starts with `-`, and a missing value is rejected. An option known to take
  several values takes following tokens until one starts with `-`. An option
  unknown to Due takes the next token only when it does not start with `-`.
- A reserved option MUST be detected in its separated form, its `=` form,
  and inside a cluster of short options.

The arities Due knows are listed in the
[compatibility notes](#compatibility-notes-native-options).

Options rejected in every run:

| Provider | Options | Reason |
| --- | --- | --- |
| Claude | `--print`, `--output-format`, `--input-format`, `--include-partial-messages`, `--replay-user-messages`, `--prompt-suggestions` | Due owns prompt and output transport. |
| Claude | `--resume`, `--continue`, `--session-id`, `--fork-session`, `--from-pr`, `--no-session-persistence` | Due owns session selection and persistence. |
| Claude | `--help`, `--version` | They do not run a turn. |
| Claude | `--model`, `--effort`, `--json-schema` | Only when the shared model, effort or schema is set. |
| Codex | `--json`, `--output-last-message` | Due owns output transport. |
| Codex | `--last`, `--all`, `--ephemeral`, `--session-id`, `--resume` | Due owns session selection and persistence. |
| Codex | `--help`, `--version` | They do not run a turn. |
| Codex | `--cd` | Due owns the working directory. |
| Codex | `--model`, `--output-schema` | Only when the shared model or schema is set. |

For Codex, every `-c` or `--config` value of the form `key=value` is
inspected. The key is read as a TOML key, so quoted and dotted forms are
understood, and its first segment is compared with the lists below. A value
without `=` or with an unparsable key passes through.

| Top-level key | Rejected when |
| --- | --- |
| `cwd`, `prompt`, `input_format`, `output_format`, `output_last_message`, `json`, `session_id`, `thread_id`, `ephemeral` | Always. |
| `model` | The shared model is set. |
| `model_reasoning_effort` | The shared effort is set. |
| `output_schema`, `json_schema` | The shared schema is set. |

An access mode rejects further options. See
[access](access.md#native-options-rejected-under-an-access-mode).

### Compatibility notes: native options

Non-normative. These inventories follow the provider versions the present
implementation was written against. They decide how many tokens an option
consumes during validation, and which letters of a short cluster are
reserved. An implementation that supports other provider versions needs its
own inventories.

Known arities:

| Provider | One value | Many values | No value |
| --- | --- | --- | --- |
| Claude | `--model`, `--effort`, `--system-prompt`, `--append-system-prompt`, `--system-prompt-file`, `--append-system-prompt-file`, `--permission-mode`, `--max-turns`, `--max-budget-usd`, `--json-schema`, `--agent`, `--agents`, `--fallback-model`, `--settings`, `--setting-sources`, `--debug-file`, `--name`, `--plugin-dir`, `--plugin-url` | `--allowed-tools`, `--allowedTools`, `--disallowed-tools`, `--disallowedTools`, `--tools`, `--add-dir`, `--mcp-config`, `--file`, `--betas` | `--verbose`, `--brief`, `--bare`, `--safe-mode`, `--tmux`, `--strict-mcp-config`, `--disable-slash-commands`, `--include-hook-events`, `--exclude-dynamic-system-prompt-sections`, `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions` |
| Codex | `--model`, `--config`, `--image`, `--sandbox`, `--permission-profile`, `--profile`, `--local-provider`, `--add-dir`, `--output-schema`, `--color`, `--enable`, `--disable` | none | `--oss`, `--strict-config`, `--ignore-user-config`, `--ignore-rules`, `--full-auto`, `--approve-for-me`, `--skip-git-repo-check`, `--dangerously-bypass-approvals-and-sandbox`, `--yolo`, `--dangerously-bypass-hook-trust` |

Short option clusters (one hyphen) are scanned letter by letter:

| Provider | Letters | Effect |
| --- | --- | --- |
| Claude | `p`, `r`, `c`, `h`, `v` | Rejected as reserved. |
| Claude | `d`, `w`, `n` | Scanning stops. Following characters are an attached value. |
| Codex | `C`, `o`, `h`, `V` | Rejected as reserved. |
| Codex | `m` | Rejected when the shared model is set. Otherwise it takes a value. |
| Codex | `c`, `i`, `p`, `s` | Scanning stops. The value is attached, optionally after `=`, or is the next token. |

## Provider invocation

The implementation MUST start the provider with the arguments below. Optional
items appear only when the field is set.

Order matters in three places, and those are requirements: Due-generated
options come before access arguments, access arguments come before native
arguments, and native arguments keep their given order, so that a native
option can never precede and change a control Due owns. For Codex the resume
ID and the `-` marker are last. The order of Due-generated options among
themselves is what a dry-run plan shows today and is not otherwise
significant.

Claude Code:

| Order | Arguments | When |
| --- | --- | --- |
| 1 | `--print` | Always. |
| 2 | `--output-format json` | No trace sink. |
| 2 | `--output-format stream-json` | A trace sink is enabled. |
| 3 | `--verbose` | Always. |
| 4 | `--model ID` | Model set. |
| 5 | `--effort low\|medium\|high` | Effort set. |
| 6 | `--json-schema JSON` | Schema set. The value is the schema document as compact JSON. |
| 7 | `--resume ID` | Resume set. |
| 8 | `--no-session-persistence` | Ephemeral. |
| 9 | `--include-partial-messages` | A trace sink is enabled. |
| 10 | [Access arguments](access.md#claude-code-arguments) | Access set. |
| 11 | Native arguments | Any. |

Codex:

| Order | Arguments | When |
| --- | --- | --- |
| 1 | `exec`, or `exec resume` | Fresh run, or resume. |
| 2 | `-c model_reasoning_effort="low\|medium\|high"` | Effort set. |
| 3 | `--model ID` | Model set. |
| 4 | `--ephemeral` | Ephemeral. Fresh runs only. |
| 5 | `--output-schema PATH` | Schema set. The path is a private copy of the schema. |
| 6 | `--json` | Always. |
| 7 | `--output-last-message PATH` | Always. The path is `final-message.txt` in a private directory created for this run. |
| 8 | [Access arguments](access.md#codex-arguments) | Access set. |
| 9 | Native arguments | Any. |
| 10 | The resume ID | Resume only. |
| 11 | `-` | Always. It tells Codex to read the prompt from stdin. |

The private directory and the schema copy MUST exist until the provider has
exited and its output has been read, and SHOULD be removed afterwards.

## Dry run

`--dry-run` performs every stage in [validation](#validation) except the
worker depth check and the resume executable check, then reports the
invocation without starting the provider. It
MUST NOT require the provider to be installed, and it MUST NOT prove
authentication, model support or effective provider permissions.

- `--editor` still opens the editor. `--stdin` still reads stdin.
- A requested trace file is created and receives the planning records.
- The answer schema is read and copied.
- The resume check runs and can refuse the plan.

The result has `status: "planned"`, exit code 0, and an `invocation` object.
If `--profile` was supplied, `invocation.profile` contains the name.
See [results](results.md#result-envelope) for the JSON fields. Prompt text is
omitted. Native option values and an inline Claude schema are shown as given.
When Claude deny rules were imported, the `--settings` value in the plan is
replaced by the literal `<settings with inherited deny rules>`.

Text output for a plan consists of these lines on stdout, in order:

| Line | When |
| --- | --- |
| `cwd: PATH` | Always. |
| `profile: NAME` | A named profile was used. |
| `access: read\|edit` | Access set. |
| `net: true` | Net on. |
| The network note | The provider has one. See [networking](access.md#networking). |
| `env: N set, N removed, N passed, N not set (details in JSON output)` | Always. |
| One line per inspected Claude settings file | Any. See [deny rules](access.md#claude-deny-rules). |
| `command: BINARY ARGS` | Always. Arguments are quoted for a POSIX shell when they contain characters outside `A-Z a-z 0-9 _ - . / : = ,`. |
| `stdin: N bytes (prompt omitted)` | Always. |

## Execution sequence

For a run that is not a dry run, after validation:

1. Signal handlers for cancellation are installed before the provider starts.
   See [signals](lifecycle.md#signals).
2. Environment warnings, settings warnings and the network warning are
   emitted. See [launch warnings](access.md#launch-warnings).
3. The provider process is started and the prompt is written to its stdin.
   See [lifecycle](lifecycle.md).
4. Output is read to completion, to the deadline, or to cancellation.
5. The result is normalized, the trace is closed, and the result is written
   to stdout. See [results](results.md).

Due performs no retries. Each invocation runs at most one provider process.
