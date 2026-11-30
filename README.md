# Due

Due delegates bounded work to Claude Code or Codex from one command line. Start
a worker for a single assignment, keep a session for follow-up, or supervise
multiple workers over MCP. Use whichever provider you already have installed
and authenticated. Native tools and permissions come from the provider, and the
caller supplies the assignment and verifies the result.

Read the [Due documentation](https://joshrotenberg.github.io/due/).

## Install and run

Build from source with Rust 1.90 or newer.

```sh
git clone https://github.com/joshrotenberg/due.git
cd due
cargo install --path crates/due-cli --locked
due --version
```

Use the provider you have configured.

```sh
due run --provider claude -p "Summarize this repository"
due run --provider codex -p "Summarize this repository"
```

For a script or agent caller, pass the assignment over stdin and request the
versioned JSON result.

```sh
due run --provider codex --stdin --output json < task.txt > result.json
```

Use `due -h` for a command list, `due COMMAND --help` for examples and options,
and `due skills list` for the guides embedded in your build. Run
`due build-info --output json` to record its version, source revision, and
features. See the [installation guide](docs/src/install.md) for smaller builds,
plugin setup, updates, and rollback.

## Choose an interface

| Interface | When to use it |
| --- | --- |
| `due run` | Run one foreground assignment. Use `--resume ID` to continue saved native history in a later invocation. See the [CLI reference](docs/src/run/index.md). |
| `due session` | List, inspect, follow, and wait on local Claude Code and Codex sessions. See [Sessions](docs/src/sessions/index.md#sessions). |
| `due pilot` | Drive a Claude Code or Codex TUI that a person can watch or take over. Needs the `pilot` feature and tmux. See [Pilot](docs/src/driving/pilot.md#pilot). |
| `due recall` | Search and read past Claude Code and Codex sessions. See [Recall](docs/src/sessions/recall.md#recall). |
| `due repl` | Use Due's MCP tools in a terminal with a separate installation of mcp-repl. See [REPL](docs/src/mcp/repl.md#repl). |
| `due mcp` | Give an MCP client multiple live workers, named profiles, follow-ups, session items, and approval handling over stdio. See the [MCP guide](crates/due-cli/embedded-skills/mcp/SKILL.md). |
| `due rpc` | Control a single resident worker from a custom JSON-RPC stdio client. Needs the `rpc` feature. See the [wire reference](docs/src/mcp/rpc.md). |
| `due plugin` | Install, inspect, or remove the bundled `due:delegate`, `due:work-loop`, and `due:recall` skills in Claude Code, Codex, or both, with `install`, `status`, and `uninstall`. See the [plugin setup guide](docs/src/install.md#install-the-bundled-plugin). |

The default build includes `due run`, `due recall`, and `due mcp`, including
the `recall_search`, `recall_find`, and `recall_sessions` MCP tools. On Unix it
also includes `due repl`. Configure an MCP client to launch
`due mcp --cwd /path/to/workspace`. The delegate skill uses the CLI by default
and can use a Due MCP server configured by the host operator.

`due script`, the `due-harness` crate, `examples/harness`,
`examples/session-harness`, `examples/rpc-languages`, and their docs moved to
the `park/harness` branch. `due rpc` remains available through the opt-in
`rpc` Cargo feature.

Preview plugin setup with `due plugin install --dry-run`. Select one host with
`due plugin install --host claude` or `due plugin install --host codex`. Check
the result with `due plugin status` and remove it with `due plugin uninstall`.
The installed skill finds the `due` executable on the host's PATH.

## Profiles, results, and traces

Use `--request FILE` to reuse a versioned JSON profile. Supply the prompt on
each invocation and override profile values with explicit flags as needed.
Use `--dry-run` to inspect the resolved executable, arguments, and workspace.
For saved Codex sessions, start with the
[workspace profile and resume recipe](docs/src/run/native.md#reusable-codex-workspace-profile).

```sh
due run --request examples/profile.json --stdin --dry-run --output json < task.txt
due run --request examples/profile.json --stdin --output json \
  --trace-file run.jsonl < task.txt > result.json
due trace summarize run.jsonl --output json
```

Use `due schema request`, `due schema result`, and `due schema trace` to inspect
the contracts shipped in your executable. Use `--schema FILE` to request
structured output and validate the returned answer in your caller. For
unattended work, give the worker a task-specific time limit and grant only the
provider permissions needed for the assignment. See the
[CLI reference](docs/src/run/index.md) and [caller policy](docs/src/driving/caller-policy.md).

## Documentation and development

- The [installation](docs/src/install.md) and [troubleshooting](docs/src/troubleshooting.md)
  guides cover PATH, native host setup, source builds, and recovery.
- The [delegation design](docs/src/internals/delegation-interface.md) describes the workspace
  crates, session ownership, and adapter boundaries.
- The [examples](examples) include a Rust consumer, a Node caller,
  and offline result validation.
- The [contributor guide](CONTRIBUTING.md) covers workspace commands and CI.
  The [release readiness plan](docs/src/internals/release-readiness.md) tracks packaging
  and acceptance checks.
- The [issue reporting guide](docs/src/dogfooding.md) explains what to capture when a
  provider or Due behaves unexpectedly.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
