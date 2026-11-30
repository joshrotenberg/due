# Introduction

Due is a toolkit for running, managing, and searching Claude Code and Codex
sessions. Use whichever provider you already have installed and authenticated.
The provider supplies its native tools and permissions. The caller supplies the
assignment and verifies the result.

For agent callers, the usual entry point is the [Due plugin](plugin.md). Its
skills teach Claude Code and Codex to delegate work through Due, verify the
result, and look up earlier sessions. Follow [Install](install.md) to build Due
and register the bundled plugin.

Due has two [session drivers](driving/index.md). Use [`due run`](run/index.md)
for one headless turn and [`due pilot`](driving/pilot.md) for a provider TUI a
person can watch or take over. Use [`due session`](sessions/index.md) to inspect
live activity and [`due recall`](sessions/recall.md) to search saved history.
[MCP](mcp/index.md) and [JSON-RPC](mcp/rpc.md) let clients supervise resident
workers.

## First turn

After installation, run the command for your configured provider.

```sh
due run --provider claude -p "Summarize this repository"
due run --provider codex -p "Summarize this repository"
```

For a script or agent caller, pass the assignment over stdin and request the
versioned JSON result.

```sh
due run --provider codex --stdin --output json < task.txt > result.json
```

Run `due build-info --output json` to record the installed version, source
revision, and features. The [reference](reference.md) links to the installed
help and JSON schemas.

## Source and examples

The repository has a Rust consumer, a Node caller, and offline result
validation under [examples](https://github.com/joshrotenberg/due/tree/main/examples).
See [Contributing](https://github.com/joshrotenberg/due/blob/main/CONTRIBUTING.md)
for workspace commands and CI.

Due is licensed under either the
[Apache License, Version 2.0](https://github.com/joshrotenberg/due/blob/main/LICENSE-APACHE)
or the [MIT license](https://github.com/joshrotenberg/due/blob/main/LICENSE-MIT),
at your option.
