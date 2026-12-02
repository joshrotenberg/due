# Due plugin

The plugin installs the Agent Skills that ship with this Due executable.
Use `delegate` for a bounded assignment, `sessions` for live session status,
`setup` for plugin and client configuration, and `configure` for request
profiles, access, environment and plugin options. Builds with Recall add
`recall` for past sessions. Pilot builds add `pilot` for interactive TUIs.
`work-loop` is a suggested workflow for larger orders. Follow your
repository's own process.

Each directory under `skills/` has a complete `SKILL.md`. Detailed guides
live in `delegate/references/`, `setup/references/` and
`configure/references/`. Use `due skills list` for entry names and kinds, or
`due skills list --all` to include references.
`due skills show run` and `due skills show delegate/references/run` both
print the installed one-shot CLI guide.

Use Due MCP tools when the host provides them and the CLI as the fallback.
Install with `due plugin install --mcp` to register the server with both
hosts. The server also provides the same skill files over the Skills
extension. Call `skills/list` for frontmatter, file URIs, sizes and digests,
then `resources/read` on a URI such as `skill://due/delegate/SKILL.md`.

The server's starting directory bounds the `run` tool. Recall tools can
read sessions across projects. A Codex `[mcp_servers.due]` configuration
takes precedence over the plugin's server. The machine running a worker
needs an installed and authenticated provider CLI.

Use `due plugin install --dry-run`, then `due plugin install` to install for
both hosts, or select `--host claude` or `--host codex`. Reload plugins or start
a fresh host session after installation. Add `--hook` to install the five-second
Recall SessionStart hook in the Claude package's `hooks/hooks.json` and in
Codex's `$CODEX_HOME/hooks.json` (default `~/.codex/hooks.json`). Trust a new
or changed hook with `/hooks` in Codex before it runs. `--mcp`
requires `mcp-stdio` and `--hook` requires `recall`. Repeat setup with the
options you want to keep, or run `due plugin uninstall` to remove the plugin
and its integrations. `due plugin status` reports both options per host.
