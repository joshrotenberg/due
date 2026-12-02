# seguimi

seguimi attaches one or more independent resident reviewers to a Claude Code
or Codex session. The host owns a stdio MCP server for the life of the session.
Each follower reads its target's transcript and opens a Due worker on the first
review. Later reviews use the same native conversation. Closing the MCP server
releases its workers.

SessionStart associates a host's PID and process start time with its session
ID, transcript path and working directory. The MCP server looks for this
association among its ancestors. SessionEnd removes the registration. This
lookup is available on macOS and Linux. If it fails, pass the session ID to
`follow`. Find the ID in Due's SessionStart context or with `due session list`.

## Build and try by hand

Build from the Due checkout. Both provider CLIs should be installed and signed
in if you use the default reviewer selection.

```sh
cargo build --offline -p seguimi
export SEGUIMI_REPO="$PWD"
export PATH="$SEGUIMI_REPO/target/debug:$PATH"
```

Run the following commands from the directory you want the host to work in.

### Claude Code

1. Start Claude Code with the bundled plugin.

   ```sh
   claude --plugin-dir "$SEGUIMI_REPO/plugin/seguimi"
   ```

2. Ask Claude to call seguimi's `follow` tool with `{}`, then give it a task
   that makes a small tracked edit. The default reviewer is Codex.
3. On the next prompt, ask Claude to call `followers` and then `updates` with
   the returned follower ID. A completed review can return an empty findings
   page. Inspect `last_review` for the review reason, native reviewer session
   and any error. [Claude Code plugin manifest and layout](https://code.claude.com/docs/en/plugins/manifest-reference)

### Codex

1. Add the MCP server.

   ```sh
   codex mcp add seguimi -- seguimi mcp
   ```

   The same registration can be written in the Codex configuration.

   ```toml
   [mcp_servers.seguimi]
   command = "seguimi"
   args = ["mcp"]
   ```

2. Copy the supplied hooks into your Codex home if it has no hooks file.
   If the file already exists, merge the five event groups from the example
   into its `hooks` object.

   ```sh
   mkdir -p "${CODEX_HOME:-$HOME/.codex}"
   cp -n "$SEGUIMI_REPO/plugin/seguimi/codex/hooks.json" "${CODEX_HOME:-$HOME/.codex}/hooks.json"
   codex
   ```

3. Review and trust the seguimi definitions in `/hooks`, then restart Codex so
   SessionStart runs with the trusted hook. Ask Codex to call seguimi's
   `follow` tool with `{}` and then make a small tracked edit. The default
   reviewer is Claude Code.
4. On the next prompt, ask Codex to call `followers` and `updates` with the
   follower ID. [Codex hooks and trust](https://learn.chatgpt.com/docs/hooks)

## MCP tools

| Tool | Arguments and behavior |
| --- | --- |
| `follow` | `{}` selects the current session. Pass `{"session":"SESSION_ID","provider":"codex"}` to select a session explicitly. A unique ID prefix also works. Pass per-follower settings as additional fields. |
| `followers` | Lists targets, requested reviewer settings, last review provenance, state and finding counts. |
| `updates` | `{"id":"FOLLOWER_ID","after":0,"limit":10}` pages through new and reopened findings. Omit `after` to start at the shared read cursor. Each entry has a resource URI and a `new` or `seen` marker relative to the cursor. Pages that start at or before the shared cursor advance it. |
| `finding` | Pass the finding `id` and an `action` of `get`, `ack`, `dismiss`, `resolve`, `reopen` or `note`. Pass `text` for `note`. The tool returns the current finding document. |
| `review_now` | Pass `id` to queue a review outside the automatic schedule. The change check and hourly budget still apply. A first manual review can use the latest existing turn. Pending rechecks also qualify as a change. |
| `pause`, `resume` | Pass `id` to suspend or resume automatic triggers. A running review can finish while paused. Manual requests remain available. |
| `configure` | Pass `id` and settings fields, for example `{"id":"FOLLOWER_ID","delivery":"quiet"}`. A change to reviewer settings starts a fresh worker at the next review. |
| `unfollow` | Pass `id` to stop the follower, release its worker and remove its stored definition and findings. |

## MCP resources

Use `resources/list` to discover live followers and their findings indexes.
`resources/templates/list` describes the available URI patterns.

| Resource URI | JSON document |
| --- | --- |
| `seguimi://findings/{id}` | The finding ID, follower, target session, severity, title, detail, evidence, fingerprint, status, timestamps, originating review, transcript range and notes. Evidence is free text or a list of paths with optional line numbers. |
| `seguimi://followers/{follower_id}` | Follower settings and target, reviewer and last review, state and finding counts. |
| `seguimi://followers/{follower_id}/findings` | The follower's findings with each ID, severity, status, title and URI. |

Read any of these with `resources/read`. A finding's ID stays the same when it
is updated or reopened. The originating review includes reviewer provenance
and the CLI version when Due observed one. Finding timestamps and the review's
completion time are Unix milliseconds.
The transcript range uses byte offsets with an inclusive start and exclusive
end. Findings created before this format have null creation times, ranges
and review attribution when that information is unavailable.

Clients can subscribe to a URI with `resources/subscribe` and unsubscribe
with `resources/unsubscribe`. A `notifications/resources/updated` frame
signals that the client can reread the URI. Review completions and finding
actions update subscribers, and the server also observes delivery changes
made by hooks.

### Status and recheck

New findings start as `new`. Push delivery or a Stop block moves them to
`delivered`. An offer leaves the status unchanged. The `ack` and `dismiss`
actions set `acked` and `dismissed` and suppress hook delivery. `note`
appends timestamped text without changing the status. `reopen` returns a
finding to `new` and makes it eligible for delivery again.

`resolve` sets `resolved`. The next review asks the reviewer to confirm the
fix or report it still open. Confirmation leaves the finding resolved. A
still-open result returns it to `new`, appends a recheck note and adds an
entry at the end of `updates`. A missing verdict leaves the recheck pending.
Use `review_now` to request the check outside the automatic schedule.

## Configuration

Put TOML in `$XDG_CONFIG_HOME/seguimi/config.toml` (defaulting to
`$HOME/.config/seguimi/config.toml`) or set `SEGUIMI_CONFIG` to a file.

```toml
auto_follow = false

[hooks]
enabled = true

[defaults]
reviewer = "auto"
delivery = "push"
turn_end = true
interval_seconds = 300
idle_seconds = 300
tool_calls = 15
reviews_per_hour = 6
min_severity = "low"
block_severity = "high"
notes_per_delivery = 3
capture_diff = true

# Optional reviewer settings
# profile = "correctness"
# model = "native-model-name"
# effort = "medium"
# native_args = ["-c", "approval_policy=\"never\""]
# focus = "Error handling and regressions"
# timeout_seconds = 120

# [profiles]
# correctness = "reviewer.json"
```

- `auto_follow` waits up to two seconds for a host registration.
- `reviewer` accepts `auto`, `claude` or `codex`. Auto uses the profile's
  provider if present and otherwise uses the other provider. `effort` accepts
  `low`, `medium` or `high`.
- `profile` selects a name in `[profiles]`. Paths are relative to the
  configuration file. Use a Due version-1 JSON request file with
  `schema_version` and optional `provider`, `model`, `effort`, `native_args`,
  `ephemeral` and `timeout` fields. seguimi supplies the prompt and working
  directory. Set settings fields to override profile defaults. An empty
  `native_args` list clears profile arguments. The default deadline is 120
  seconds. Set a named profile's `ephemeral` to false to keep native history.
- Reviewers use Due's managed read access by default. Providing native arguments
  selects the provider's native policy and Due validates the arguments before
  launch. Claude always uses strict MCP configuration. Due sets worker depth,
  and seguimi exits early in workers or when `SEGUIMI_REVIEWER` is present.
- `turn_end` reacts to transcript completion or interruption. `tool_calls`
  counts calls including edits. The interval runs only within `idle_seconds`
  of activity. Zero disables the interval or tool-count trigger. A zero
  `reviews_per_hour` budget disables all reviews.
- `push` injects one `[seguimi]` line per undelivered finding at or above
  `min_severity` in prompt and post-tool hooks. The line includes severity,
  title and the finding URI. Stop can block once per open finding at or above
  `block_severity` in push mode and includes the finding detail. `offer` announces new findings once and
  points to `updates`. `quiet` leaves all delivery to `updates`. Severities
  are `low`, `medium`, `high`, and `critical`.
- Environment overrides use `SEGUIMI_AUTO_FOLLOW`, `SEGUIMI_HOOKS_ENABLED`,
  `SEGUIMI_REVIEWER_PROVIDER` for `reviewer`, or the other uppercase settings
  names with `SEGUIMI_` prepended. Use raw strings
  for string settings and JSON for booleans, numbers and arrays. Settings
  passed to `follow` or `configure` take precedence.

## Review input and local state

Each review sends the latest user ask, bounded assistant text and tool
arguments, the focus, and any changed bounded tracked diff. seguimi applies
Due's redaction rules to this material before sending it. The diff is the
current working tree against HEAD, including staged tracked changes, and is
sent when it changes. A missing target working directory or unavailable diff
leaves transcript review available. Workers return JSON text and duplicate
fingerprints are discarded within a follower.

Host registrations and follower state live under `SEGUIMI_STATE_DIR` or
`$XDG_STATE_HOME/seguimi` (default `$HOME/.local/state/seguimi`). Atomic
replacement and per-record locks protect cursors, dispositions and delivery
flags. Hooks keep running if state is temporarily busy and can retry delivery
on the next hook invocation. Findings remain available after MCP shutdown.
A fresh server lists saved followers as inactive when it can identify their
owner. Use `follow` for a new live reviewer.

The prototype tracks a single transcript path for each follower. A replaced,
rotated or compacted transcript can require attaching again. Tracked diff
capture has a 32 KiB limit and omits untracked files and committed-only
changes. Redaction recognizes common secret shapes. Review prompts can still
contain private project content. Saved findings and registrations have no
automatic expiration.
