# Due plugin installer

`due-plugin` renders the local delegate, work-loop and recall package, prepares the host command
plans, and manages installation, removal and inspection. The source assets live
in [`plugin/due`](../../plugin/due). Each operation returns a versioned report
for an embedding application to present. The Due executable owns argument
parsing, OS signal registration, and exit codes.

- `install` with `InstallOptions`, the Due executable path and version, writes
  the package and registers it in the selected hosts. Set
  `InstallOptions::dry_run` to preview package paths and native commands.
- `uninstall` with `UninstallOptions` removes the plugin and the marketplace
  registration from the selected hosts, then deletes the managed directory once
  no host is recorded as using it. A host that fails does not stop the next
  one. `UninstallOptions::dry_run` previews the commands and removals.
- `status` with `StatusOptions` runs only the hosts' listing commands and
  reports, for each host, whether the plugin is installed, its version, and
  where the marketplace is registered. The package report flags an available
  update when the bundle contains files absent from the installation.

Each function takes a factory for the caller's cancellation future. A dry run
never calls it.
