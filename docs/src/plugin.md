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

The skills-only plugin in [`plugin/due`](https://github.com/joshrotenberg/due/tree/main/plugin/due) provides
[`delegate`](https://github.com/joshrotenberg/due/blob/main/plugin/due/skills/delegate/SKILL.md),
[`work-loop`](https://github.com/joshrotenberg/due/blob/main/plugin/due/skills/work-loop/SKILL.md) for orders larger
than one assignment, and [`recall`](https://github.com/joshrotenberg/due/blob/main/plugin/due/skills/recall/SKILL.md) for
reading past sessions. The work-loop procedure is `due skills show work-loop`.
The `delegate` skill frames Due as an
independent worker and starts an agent with `due -h`, `due --help`,
`due COMMAND --help`, `due skills list --output json` and `due skills show NAME`. The plugin requires local command
execution, Due on PATH, and the selected provider CLI installed and authenticated.
It follows the [Agent Plugins package format](https://agent-plugins.org/plugin-authors/build-an-agent-plugin).
The package does not install Due or a provider and does not change the caller's
authorization. See [install.md](install.md) for installation steps.

## Embedded guidance and contracts

Detailed guidance ships inside the executable, so it stays available alongside
the installed behavior without a source checkout, provider process, or network:

```sh
due -h                             # Short help: commands in this build
due --help                         # Long help: examples and cross-references
due run --help                     # Every subcommand has short -h and long --help
due skills                         # Names and short descriptions
due skills list --output json      # Versioned catalog for automated selection
due skills show overview           # Choose a mode, set up, troubleshoot, report
due skills show run                # Scope, execution, and verifying effects
due skills show profiles           # JSON profiles across run and RPC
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

`skills show` prints a complete Agent Skills `SKILL.md` by default. JSON catalog
and document output include `schema_version: 1` and `cli_version`; unknown names
return a structured `invalid_input` error and exit 2 in JSON mode. Normal argument
syntax errors use stderr and exit 2. These commands are read-only and do not need
a provider installation. The canonical instructions live in
[`embedded-skills/`](https://github.com/joshrotenberg/due/tree/main/crates/due-cli/embedded-skills) and are included at compile time;
changing them requires rebuilding the binary.

Short `-h` output lists commands and options compactly; `--help` adds examples
and detail. `due help COMMAND` also opens detailed help. The layout follows the
[CLI help style](internals/help-style.md). The `rpc` guide appears only in builds
that include `due rpc`.
Use `due -h` and `due skills` to see what an installed binary offers. Installed
guides are self-contained, so a source checkout or website is not required.

The entry skill stays small; load only the detailed guide relevant to the task.
The current contract concerns execution and returned data. Artifact and external
side effects still require the caller's independent verification.
