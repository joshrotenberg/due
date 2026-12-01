# Due plugin installer

`due-plugin` renders the local plugin with the Agent Skills enabled in this build, prepares the host command
plans, and manages installation, removal and inspection. The source assets live
in [`plugin/due`](../../plugin/due). Each operation returns a versioned report
for an embedding application to present. The Due executable owns argument
parsing, OS signal registration, and exit codes.

- `install` with `InstallOptions`, the Due executable path and version, writes
  the package and registers it in the selected hosts. Both hosts receive the
  source manifest version plus `+due.<hash>` for the package bytes and any
  managed Codex hook command. A versioned path in an MCP or hook command
  produces an advisory. Set
  `InstallOptions::dry_run` to preview package paths and native commands.
- `uninstall` with `UninstallOptions` removes the plugin and the marketplace
  registration from the selected hosts, then deletes the managed directory once
  no host is recorded as using it. A host that fails does not stop the next
  one. `UninstallOptions::dry_run` previews the commands and removals.
- `status` with `StatusOptions` runs only the hosts' listing commands and
  reports, for each host, whether the plugin is installed, its version, and
  where the marketplace is registered. The package report flags an available
  update when its installed version differs from what the supplied Due path
  would install, bundled files are missing, or a legacy root manifest remains.

Each function takes a factory for the caller's cancellation future. A dry run
never calls it.
