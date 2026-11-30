# CLI help style

Follow the jpx layout. Give every command separate `-h` and `--help` options.
`due help COMMAND` opens the same detailed view as `due COMMAND --help`.

## Short help (`-h`)

Show the command summary, usage, subcommands, arguments, and options. Give each
argument and option one line. End with a single line pointing to `--help`. Keep
the complete view within 60 lines for every command and feature combination.

## Detailed help (`--help`)

Clap displays an argument's or option's `long_help` in place of its short help
in `--help`. Start `long_help` with a full sentence that says what the argument
or option does. Then explain defaults, precedence, or interactions as needed.
Use 80 columns, including indentation. Avoid em dashes.

Put trailing section headings in capitals followed by a colon. Use only the
sections the command needs, in this order.

1. **GETTING STARTED** introduces the command or gives prerequisites.
2. **EXAMPLES** groups examples by task. Give each group a short label and use
   trailing `#` comments when they explain an invocation or its result. Keep
   each `due` invocation on one line with concrete values that clap can parse.
3. **Command-specific topics** explain concepts that span several options. For
   example, `run` has **ACCESS** and `recall` has **INDEX**. Add new topic
   headings to `TOPICS` in `crates/due-cli/tests/help.rs`.
4. **ENVIRONMENT VARIABLES** lists each variable the command reads on its own
   line, with its effect and any relevant default or fallback.
5. **FILES** describes state, cache, configuration, and other paths the command
   reads or writes. Include defaults and any path overrides.
6. **OUTPUT AND EXIT CODES** describes stdout, stderr, output formats, and exit
   statuses as applicable.
7. **LEARN MORE** points to the relevant `due skills show` guide and
   <https://github.com/joshrotenberg/due>. Top-level help ends with the
   installed version followed by that link.

Keep examples safe to validate offline. In EXAMPLES, the help tests add
`--dry-run` for commands that support it and otherwise check arguments with
clap. In a pipeline, the tests check the Due invocation. Mark complete inline
invocations in option help and topics with backticks so the tests can parse
them. Put examples that need an interactive editor in inline option help.
