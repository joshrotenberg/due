---
name: repl
description: Use Due's MCP tools interactively or run a single command with mcp-repl.
---

# Due REPL

`due repl` is available on Unix builds with the `mcp-stdio` feature. It starts
mcp-repl with the `mcp` subcommand of the executable at the path this command
was started from. If an update replaces the file there, the REPL starts the
replacement. If the file is removed, server startup fails.
Install mcp-repl separately with `cargo install mcp-repl`. Other installation
methods are in the [mcp-repl README](https://github.com/joshrotenberg/mcp-repl#install).
The mcp-repl options were checked with versions 0.5.1 and 0.5.2.

## Start a session

```sh
due repl
due repl --cwd /path/to/workspace
due repl --cwd /path/to/workspace --profiles workers.json
```

`--cwd` sets the server's working directory, which defaults to the directory
you launch from. `--profiles` loads a named worker catalog and limits the
server to resident worker tools. Put launcher options before arguments
forwarded to mcp-repl. A launcher option placed after them exits with status 2.
The executable path, `--cwd`, and `--profiles` must be valid UTF-8.

Due supplies `--` and the server command. Forward mcp-repl options such as
`--json` and `-e COMMAND`. A forwarded `--`, a bare positional word such
as `plugin`, or an option such as `--http`, `--config`, or `--scan` that
changes the target, configuration, or launch mode exits with status 2.

## Use tools

mcp-repl exposes each tool as a command with completion and `key=value`
arguments. In a session without a profile catalog, try these commands.

```text
run provider=codex prompt="Summarize the README"
session_list n=5
session_last id=<prefix> n=2
```

`run` defaults to read access. Pass `access=edit` to allow changes inside
the working directory. The run's working directory defaults to the server's
and must resolve to that directory or one inside it.

Add a trailing `&` to run the turn as a task. Use `jobs` to list tasks,
`builtin wait <id>` to collect a result, and `cancel <id>` to stop a task.
Plain `wait` is ambiguous because both mcp-repl and Due use that name.
Use `tool wait runs=["<run-ref>"]` to call Due's `wait` tool for resident runs.

When the REPL exits and closes the stdio connection, the server shuts down
and interrupts active turns, including those started as tasks.

For resident workers that need follow-ups or permission replies, use `spawn`
and related tools. Read `due skills show mcp` for their arguments and lifecycle.

## Run one command

```sh
due repl -e 'session_list n=3'
due repl --json -e 'session_list n=3'
```

`-e` runs a command and exits. Add `--json` for raw JSON output.
