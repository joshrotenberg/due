# Plugin

The plugin delivers Due's skills, and optionally its MCP server and a
session-start hook, to the two hosts: Claude Code and Codex. `due plugin`
writes a local package and registers it through each host's own plugin
commands. It starts no model work, changes no credentials, and does not
install Due or the providers.

## Skills

The skills are Markdown files that ship with Due. An installation MUST serve
the same file contents three ways: installed by the plugin, printed by
`due skills`, and listed over MCP. They MUST be available without a source
checkout, a provider or a network connection.

| Skill | Kind | Files |
| --- | --- | --- |
| `delegate` | tool | `SKILL.md`, and `references/` with `run`, `contracts`, `observe`, `use-cases`, `resident` |
| `sessions` | tool | `SKILL.md` |
| `recall` | tool | `SKILL.md`. Only in builds with Recall. |
| `pilot` | tool | `SKILL.md`. Only in builds with Pilot. |
| `setup` | tool | `SKILL.md`, and `references/` with `overview`, plus `mcp`, `repl` and `rpc` in builds that have those commands |
| `configure` | tool | `SKILL.md`, and `references/` with `requests`, `environment`, `providers` |
| `work-loop` | example | `SKILL.md` |

A file whose command is not in the build MUST NOT be installed or listed.
An update MUST remove a skill file that an earlier release installed and
the current build does not ship, such as `delegate/references/profiles.md`,
which moved to `configure/references/requests.md`.

| Access | Behavior |
| --- | --- |
| `due skills` or `due skills list` | Lists entry skills with kind and description. `--all` adds reference files. |
| `due skills show NAME` | Prints one file verbatim. NAME is an entry name, a reference path with or without `.md`, or a legacy guide name such as `run`, `session`, `profiles` or `mcp`. |
| `--output json` | A document with `schema_version: 1` and `cli_version`. `list` adds the skills metadata. `show` adds the file content. |
| Unknown name | Kind `invalid_input`, exit code 2. JSON mode prints a versioned error document. |
| MCP | Each entry skill is listed as `due/NAME` with its reference files, readable as `skill://due/NAME/...` resources. |

## Package

The managed package directory is chosen in this order:

| Condition | Directory |
| --- | --- |
| `--install-dir DIR` | `DIR` |
| `XDG_DATA_HOME` is set, nonempty and absolute | `due` under it |
| `XDG_DATA_HOME` is set, nonempty and relative | An error. Use `--install-dir`. |
| Otherwise, `HOME` is set and nonempty | `.local/share/due` under it |
| Otherwise | An error. Use `--install-dir`. |

The same directory MUST be used for install, status and uninstall.

The hosts require these files and names. They are part of the contract:

| Path in the package | Content |
| --- | --- |
| `.claude-plugin/marketplace.json` | Claude marketplace `due-local` listing plugin `due` at `./plugin/due`. |
| `.agents/plugins/marketplace.json` | Codex marketplace `due-local` listing plugin `due` at `./plugin/due`. |
| `plugin/due/.claude-plugin/plugin.json` | Claude plugin manifest. |
| `plugin/due/.codex-plugin/plugin.json` | Codex plugin manifest, with `skills: "./skills/"` and the interface block. |
| `plugin/due/README.md` | Package readme. |
| `plugin/due/skills/SKILL/...` | The skill files enabled in the build. |
| `plugin/due/.mcp.json` | Only with `--mcp`. |
| `plugin/due/hooks/hooks.json` | Only with `--hook` for Claude. |

The plugin ID is `due@due-local`.

Due also keeps a marker in the package directory that records what it wrote
and for whom: the Due version, the hosts whose registration uses the
directory, the options in effect, and the exact Codex hook group it added.
Ownership decisions below are made from the marker. A package directory
without a marker is not Due's.

### Version

The installed plugin version has the form `BASE+due.SUFFIX`, or
`BASE.due.SUFFIX` when the base already carries build metadata. `BASE` is
the version of the bundled manifest.

- The suffix MUST change whenever the content of any installed package file
  changes, and whenever the managed Codex hook command changes.
- The suffix MUST stay the same when nothing a host loads has changed.
  Reinstalling an unchanged skills-only package, or moving it to another
  directory, keeps the version.
- The MCP declaration and the hook commands contain the absolute path of the
  Due executable. Installing from another executable path therefore changes
  the version when those options are on.

Hosts use the version to decide whether to refresh their copy, so a suffix
that fails to change leaves a host on stale skills.

## Options

| Option | Effect |
| --- | --- |
| `--host both\|claude\|codex` | Hosts to manage. Default `both`. |
| `--install-dir DIR` | The package directory. |
| `--claude-bin PATH`, `--codex-bin PATH` | Host executables. Default: `claude` and `codex` on `PATH`. |
| `--dry-run` | Resolve and report without writing files or starting a host. |
| `--mcp` | Install only. Add the MCP server declaration. |
| `--hook` | Install only. Add the session-start hook. |
| `--output text\|json` | A summary, or one versioned JSON report. |

## Install and update

Install and update are the same operation. Running `due plugin install`
again refreshes the package and the registration.

### Ownership

| Thing | Owner | Rule |
| --- | --- | --- |
| The package directory | Due, when the marker says so | A nonempty directory without the marker, unexpected files in it, and package entries that are symbolic links are refused. Due MUST NOT overwrite them. |
| The host registration | Each host, recorded in the marker | A host is recorded as a user of the directory only after all of its commands succeeded. |
| The MCP declaration | Both hosts together | Changing it while the other host is recorded as a user, or while the users are unknown, requires `--host both`. |
| The Claude hook file | The Claude registration | It follows `--hook` only when Claude is selected. An install for Codex alone keeps it as it is. |
| The Codex hook group | Due, only when Due added it | It follows `--hook` only when Codex is selected. A group that was already in the user's hooks file with identical content stays the user's: it is reported as unmanaged, not recorded, and never removed by Due. |
| A `due-local` marketplace registered at another location, or more than one of them | The user | An error. Due MUST NOT replace it. |

Omitting `--hook` on a reinstall removes the hook for the selected hosts
only. Omitting `--mcp` removes the MCP declaration, subject to the rule
above.

### Sequence and partial results

| Step | Action | If it fails |
| --- | --- | --- |
| 1. Plan | Resolve the directory, the selected host executables and the hook change. Read nothing from the hosts. | Status `not_ready`. Nothing was changed. A dry run ends here with `planned`. |
| 2. Lock | Create the package directory when it is missing and take the install lock in it. | Status `partial_install` with an error that names the lock. No package file was changed. |
| 3. Package | Remove files of an earlier layout or of options now off. Write the marker. Then replace each package file, one at a time, each atomically. | Status `partial_install`, `failed_step` null, `error` set. The directory can hold a mix of old and new files under a marker that already describes the new options. |
| 4. Host commands | For each selected host, Claude first, run the host commands below. | Status `partial_install`, or `cancelled`, with `failed_step` naming the command. The package and every earlier successful command remain. |
| 5. Finish the host | After a host's last command, record the host in the marker. For Codex, then apply the hook change to the user's hooks file and record it. | Status `partial_install`, `failed_step` null, `error` starting with the host name. The host's plugin stays registered. A hook file that was written is restored when the marker could not be updated. |

Consequences a caller can rely on:

- The Codex plugin is registered before its hook is written. A failure of
  the hook step leaves a registered plugin without the hook.
- `failed_step` is set only for a failed host command. A local failure in
  steps 2, 3 or 5 leaves it null, and `error` carries the reason.
- Nothing is rolled back, except the hooks file in step 5.
- Rerunning the same install converges. Every step is safe to repeat: an
  existing matching marketplace registration is kept, Claude runs `install`
  or `update` depending on whether the plugin is listed, and files are
  replaced whole.
- The exception is the lock. A plugin command that was killed leaves its
  lock behind, and later commands fail until that file is removed by hand.

Host commands, run without a shell:

| Order | Claude Code | Codex |
| --- | --- | --- |
| 1 | `plugin marketplace list --json` | `plugin marketplace list --json` |
| 2 | `plugin marketplace add DIR --json --scope user` | `plugin marketplace add DIR --json` |
| 3 | `plugin list --json` | none |
| 4 | `plugin install due@due-local --json --scope user` | `plugin add due@due-local --json` |
| 5 | `plugin update due@due-local --scope user --json` | none |

A step whose effect already holds is skipped and reported in
`skipped_steps`. Each host command is bounded in time and in captured
output.

### MCP registration

With `--mcp`, both plugin manifests carry `"mcpServers": "./.mcp.json"` and
the file is:

```json
{"mcpServers":{"due":{"type":"stdio","command":"DUE","args":["mcp"]}}}
```

`DUE` is the absolute path of the Due executable that ran the install. The
host starts the server in the host's starting directory, which becomes the
server's [working directory](surfaces.md#mcp-server). A `[mcp_servers.due]`
table in the Codex configuration takes precedence over the plugin's server.

### Hook

With `--hook`, the host runs this command at session start, with a 5 second
timeout:

```text
'DUE' recall hook session-start --provider PROVIDER || true
```

It is specified in [Recall](recall.md#command-behavior). For Claude the hook
is `plugin/due/hooks/hooks.json` inside the package. For Codex, Due adds one
group to `hooks.SessionStart` in `hooks.json` under the Codex home, which
MUST exist. Codex asks the user to trust a new or changed hook before it
runs. Due does not read or set that trust.

Current behavior (non-normative): when the executable path looks
version-specific, the report carries a warning, because removing that version
breaks the MCP and hook registrations.

### Compatibility notes: package internals

Non-normative. The marker is `.due-install.json` and the lock is
`.due-init.lock`, both in the package directory. The version suffix is 16
hexadecimal digits taken from a SHA-256 over the package files and the
managed Codex hook group. Each host command is limited to 30 seconds and 64
KiB of captured output per stream.

## Uninstall

| Step | Action |
| --- | --- |
| 1 | Per selected host, list marketplaces and plugins. |
| 2 | Uninstall `due@due-local` when it is installed: `plugin uninstall` for Claude, `plugin remove` for Codex. |
| 3 | Remove the `due-local` marketplace when it is registered at the managed directory: `plugin marketplace remove due-local --json`. |
| 4 | For Codex, remove the exact hook group recorded in the marker, even when the Codex executable is unavailable. A group Due did not record is left alone. |
| 5 | Delete the package directory when every selected host is uninstalled and the marker records no other host. |

- Steps with nothing to remove are skipped, so repeating an uninstall
  succeeds.
- A `due-local` marketplace registered elsewhere is reported and left alone.
- Due removes only files it wrote. A directory with unexpected entries is
  kept and reported.
- With one host selected, the directory is kept while the other host is
  recorded as using it, or when the marker does not record its hosts.
- A host that fails does not stop the next host. The report lists failures
  in `failed_steps`, at most one per host, and gives each host's outcome for
  its plugin, marketplace and hook in `hosts`.
- Earlier successful steps stay applied and the directory is kept. Rerunning
  the same uninstall converges.

## Status

`due plugin status` reads local files and runs only each host's
`plugin list` and `plugin marketplace list` commands. It writes nothing.

| Report field | Content |
| --- | --- |
| `bundled_version` | The base version in the executable. |
| `expected_version` | The version this executable would install with the package's current options. |
| `package` | Whether the package is present, its version, the Due version that wrote it, and whether an update is available. |
| `hosts` | Per host: whether the plugin is installed, the version and enabled state the host reports, where the marketplace is registered, and whether MCP and the hook are present. |

An update is available when the package version differs from the expected
version, when files are missing, or when a manifest from an older layout is
present. A host whose executable is not found is reported as unavailable.
For Codex, a configuration entry that overrides the plugin's MCP server is
reported as `mcp_config: "overrides_plugin"`.

## Reports and exit codes

Each command's JSON report has `schema_version: 1`, `cli_version`, `status`
and `error`. Install and uninstall also report the plan, the files written
and removed, and the completed and skipped host steps. Install reports one
`failed_step`, which is null when no host command failed. Uninstall reports
a list, `failed_steps`, and a `directory` outcome of `removed`, `kept`,
`absent` or `failed`.

| Command | `status` values | Exit 0 for |
| --- | --- | --- |
| `install` | `planned`, `installed`, `partial_install`, `not_ready`, `cancelled` | `planned`, `installed` |
| `uninstall` | `planned`, `uninstalled`, `partial_uninstall`, `not_ready`, `cancelled` | `planned`, `uninstalled` |
| `status` | `planned`, `reported`, `incomplete`, `not_ready`, `cancelled` | `planned`, `reported` |

Other statuses exit 1, except `cancelled`, which exits 130. A usage error
exits 2.
