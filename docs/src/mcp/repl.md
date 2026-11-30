# Using mcp-repl

## REPL

`due repl` is available on Unix with the default `mcp-stdio` feature. It runs
mcp-repl with the `mcp` subcommand of the executable at the path this command
was started from. Install mcp-repl separately with
`cargo install mcp-repl` or use another method from its
[README](https://github.com/joshrotenberg/mcp-repl#install).

```sh
due repl --cwd /path/to/workspace
due repl --json -e 'session_list n=3'
```

Put Due options before mcp-repl arguments. Due forwards `--cwd` and
`--profiles` to the server. Use `--mcp-repl PROGRAM` or `DUE_MCP_REPL` to
select an executable by name on PATH or by path containing a slash. Use
`--dry-run` to print the command.
See `due skills show repl` for tool syntax and task commands.
