# Resident workers

A resident worker is a provider process that stays alive between turns so a
caller can follow up, read live items, and answer permission requests. This
page specifies the worker model shared by the [MCP tools and the RPC
methods](surfaces.md). A one-shot run is specified in [run](run.md).

## Model

| Term | Meaning |
| --- | --- |
| Owner | One Due server process. All references below are scoped to it and are meaningless elsewhere. |
| Session | One logical worker: a fixed configuration and at most one live provider process. Identified by an opaque session reference. |
| Run | One assignment given to a session: one prompt and its terminal result. Identified by an opaque run reference. |
| Native ID | The provider's own session or thread ID. It is not a Due reference. |
| Journal | The bounded, ordered record of everything a session produced. |

References are random UUID strings. They MUST NOT be process IDs or native
IDs.

## Worker configuration

A session's configuration is fixed when it is admitted. Follow-ups cannot
change it.

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `provider` | `claude` or `codex` | required | The provider. |
| `cwd` | path | required | Working directory. Made canonical at admission. |
| `binary` | path | provider name on `PATH` | Provider executable, resolved as in [paths](run.md#paths). |
| `model` | string | provider default | Model name or alias. |
| `effort` | `low`, `medium`, `high` | provider default | Requested effort. |
| `ephemeral` | boolean | `false` | Do not persist provider history. Follow-ups in the live session still work. |
| `access` | `read`, `edit`, `inherit` | by surface | See [access](#access). |
| `native_args` | array of strings | empty | Resident native options. See [native options](#native-options). |
| `interaction_mode` | `manual` or `reject` | `manual` | How provider requests are handled. See [interactions](#interactions). |

## Limits

An owner bounds what it holds. There is no automatic eviction and no retry.
A caller frees capacity by releasing runs and sessions. Reaching a limit is
an operation error, never silent queuing.

| Limit | Default | Set by |
| --- | --- | --- |
| Sessions owned at once | 16 | The program that creates the owner |
| Runs retained, active or finished | 64 | The program that creates the owner |
| Settlement bound for interrupt, release and shutdown | 90 seconds | The program that creates the owner |
| Pending interactions per turn | 32 | Fixed |
| Response size | 1 MiB of JSON | Fixed |
| Prompt size | 1 MiB, nonblank | Fixed |

The first three are defaults of the worker model, not constants. The MCP
server uses the defaults and offers no option to change them. Each MUST be
nonzero.

## Admission

An assignment is admitted when a run reference is returned. Failures before
that are operation errors. Failures after it, including a provider that
cannot start, are the run's terminal result.

| Kind of assignment | Session |
| --- | --- |
| Spawn | A new session with a fresh provider conversation. |
| Follow-up | An existing live session of this owner. |
| Resume from saved history | A new session whose provider resumes a native ID. Requires a non-ephemeral configuration. |
| Fork from saved history | A new session branched from a native ID. The provider MUST report a new native ID different from the source. |

Checks, in order:

| Check | Operation error |
| --- | --- |
| Prompt, timeout, configuration and native options are valid | `invalid_input` |
| For a new session, the [worker depth](run.md#worker-depth) limit | `worker_depth_limit` |
| For a new session with access, the environment plan and deny rules resolve | `invalid_input` |
| The owner is not shutting down | `closed` |
| The session exists | `unknown_session` |
| The session is not being released | `busy` |
| The session's provider is still usable | `unknown_session` |
| The session has no active run | `busy` |
| The run retention limit is not reached | `capacity` |
| For a new session, the session limit is not reached | `capacity` |

A session becomes unusable when its provider fails, is closed, or a run ends
in a way that required closing it. Its saved history can still be used in a
new session under the provider's own rules.

## Run state

| State | Meaning |
| --- | --- |
| `starting` | Admitted. The provider is starting or the turn has not begun. |
| `running` | The provider is working on the turn. |
| `awaiting_input` | At least one provider request is pending a response. |
| `finished` | The terminal result is available and immutable. |

| From | Event | To |
| --- | --- | --- |
| `starting` | The turn is accepted by the provider | `running` |
| `starting` | Startup fails, is cancelled, or the deadline passes | `finished` |
| `running` | A provider request arrives | `awaiting_input` |
| `awaiting_input` | Every pending request is resolved | `running` |
| `running`, `awaiting_input` | The provider reports the end of the turn | `finished` |
| `running`, `awaiting_input` | Interrupt, deadline, provider failure or shutdown | `finished` |

The state is independent of success. A `finished` run carries a
[result](results.md) whose `status` says how it ended.

`running` means Due has submitted the turn. It does not prove the provider
accepted it. For Codex the state becomes `running` as soon as the turn
request is sent, while the provider's answer to that request can still be
pending or can still fail.

## Run snapshot

Inspecting a run never consumes it. A snapshot has:

| Key | Content |
| --- | --- |
| `run`, `session` | The references. |
| `provider` | The provider. |
| `access` | `read`, `edit` or `inherit`. |
| `env` | The [environment report](access.md#environment-report) for the launch. |
| `deny_files` | The Claude settings files considered. See [deny rules](access.md#claude-deny-rules). |
| `native_policy` | Present with access: what Due requested. Claude: `{permission_mode, sandbox_enabled}`. Codex: `{sandbox_mode, approval_policy, mcp_servers_disabled}`, where `mcp_servers_disabled` counts the user and project MCP servers Due turned off ([resident Codex](access.md#codex-arguments)). |
| `reported_policy` | Codex only, once known: `{sandbox, approval_policy}` as the provider reported them, redacted. An empty object means it reported none. |
| `state` | The run state. |
| `saved_session` | Null, or `{native_id, worker}` once a native ID is known and the session is not ephemeral. |
| `result` | Null until finished, then the result. |
| `interactions` | The pending requests. |

## Deadlines

An assignment timeout is an absolute budget. It MUST be positive. The clock
starts at admission, before the launch is planned, so it includes planning
and provider startup.

| When it passes | Behavior |
| --- | --- |
| Before the provider is started | The run finishes with kind `timeout`. The session is unusable. |
| While the provider is being opened | Nothing happens until the open returns. The open is awaited, bounded only by the provider's own startup, and the deadline is checked again afterwards. The provider is then closed and the run finishes with kind `timeout`. |
| During the turn | The turn is interrupted and awaited within the settlement bound. The result keeps what the provider returned, with status `timed_out` and kind `timeout`. |
| The interrupt does not settle | The provider is closed. Kind `protocol`. |

A deadline is therefore not a bound on how long a run takes to finish. A
slow provider startup and the settlement of an interrupt both extend it.

A wait timeout is different. It bounds how long a caller observes and never
stops work.

## Interactions

A provider can ask for a decision during a turn, for example permission to
use a tool. Each pending request is exposed as an interaction:

| Key | Content |
| --- | --- |
| `id` | `{run, request_id, cursor}`. The token to respond with. It identifies one generation of the request. |
| `request` | The provider's request as JSON, including fields Due does not know. |

Responding:

- The response MUST be a JSON object in the provider's own shape. Due passes
  it through and MUST NOT invent a decision.
- A token is valid only while that generation is pending. A resolved,
  replaced or finished request is `unknown_interaction`.
- A second response for the same token while the first is in flight is
  `busy`.
- Acceptance means the provider transport took the response. It does not
  mean the tool completed.
- A response whose delivery fails or cannot be confirmed within the
  settlement bound is `response_rejected`. The run is then cancelled, because
  the provider's state is unknown. Callers MUST NOT retry automatically.

| Provider | Response shape |
| --- | --- |
| Claude | `{"behavior":"allow"}` with optional object `updated_input`, or `{"behavior":"deny","message":TEXT}`. Other keys are rejected as `invalid_input`. |
| Codex | Any JSON object. It becomes the result of the provider's request. |

Interaction modes:

| Mode | Behavior |
| --- | --- |
| `manual` | Requests wait for the caller. |
| `reject` | The first request fails the run with kind `unsupported` and closes the provider. Responding is `unknown_interaction`. |

With `read` or `edit` access on Claude, every permission request is denied by
Due without becoming an interaction, and a `permission_denied` item is
recorded.

## Operations

| Operation | Behavior | Operation errors |
| --- | --- | --- |
| Inspect | Returns the run snapshot. | `unknown_run` |
| Wait | Observes one or more distinct runs until any or all are finished, or the wait timeout passes. Returns `{condition_met, runs}` with snapshots in request order. Expiry leaves runs active. | `invalid_input`, `unknown_run` |
| Interrupt | Cancels one exact run and waits for its terminal result within the settlement bound. A finished run returns its snapshot unchanged. | `unknown_run`, `settlement` |
| Respond | See [interactions](#interactions). | `invalid_input`, `unknown_run`, `unknown_interaction`, `busy`, `response_rejected`, `closed`, `settlement` |
| Release run | Forgets a finished run and frees its slot. The session and journal remain. | `unknown_run`, `busy`, `closed` |
| Release session | Closes an idle session's provider and discards its runs and journal. | `unknown_session`, `busy`, `settlement`, `closed` |
| Read items | Pages the session journal. | `unknown_session`, `invalid_input` |
| Shutdown | Refuses new work, cancels every active run, waits for each within the settlement bound, and closes every provider. | `settlement` |

Release session outcomes:

| Provider close | Result |
| --- | --- |
| Clean | The session and its runs are removed. |
| The provider had already exited abnormally, and that is confirmed | The session is removed. The diagnostic is returned as `exit_error`. |
| Exit cannot be confirmed in time | `settlement`. Records and capacity stay reserved. |

An interrupted run's result has status `cancelled`. If a turn finished
before the interrupt was dispatched, its real result wins.

## Journal

Every session keeps an ordered journal. Each item is
`{session, run, cursor, kind, data, interaction}`. `cursor` increases by 1
per item across the whole session. `run` is null for session-wide items.
`interaction` is the response token when the item announced an interaction.

| Kind | Content |
| --- | --- |
| `run_admitted`, `run_finished` | Run lifecycle. `run_finished` carries the result. |
| `session_opened`, `session_closed`, `session_failed` | Provider lifecycle. |
| `turn_started`, `turn_finished` | Turn lifecycle. `turn_started` carries the prompt. `turn_finished` carries the result. |
| `native`, `native_summary`, `native_snapshot`, `native_request`, `native_response` | Provider messages, passed through with unknown fields intact. A failed provider request is a `native_response` with an `error`. |
| `interaction`, `interaction_reply`, `interaction_resolved`, `interaction_response_failed` | Interaction lifecycle. |
| `permission_denied` | A permission request denied by the access policy. |
| `interrupt_requested`, `interrupt_pending` | Interrupt lifecycle. |
| `omitted` | A placeholder for an item over the size limit, with its original kind and size. |
| `session_stream_closed` | The last item. The journal accepts nothing after it. |

The journal is bounded in item count and in total size, and one page is
bounded too. When a bound is reached the oldest items are dropped, and an
item over the per-item bound is replaced by an `omitted` item. Loss MUST NOT
be silent.

Reading takes an exclusive cursor, 0 for the beginning, and a limit of 1 to
256. A page reports `items`, the new `cursor`, `latest_cursor` and `closed`.
Journal items are not redacted.

How a reader learns about dropped items depends on the surface:

| Reader | Cursor older than the oldest retained item | Cursor beyond the latest |
| --- | --- | --- |
| Worker model and MCP `read_items` | A `lagged` error that names `oldest_available`. The caller acknowledges the gap by reading from one less than that. | An `ahead` error. |
| RPC `session.read` | No error. The retained items are returned with `items_lost: true` and the `dropped_items` count. | An error. |

### Compatibility notes: journal budgets

Non-normative. Current bounds: 1,024 items and 8 MiB per journal, 4 MiB per
item, and 256 items and 4 MiB per page.

## Access

Resident workers apply the [access policy](access.md) with these
differences.

| Aspect | Resident worker |
| --- | --- |
| Environment | The same baseline and filtered policies. There are no pass-through names. |
| Networking | Not available. The sandbox network stays off. |
| Claude arguments | As for a run, without `--permission-prompts none`. Permission requests arrive over the provider protocol and are denied by Due. |
| Codex arguments | The `--disable` options and the `-c` settings of a run, without `--ignore-user-config`, `--ignore-rules` and `--skip-git-repo-check`. |
| Codex thread | The thread is opened with sandbox `read-only` or `workspace-write` and approval policy `never`. |
| Codex verification | The policy the provider reports when it opens the thread is checked as described below. A report that fails the check fails the worker's start. |

A resident Codex process cannot be told to ignore user configuration, so
Due checks what the provider reports when it opens the thread.

| Reported field | Passes when | When the field is absent |
| --- | --- | --- |
| Approval policy | It equals `never`. | The worker fails to start. |
| Sandbox | It is read-only, or for `edit` workspace-write. Any other or unrecognized kind fails. | The worker fails to start. |
| Network access, inside the sandbox report | It is `false`. | Accepted. |
| `/tmp` exclusion, for workspace-write | It is `true`. | Accepted. |
| Writable roots, for workspace-write | Every root lies inside the working directory. | Accepted. |

The check fails closed on the sandbox kind and the approval policy. For the
last three rows an accepted report can lack positive evidence: a provider
that omits the field passes without Due knowing the restriction holds. The
snapshot's `reported_policy` shows exactly what was reported.

Without access (`inherit`), the provider's own settings and permissions
apply and only the [baseline environment policy](access.md#baseline-policy)
is applied.

### Native options

Resident workers accept only an audited set of native options. Anything else
is `invalid_input`.

| Provider | Accepted without access | Rejected with access |
| --- | --- | --- |
| Claude | `--allowedTools`, `--allowed-tools`, `--disallowedTools`, `--disallowed-tools`, `--permission-mode`, `--tools`, each with one value, and the switches `--restricted` and `--strict-mcp-config` | All of those, plus `--settings`, `--setting-sources`, `--permission-prompts`, `--permission-prompt-tool`, `--dangerously-skip-permissions`, `--allow-dangerously-skip-permissions` |
| Codex | `-c` and `--config` with one supported `key=value` | Options `--sandbox`, `--ask-for-approval`, `--full-auto`, `--yolo`, `--dangerously-bypass-approvals-and-sandbox`, anything starting with `-s` or `-a`, and config keys under `sandbox_mode`, `sandbox_workspace_write`, `approval_policy`, `permissions`, `default_permissions`, `permission_profile`, `agents`, `features` |

`--permission-mode` accepts `default`, `acceptEdits`, `plan`, `dontAsk` and
`bypassPermissions`. Values MUST be nonempty and MUST NOT start with `-`,
except that `--tools` accepts an empty value.

Supported Codex config keys, each as a plain leaf assignment:

| Key | Value |
| --- | --- |
| `sandbox_mode` | `read-only`, `workspace-write`, `danger-full-access` |
| `approval_policy` | `untrusted`, `on-failure`, `on-request`, `never` |
| `agents.enabled`, `features.multi_agent`, `features.multi_agent_v2` | boolean |
| `sandbox_workspace_write.network_access`, `.exclude_slash_tmp`, `.exclude_tmpdir_env_var` | boolean |
| `sandbox_workspace_write.writable_roots` | array of strings |

Model, session and transport settings are not native options. They are
worker configuration fields.

## Process lifecycle

The provider is started with the [start rules](lifecycle.md#start) of a
one-shot run: its own process group, piped streams, and the parent-death
request on Linux.

Due relies on these provider protocols:

| Provider | Protocol |
| --- | --- |
| Claude | JSON lines in both directions on the provider's stdin and stdout. Prompts are user messages. Permission requests and interrupts are control requests and responses. Each turn ends with a `result` message. |
| Codex | JSON-RPC on stdio with the provider's app server: `initialize`, then `thread/start`, `thread/resume` or `thread/fork`, then `turn/start` and `turn/interrupt`. Turns end with a `turn/completed` notification. Server requests are interactions. |

A Codex fork uses `thread/fork` with turns excluded and MUST report the
source as its ancestor when it reports one.

Closing a provider:

| Step | Action |
| --- | --- |
| 1 | Close the provider's stdin so it can exit on its own and stop tools it started in other process groups. |
| 2 | Wait a bounded time. |
| 3 | If it is still running, signal its process group, wait a bounded grace period, then SIGKILL the group. |
| 4 | Reap the provider. |

The whole close is bounded by the settlement bound. A close that does not
finish in time is reported as unconfirmed, and the owner MUST NOT claim the
provider has stopped.

### Compatibility notes: launch and timing

Non-normative. Launch arguments with the provider versions observed today:

| Provider | Launch |
| --- | --- |
| Claude | `--print --verbose --output-format stream-json --input-format stream-json`, then `--model`, `--effort`, `--resume ID`, `--fork-session` and `--no-session-persistence` as configured, then `--include-partial-messages --permission-prompt-tool stdio`, then access arguments and native options |
| Codex | Global options, then `app-server --listen stdio://` |

Current timing:

| Item | Value |
| --- | --- |
| Wait after closing stdin | 5 seconds |
| Stop signal and grace | Claude: SIGINT, 2 seconds. Codex: SIGTERM, 5 seconds. |
| Claude interrupt acknowledgement, and settlement after it | 5 seconds each |
| Codex control requests, including interrupt | 30 seconds |
| Codex answer text | 4 MiB |
| Codex captured output | 64 MiB |

## Turn results

A resident turn result is the [result envelope](results.md#result-envelope)
with these differences:

| Field | Resident turn |
| --- | --- |
| `run_id` | Always present. It is the run reference. |
| `duration_ms` | Time from admission to the terminal result. |
| `access`, `env`, `deny_files` | Copied from the session's launch. |
| `net`, `net_note`, `invocation`, `resume_check`, `trace` | Never present, except `net: false` under access. |
| `structured_output` | The provider's structured value when it sends one. Answer schemas cannot be requested. |
| `provenance.reported` | Collected per turn and reset for each new turn. |

| Provider | Normalization |
| --- | --- |
| Claude | The turn's `result` message supplies text, session ID, cost and usage. `is_error: false` with `subtype: "success"` is success. `error_max_turns` and `error_max_budget_usd` map to `max_turns` and `max_budget`. Any other subtype is `provider`. A result without `is_error` or `subtype` is `protocol`. |
| Claude, interrupted or failed with empty text | `text` is rebuilt from the turn's streamed root assistant text, up to 1 MiB. An interrupted turn has kind `cancelled`. |
| Codex | Text is the final agent message. Usage is the per-turn counter of the latest token usage update. Turn status `completed` is success, `interrupted` is `cancelled`, `failed` is `provider`. An unsuccessful turn with no final message keeps the latest commentary as `text`. |

There is no resume check for resident workers. A session that the owner
opened is held by the owner's provider process for as long as it lives.
