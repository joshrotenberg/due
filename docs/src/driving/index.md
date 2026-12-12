# Choosing a driver

Use [`due run`](../run/index.md) for a bounded headless assignment. The caller
gets a final result and can save a progress trace. A later invocation can
resume the saved native session with `--resume ID`.

Use the resident MCP workers (`spawn`, `follow_up`, `respond`, `interrupt` and
`read_items`) for a long-lived worker that takes follow-ups or permission
replies. See [Serve Due over MCP](../mcp/index.md).
