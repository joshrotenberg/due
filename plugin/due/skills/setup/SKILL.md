---
name: setup
description: Install the bundled Due plugin or connect a host to Due through stdio MCP, a terminal REPL or raw JSON-RPC.
metadata:
  kind: tool
---

# Set up Due

Install the Due binary for your platform on PATH. From a source checkout with
cached dependencies, use
`cargo install --offline --locked --path crates/due-cli`. Install the provider
CLI on the machine that will run workers. Authenticate the selected provider
there. Use `due -h` to see the commands available in this build.

1. Preview the bundled plugin with `due plugin install --dry-run`. Install with
   `due plugin install` for both hosts, or select `--host claude` or
   `--host codex`. Add `--mcp` to register Due's stdio server. On Recall builds,
   add `--hook` for the SessionStart hook. Repeat installation with the options
   you want to keep.
2. Reload plugins or start a fresh host session. Trust a new or changed Codex
   hook with `/hooks`. Run `due plugin status` to check installation and
   integrations per host. Remove the managed installation with
   `due plugin uninstall`.
3. To configure MCP directly, set the client command to the Due executable and
   its arguments to `mcp --cwd /path/to/workspace`. A Codex config entry for the
   same server takes precedence over the plugin registration. Use the exposed Due
   tools when available. The host discovers skills through `skills/list`
   and reads their contents through `resources/read`.
4. For a terminal client on Unix with MCP enabled, install mcp-repl and run
   `due repl --cwd /path/to/workspace`. Without MCP, use Due's CLI commands.

File paths are relative to the skills root, the plugin's `skills/` directory.
For a path `PATH`, use `due skills show PATH` in the CLI or `skill://due/PATH`
over MCP.

For direct client setup, read `setup/references/mcp.md` (MCP builds) or
`setup/references/repl.md` (Unix MCP builds). To drive a raw JSON-RPC session,
read `setup/references/rpc.md` (RPC builds). For troubleshooting, see
`setup/references/overview.md`. To choose plugin options, profiles, access
and environment settings for workers, follow `configure/SKILL.md`.
