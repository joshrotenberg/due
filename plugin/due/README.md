# Due plugin

The delegate skill helps an agent give a bounded assignment to Claude Code or
Codex and verify the outcome. The default path uses the local Due CLI. Start
with `due run` for one turn and use `due skills show overview` to discover other
commands and installed guides.

A host with a Due MCP connection can use the same skill for resident workers
and follow-ups. Install with `due plugin install --mcp` to write `.mcp.json`
in the package and reference it from both host manifests. It launches the
absolute Due executable with `mcp`, using the directory where the host starts
it. That directory bounds the `run` tool. With Recall built in, the Recall
tools can read every available Claude Code and Codex session on the machine.
A `[mcp_servers.due]` table in Codex's `config.toml` takes precedence over
the plugin server. See `due skills show mcp` for tool details and named profiles.

CLI delegation needs `due` on PATH. The machine running the worker needs an
installed and authenticated provider CLI. Installation starts no model work.
The former source-trial and A/B requirements are retired.

The work-loop skill is for an order larger than one assignment, such as a
backlog of issues or one change with independent review. It is a short entry
that sends the calling agent to `due skills show work-loop`, where the
procedure lives: split the order into pieces, run each piece through a Due
worker in its own workspace, check every result, and keep a board and an inbox
on disk.

The `due:recall` skill searches and reads past Claude Code and Codex sessions.
It uses `due recall` by default or `recall_find`, `recall_search`, and `recall_sessions` when
the host has them through Due MCP. It requires a build with the `recall` feature.

Use `due plugin install --dry-run`, then `due plugin install` to install for
both hosts, or select `--host claude` or `--host codex`. Reload plugins or start
a fresh host session after installation. Add `--hook` to install the five-second
Recall SessionStart hook in the Claude package's `hooks/hooks.json` and in
Codex's `$CODEX_HOME/hooks.json` (default `~/.codex/hooks.json`). Trust a new
or changed hook with `/hooks` in Codex before it runs. `--mcp`
requires `mcp-stdio` and `--hook` requires `recall`. Repeat setup with the
options you want to keep, or run `due plugin uninstall` to remove the plugin
and its integrations. `due plugin status` reports both options per host.
