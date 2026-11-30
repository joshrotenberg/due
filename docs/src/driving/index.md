# Choosing a driver

Use [`due run`](../run/index.md) for a bounded headless assignment. The caller
gets a final result and can save a progress trace. A later invocation can
resume the saved native session with `--resume ID`.

Use [`due pilot`](pilot.md) when a person may need to see the provider's terminal
interface or take over the keyboard. Pilot runs the TUI in a private tmux server.
See [Pilot](pilot.md) for moving a saved session between the two drivers.
