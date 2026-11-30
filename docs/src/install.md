# Install from source

Install Due from its public source repository and use its
embedded installer for the skills-only plugin on each machine. No plugin source
checkout is needed after building the executable. The plugin does not install a
binary, provider, or credentials. Normal builds include the stdio MCP command.
The resident RPC interface is opt-in and needs no Node runtime.

For an existing broken setup, start with [troubleshooting](troubleshooting.md).
It includes an [existing-build repair](troubleshooting.md#repair-a-frozen-checkout-build-through-its-existing-symlink)
that preserves an existing checkout symlink and distinguishes host, login and
task-permission failures.

## Prerequisites

- Rust 1.90 or newer, Cargo, and Git.
- Claude Code or Codex installed and authenticated locally for whichever provider
  you will run. Check that it works directly before diagnosing Due.
- A plugin-capable local host with permission to execute commands. Work-machine
  repository access, provider availability, and host policy remain local choices.

macOS and Linux are the CI targets. Windows process cleanup and installation have
not been validated. Builds fetch both wrappers and the other locked dependencies
from crates.io. Keep `Cargo.lock` and the wrapper pins unchanged.

## Build and install the CLI

Clone the public repository into a local development directory:

```sh
git clone https://github.com/joshrotenberg/due.git
cd due
git rev-parse HEAD
cargo install --path crates/due-cli --locked
command -v due
due --version
due run --help
```

The Cargo package lives in `crates/due-cli` and installs the `due` executable.
Run the commands below from the workspace root. The default features are
`mcp-stdio` and `recall`. The `recall` feature adds `due recall` and its
embedded guide and compiles bundled SQLite for the search index. The
`mcp-stdio` feature adds the stdio MCP command and its embedded guide.
Check that the installed binary exposes `due mcp --help` and
`due skills show mcp`, then follow the
[MCP setup guide](generated/guides/mcp.md) to configure your client.

Recall caches its index at `~/.cache/due/recall/index.db`. With an absolute
`XDG_CACHE_HOME`, it lives at `$XDG_CACHE_HOME/due/recall/index.db`.
Set `DUE_RECALL_HOME` to override the cache directory. You can safely delete
the Recall cache directory. The next `due recall search` or `due recall index`
rebuilds it. Recall uses `TROVADOR_HOME` only to protect trovador's index
directory from being used as its cache. Set `DUE_RECALL_*` for tunables.
Matching `TROVADOR_*` tunables still work as fallbacks.

The `due rpc` command is opt-in. Add it to the default build, or select a
smaller build if you only need the foreground CLI or RPC:

```sh
cargo install --path crates/due-cli --locked --features rpc
cargo build --locked -p due-cli --features rpc
cargo build --locked -p due-cli --no-default-features
cargo build --locked -p due-cli --no-default-features --features rpc
```

The opt-in `pilot` feature adds `due pilot` and its embedded guide. Install
tmux and put it on PATH to run the Pilot commands. Building Due with the
feature requires no tmux installation.

```sh
cargo install --path crates/due-cli --locked --features pilot
due pilot --help
due skills show pilot
```

The foreground `run` command is available in each build.
`due build-info` lists the features of an installed binary.

Cargo normally installs under `~/.cargo/bin`. Ensure the host's process environment
can find that directory. A terminal finding `due` does not prove a desktop app has
the same PATH; restart the app after changing its launch environment and check
`command -v due` from an agent's command tool too. A second `due` earlier on PATH
can hide the binary you just installed.

Use the same Git commit on both machines when comparing behavior. During source
dogfooding `due --version` is not a unique build identifier; record the checkout's
commit alongside the resolved binary path.

## Run the release binary from the checkout

For a pull-and-build trial, keep a checkout in a stable development directory
outside temporary or cloud-synchronized storage. A symlink to its release binary
gives normal `due` invocations with no build or wrapper process on startup:

```sh
git clone https://github.com/joshrotenberg/due.git "$HOME/Code/github.com/due"
cd "$HOME/Code/github.com/due"
cargo build --release --locked -p due-cli --target-dir "$PWD/target"
mkdir -p "$HOME/.cargo/bin"
ln -s "$PWD/target/release/due" "$HOME/.cargo/bin/due"
command -v due
due --version
due skills show run
```

The `ln` command fails if an executable or symlink already exists. Inspect and
move that entry to a separate backup before replacing it. Inspect and update an
existing checkout rather than cloning over it. Keep `~/.cargo/bin` on the host's
PATH and verify resolution from the agent itself. Do not use `cargo install` to
update this mode: it can replace the symlink.

From the checkout, preserve local changes, then update:

```sh
git pull --ff-only
cargo build --release --locked -p due-cli --target-dir "$PWD/target"
git rev-parse HEAD
git status --short
due --version
due skills show run
```

Pulling alone does not rebuild Rust or embedded guides. If the build fails, the
previous binary may remain; do not report the pulled commit as the installed
build. Record the successful build's commit and dirty state with trial evidence.
The symlink preserves the caller's working directory. Removing the checkout or
running `cargo clean` makes it unusable until rebuilt. To undo this setup, remove
the symlink and restore the saved executable or use the regular Cargo install.

## Install the bundled plugin

The binary embeds shared manifest fields and the delegate, work-loop and
recall skills. It generates the native plugin manifests through the
[`due-plugin` library](https://github.com/joshrotenberg/due/blob/main/crates/due-plugin/README.md). Once `due` is on PATH,
run from any directory:

```sh
due plugin install --dry-run
due plugin install
due plugin status
```

The default is both Claude Code and Codex. Select one if only one host is present:

```sh
due plugin install --host codex --dry-run --output json
due plugin install --host codex
# Or: due plugin install --host claude
```

Both hosts use the same local `due-local` marketplace. Its default root is
`$XDG_DATA_HOME/due`, or `~/.local/share/due` when XDG_DATA_HOME is unset. Override
it with `--install-dir /absolute/path/to/due`. Use `--claude-bin` or `--codex-bin`
for a nonstandard host executable. Use identical options for preview and apply.
`--install-dir` selects package files, not a separate host profile: apply still
registers the plugin in the selected hosts' user configuration. For isolated
acceptance, launch Due with a temporary child-process home and separate native
`CLAUDE_CONFIG_DIR` / `CODEX_HOME` directories, and inspect those hosts' inventories.

Keep the managed directory in place; it replaces the checkout as the plugin's
source. `plugin install` neither copies nor replaces the Due binary, which must remain on
PATH in the host's process environment.

Dry-run reads local filesystem metadata and resolves executables, but writes no
files and starts no host process. It reports missing selected hosts as not ready
with exit 1. It does not prove authentication, native plugin-command support or
host policy. Apply inspects native marketplace/plugin listings, registers the
local marketplace when absent, and installs the bundled skills through the host
CLI. Existing matching marketplace registrations are retained. An existing
Claude user installation is updated; Codex uses its native `plugin add` command.
Conflicting marketplace roots are reported instead of overwritten.

### Opt in to MCP or the session-start hook

```sh
due plugin install --mcp --hook --dry-run
due plugin install --mcp --hook
due plugin status
```

Use either option on its own or combine them. `--mcp` requires a build with
`mcp-stdio`. It writes `plugin/due/.mcp.json` under the managed marketplace
root and references it from both native manifests. The host launches the
absolute path of the executable that ran setup with the single argument
`mcp`. The server uses the directory where the host starts it. That
directory confines the MCP `run` tool. With the `recall` feature, the Recall
tools can read every available Claude Code and Codex session on the machine.

`--hook` requires a build with `recall`. The five-second SessionStart hook
runs `due recall hook session-start` with the selected provider to give the
session its own ID for Recall filters. For Claude Code, setup writes
`plugin/due/hooks/hooks.json` in the package. For Codex, it atomically edits
`$CODEX_HOME/hooks.json` (default `~/.codex/hooks.json`). The Codex home
directory must already exist. Existing JSON must have the expected shape
and be a regular file. Due preserves the file mode on Unix and refuses to
replace a hard-linked file. Other entries and keys retain their values, though
the JSON formatting may change. An identical user-managed hook is reported
as present and left in place.

Reinstall with only the options you want to keep for the selected hosts,
using the same package directory. Hooks for unselected hosts keep their
previous settings. The MCP declaration is shared. Select every registered
host to add, remove, or change it. Use `--host both` when both hosts are
registered or when the package predates host tracking. Claude Code picks up
package changes on its next plugin update. Select Codex to change its user
hook, with the same `CODEX_HOME` used at install.
`due plugin uninstall` removes the plugin and its integrations.
Codex removal matches the exact recorded group. Due deletes an empty
`hooks.json` it created and keeps a preexisting file, including any empty
configuration it already contained.

Setup registers the package. With `--mcp`, the host starts the server when it
loads the plugin. In Codex, a `[mcp_servers.due]` table in
`$CODEX_HOME/config.toml` takes precedence over the plugin server. With
`--hook`, Codex asks you to trust a new or changed hook with `/hooks` before
it runs. Due reports whether the hook is installed and does not read trust.
Native registration commands have a 30-second deadline and a
64-KiB limit per output stream. Argument vectors are passed directly, without a
shell. Native output received before cancellation or timeout is retained in the failed
step; output-limit failures retain a capped prefix and mark its stream as
truncated. Host output can include local paths; inspect it before sharing.

Start a new host session or reload plugins after installation or an update. The
entry point is `due:delegate`, a short skill that routes agents to `due -h`,
`due --help`, `due COMMAND --help` and `due skills` in the installed binary. Its
guides (`overview`, `run`, `profiles`, `contracts`, `observe`, and `rpc` where
built) cover one-shot work, profiles and raw RPC clients without a source
checkout or website. The package also installs `due:work-loop`, a short skill
for an order larger than one assignment that routes to the `work-loop` guide
in the binary, and `due:recall`, which searches and reads past sessions. The
recall skill uses `due recall` or a configured Due MCP server. It requires a Due
build with the `recall` feature.
Native host registration succeeding is distinct from verifying skill discovery in
a fresh session. Codex uses the [official local-plugin workflow](https://developers.openai.com/plugins/build/plugins).

### Updating and recovering setup

After upgrading Due, repeat `due plugin install` with the same host, directory
and integration options. Due builds the package from files embedded in that
executable. Both native manifests and the Claude marketplace entry use the
source plugin version plus build metadata, for example
`0.2.1+due.0123456789abcdef`. The hash covers the packaged files and any managed
Codex hook command. Changing a skill or a registered command gives hosts a new
version to cache. Moving a skills-only installation leaves its version unchanged.

`due plugin status` reports an update when the installed version differs from
the expected version, a bundled file is missing, or the legacy root manifest
remains. Older packages can still be uninstalled. After updating, verify the
bundled skills in a fresh host session.

If a fresh session still shows stale content, use the host's plugin manager
to inspect and refresh the installation. Binary-only guide changes do not
require a plugin refresh when the packaged skills are unchanged.

The managed directory is identified by `.due-install.json`. Setup refuses a
nonempty unmanaged directory, symlinked package entries or unexpected files,
so choose an empty directory rather than pointing it at a repository or an
existing host configuration directory. Managed package files are refreshed;
customize a separate copy rather than editing them. A `.due-init.lock` prevents
concurrent install and uninstall operations. After an interrupted operation,
confirm no plugin command is active before inspecting/removing a stale lock and
re-running. `.due-install.json` also records which hosts were registered against
the directory, which decides when an uninstall may delete it.
Markers with optional package files or a managed Codex hook use format
version 2. Current Due builds read versions 1 and 2. Older installers
that only support version 1 refuse a version 2 package. Use a current
build to remove the optional integrations before rolling back.

JSON output includes `status`, `plan`, `files_written`, `completed_steps`,
`skipped_steps`, `failed_step` and `error`, with `schema_version` and `cli_version`.
It is a setup report, not a `due run` result. `planned` and `installed` exit 0;
`not_ready` and `partial_install` exit 1. Cancellation exits 130 with status
`cancelled`, after stopping the owned native setup processes. Argument errors
exit 2. A partial installation retains package files and earlier successful host steps. Fix the
reported prerequisite or host error, inspect existing effects, and explicitly
re-run setup. Due does not roll back or automatically retry host operations.

### Migrating a checkout-based installation

`due-dev` remains the legacy source-checkout marketplace. The new managed
installer uses `due-local`; it does not remove an existing `due-dev` registration.
Avoid two active copies by explicitly migrating the old registration. Inspect the current host plugin
list, remove the old Due plugin and marketplace when no longer needed, then run
`due plugin install` and verify only the intended delegate skill is enabled. For Codex:

```sh
codex plugin remove due@due-dev
codex plugin marketplace remove due-dev
due plugin install --host codex
```

Use the Claude plugin manager's equivalent commands for a legacy Claude setup.
Other plugins and host settings are left to the native host. The checked-in
[`plugin/due`](https://github.com/joshrotenberg/due/tree/main/plugin/due) package remains the canonical skill/manifest source
and can still be used by plugin authors; it is included at compile time.

## Choose how agents use Due

The plugin is a scoped entry point, not a global delegation mandate. It directs
agents to the installed binary's guidance and lets the caller choose `due run`,
`due mcp`, or an independent RPC client for the authorized assignment.
Installation does not require reports for every run or periodic A/B comparisons.

The earlier source-trial policy is retired. If you previously added a `Due source
trial` block to global `AGENTS.md`, `AGENTS.override.md`, or `CLAUDE.md`, review and
remove that block when you no longer want its separate restrictions. Due does
not edit those files. Preserve unrelated instructions and start a fresh host
session after changing its global guidance. See [caller policy](driving/caller-policy.md)
for the current scope and verification contract.

## Check installation without a provider call

```sh
due -h                         # Short help; --help adds examples
due skills list --output json
due skills show overview
due skills show run
due skills show profiles
due skills show mcp            # Only if `due -h` lists mcp
due skills show rpc            # Only if `due -h` lists rpc
due rpc --help
due schema request
due run --request examples/profile.json --provider codex \
  -p 'Explain this repository without changing files.' --dry-run --output json
```

Expect `status: planned` for the last command. Dry-run checks the merged task and
local preparation; it does not authenticate a provider or prove model support.
For an authorized live check, use a disposable directory containing a synthetic
text file, ask Due to read it, then check the result and unchanged file yourself.

In a fresh host chat, ask: “Use the Due plugin to inspect this scratch repository
without changing files.” Confirm it discovers `due`, reads the embedded guidance,
uses the chosen provider, and reports independently checked evidence. Installing
the package alone is not a successful behavioral smoke test.

## Update or remove

Choose the update procedure for the binary installation you actually use.
Preserve local changes before updating the checkout.

For a **Cargo-installed binary**, reuse your original `--root` and feature
flags when applicable:

```sh
git pull --ff-only
cargo install --path crates/due-cli --locked --force
due --version
git rev-parse HEAD
```

For a **checkout symlink**, use the pull-and-build procedure in
[checkout installation](#run-the-release-binary-from-the-checkout). Do not run
`cargo install --force` in that mode.

After updating the binary, refresh its managed plugin with `due plugin install`
using the same host and directory options.

### Roll back the binary and plugin

Keep a copy of the working executable before updating. Before going back to a
version without the `recall` skill, run `due plugin uninstall` with the newer
binary and the same host and directory options used at install time. The
older binary refuses the newer skill file during both install and uninstall.

Then restore the saved executable or repoint your checkout symlink to the saved build. Check
`command -v due` and `due build-info --output json` from the environment where
your host launches Due.

Run `due plugin install` with the restored executable and the same host and
install directory options. It writes the plugin bundled with that build. Confirm the
restored `due:delegate` skill in a fresh host session. This procedure restored
both the CLI and the skill in disposable Claude Code 2.1.317 and Codex CLI
0.165.0 configurations on macOS.

### Remove the plugin or CLI

To remove the plugin, preview and then apply the uninstall with the same host
and directory options you installed with:

```sh
due plugin uninstall --dry-run
due plugin uninstall
due plugin status
```

For each selected host, `uninstall` reads the host's marketplace and plugin
listings, uninstalls `due@due-local` when it is installed, and removes the
`due-local` marketplace when it is registered at the managed directory. These
are the host's own commands:

```sh
codex plugin remove due@due-local --json
codex plugin marketplace remove due-local --json
claude plugin uninstall due@due-local --json --scope user
claude plugin marketplace remove due-local --json --scope user
```

Steps with nothing to remove are skipped, so repeating an uninstall succeeds.
A `due-local` marketplace registered at another location is reported and left
in place: pass that location as `--install-dir`, or remove it with the host
commands above. A host that fails does not stop the next host; its earlier
steps stay applied, the directory is kept, and the same command can be re-run.
If the Codex CLI is unavailable, Due can still remove its recorded
SessionStart hook and clear its ownership record. The report shows the hook
outcome and returns `partial_uninstall` because native removal is pending.
If the hook was deleted by hand, Due clears the record.

The managed directory is deleted once every selected host is uninstalled and
no other host is recorded as using it. With the default of both hosts it is
always deleted on success. With `--host claude` or `--host codex` it is kept
while the other host is recorded in `.due-install.json`, or when that file was
written by a Due version that did not record hosts; uninstall both hosts to
delete it then. Only the files Due wrote are deleted, and a directory holding
anything else is refused before any host command runs.

`--dry-run` resolves the selected host executables and reads the directory's
metadata, but starts no host process and changes nothing. The JSON report has
`status`, `plan`, `hosts` (one `plugin` and `marketplace` outcome for each
host: `removed`, `absent`, `failed`, `not_attempted`, or `planned` in a dry
run), the Codex `hook` outcome, `directory` (`removed`, `kept`, `absent` or
`failed`, with a `reason`), `files_removed`, `files_written` (files rewritten
during removal, such as `hooks.json` or a retained package marker),
`completed_steps`, `skipped_steps`, `failed_steps` and
`error`. `planned` and `uninstalled` exit 0; `not_ready` and
`partial_uninstall` exit 1; cancellation exits 130.

`due plugin status` changes nothing. It runs each selected host's `plugin list`
and `plugin marketplace list` commands and reports, for each host, a `state`
(`installed`, `not_installed`, `unavailable` when the host CLI is not found, or
`unknown` when the listing failed), the `version` and `enabled` values the host
reports, and whether the marketplace is `registered` at the managed directory,
`elsewhere` or `absent`. The `mcp` and Claude `hook` fields describe the
managed package declarations for a registered, installed plugin.
For Codex, status reads `$CODEX_HOME/hooks.json` and reports whether the
matching hook is present and managed by Due. A different recorded path
makes the hook unknown (`null` in JSON) and the diagnostic names both paths.

`due plugin status --dry-run` returns `planned` with exit 0 after resolving
the paths. Available hosts have `unknown` plugin and marketplace states,
and host-reported version and enabled values are unknown. Due infers
Claude's `mcp` and `hook` from the marker's recorded Claude registration,
option flags, and the corresponding files. It still reads the Codex hook file.

In the status report, `bundled_version` is the base version from the source
manifest. Compare `package.version` on disk with `expected_version`, the hashed
version this executable would install with the same integrations.
`package.update_available` indicates that the managed package needs refreshing.

Install and status warn when an MCP or managed hook command uses a versioned
executable path, such as a Homebrew Cellar or Nix store path. The registration
will break when that version is removed. Rerun `due plugin install` with the
same options after upgrading to register the new executable. Running Due
through a stable symlink also works where the platform preserves that path.
On Linux the recorded path is the resolved target, even when Due was invoked
through a symlink. Check `plan.binary` with
`due plugin install --dry-run --output json`.

Status exits 0 when each selected host was inspected or is unavailable and
hook inspection succeeds. Incomplete inspection exits 1.

No background cleanup is installed. For a legacy `due-dev` registration, follow
the [migration](#migrating-a-checkout-based-installation) instructions instead.

To remove a Cargo-installed binary, use `cargo uninstall due-cli`. If you
installed with `--root`, pass the same root when uninstalling. For a checkout
symlink, remove the verified symlink and restore the saved executable if desired;
Cargo does not reliably track manually installed symlinks. Do not remove the
checkout until no active runs or plugin registrations use it.

Uninstalling the plugin does not uninstall the CLI.
See [dogfooding and issue reports](dogfooding.md) for what to capture when a step
fails, and the [CLI reference](run/index.md) for execution semantics.
