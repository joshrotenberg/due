# regia-agents

Claude Code and Codex plugins for [regia](../regia), which starts and drives TUI agent sessions through tmux.

A regia `Agent` plugin perceives and regia acts: the plugin says how to launch the program, what its screen shows, and where its turns are recorded, and regia does the typing, waiting and checking. This crate has two plugins:

| plugin | launches | turns are read from |
|---|---|---|
| `Claude` | `claude` with due-core's access policy, `--session-id` or `--resume` | the session's transcript in `~/.claude/projects` |
| `Codex` | `codex` with due-core's access policy, `--no-alt-screen` | the session's rollout in `~/.codex/sessions` |

`registry()` returns a regia `Registry` with both plugins and regia's `Shell`.

## Plugin options

Each plugin has its own builder. Both start with read access and no network.

- `Claude`: `edit`, `net`, `manual`, `model`, `effort`, `arg`, `program`, `roots`
- `Codex`: `edit`, `net`, `model`, `effort`, `arg`, `program`, `roots`

## Example

```rust
use regia::{Fleet, Query, Server};
use regia_agents::{Claude, Codex, registry};

let server = Server::builder("agents").start().await?;
let fleet = Fleet::builder(server, registry()).build();
fleet.session("claude", Claude::new()).cwd(".").start().await?;
fleet.session("codex", Codex::new()).cwd(".").start().await?;
let batch = fleet.submit(&Query::all().ready(), "Summarize the README.").await?;
for (name, outcome) in batch.all().await {
    println!("{name}: {:?}", outcome.map(|o| o.text));
}
fleet.shutdown().await?;
```

A new working directory may show a trust dialog first. `screen::trust_choice` picks the choice that trusts it. `examples/fleet.rs` does this in full:

```sh
cargo run -p regia-agents --example fleet -- [DIR] [PROMPT]
```

## How screens are read

`screen::View` reads a screen captured with attributes, because both TUIs show a dim placeholder in an empty composer. It reports one of these states:

- **Dialog**: the composer is replaced by a dialog, named by due-session. Its choices are picked with Up, Down and Enter.
- **Busy**: an "esc to interrupt" line is near the composer.
- **Ready**: the composer is empty.
- **Drafting**: the composer holds typed text.
- **Starting**: there is no composer yet.

The draft check compares the composer with the typed text without regard to whitespace, over wrapped rows. It also understands Claude Code's paste placeholders.

The screen phrases come from Claude Code 2.1.337 and Codex 0.173.0. A CLI update can change them. `tests/fixtures` holds the captured screens.

## Tests

- **Unit and fixture tests:** run with `cargo test`.
- **Live tests:** `tests/live_claude.rs` and `tests/live_codex.rs` start the real CLIs through regia. They run only with `REGIA_LIVE=1`, an installed CLI, and tmux 3.7 or newer. Each sends one or two short prompts on the signed-in account.
