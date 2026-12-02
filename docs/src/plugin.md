# The Due plugin

## Setup

### Agent plugin

`due plugin install --dry-run` previews the bundled plugin's installation;
`due plugin install` applies it for both hosts, or use `--host claude` /
`--host codex` for one. The selected host CLI must be installed. Setup writes a
managed local marketplace and uses native plugin commands; it starts no model
work and does not change the binary, permissions, authentication or caller
policy. `due plugin status` reports, for each host, whether the plugin is
installed and at which version, and changes nothing. `due plugin uninstall`
removes the plugin and the marketplace registration from the selected hosts and
deletes the managed directory once no host uses it; `--dry-run` previews it.
Each command's `--output json` returns its own versioned report. See
[installation and recovery](install.md#install-the-bundled-plugin) for paths,
partial failures, update, removal and migration rules.

With `--mcp`, both native manifests reference `./.mcp.json`. In Codex status,
`mcp: true` means the installed plugin declares a server Codex would load.
If `$CODEX_HOME/config.toml` contains a `[mcp_servers.due]` table, status
also reports `mcp_config: "overrides_plugin"`. Codex uses that config entry
instead, and `mcp` stays true.

With `--hook`, Due adds a SessionStart hook to
`$CODEX_HOME/hooks.json`. Codex home defaults to `~/.codex`. Codex asks you
to trust a new or changed hook with `/hooks` before it runs. Status reports
whether the hook is installed. Due does not read hook trust.

The plugin installs one directory per entry skill under `skills/`. Each
`SKILL.md` contains a complete procedure. Use `delegate` for one assignment
and `sessions` for live session status. Use `recall` for past sessions and
`pilot` for interactive tmux control in builds with those features.
`setup` covers installation and client configuration, and `configure`
covers request profiles, access, environment and plugin options. The
`work-loop` example is an optional workflow for larger orders and defers to
the repository's process.

The delegate, setup and configure directories also contain `references/`
with the detailed guides. For example, the one-shot CLI guide is
`delegate/references/run.md`. The plugin, CLI and MCP server use the same
files. When the host exposes Due tools, use them first. The CLI provides
the fallback and the CLI-only commands. Launching workers requires an
authenticated provider on the machine running Due.

## Embedded guidance and contracts

Detailed guidance ships inside the executable, so it stays available alongside
the installed behavior without a source checkout, provider process, or network:

```sh
due -h                             # Short help: commands in this build
due --help                         # Long help: examples and cross-references
due run --help                     # Every subcommand has short -h and long --help
due skills                         # Names and short descriptions
due skills list --all --output json # Include supporting files and their paths
due skills show configure/references/requests
due skills show overview           # Choose a mode, set up, troubleshoot, report
due skills show run                # Scope, execution, and verifying effects
due skills show requests           # JSON profiles across run and RPC
due skills show configure          # Profile sets, access and plugin options
due skills show contracts          # Structured answers and result semantics
due skills show observe            # Progress, trace loss, and cancellation
due skills show session            # Local session history and live turns
due skills show recall             # Search and read past sessions
due skills show rpc                # Raw stdio client wire reference
due skills show mcp                # Configure a stdio MCP client
due skills show repl               # Use Due's MCP tools in a terminal
due skills show contracts --output json
due schema request                # Installed input contract as JSON Schema
due schema result                 # Installed result envelope contract
due schema trace                  # Installed progress record contract
due schema trace-summary          # Installed offline summary contract
due trace summarize run.jsonl --output json
```

`skills list` reports each entry's kind (`tool` or `example`).
`skills show` prints the selected file verbatim. It accepts an entry name,
a reference path with or without `.md`, and legacy guide names such as
`session`, `run` and `mcp`. JSON output includes `schema_version: 1` and
`cli_version`. An unknown name returns `invalid_input` and exit 2.

The [source tree](https://github.com/joshrotenberg/due/tree/main/plugin/due/skills)
is embedded at compile time. The plugin installs only the files enabled in
that build. MCP clients discover them with `skills/list` and read the listed
URIs, such as `skill://due/configure/references/requests.md`, with `resources/read`.

Short `-h` output lists commands and options compactly; `--help` adds examples
and detail. `due help COMMAND` also opens detailed help. The layout follows the
[CLI help style](internals/help-style.md). The `rpc` guide appears only in builds
that include `due rpc`.
Use `due -h` and `due skills` to see what an installed binary offers. Installed
guides are self-contained, so a source checkout or website is not required.

The entry skill stays small; load only the detailed guide relevant to the task.
The current contract concerns execution and returned data. Artifact and external
side effects still require the caller's independent verification.
