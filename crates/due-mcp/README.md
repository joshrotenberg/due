# Due MCP adapter

`due-mcp` hosts one `due-core` engine per MCP connection. Use `due_mcp::serve`
with your own asynchronous reader and writer. The host supplies a workspace,
an optional executable override for each provider, engine limits, and a
shutdown future. Each call owns its workers and returns after cleanup on EOF,
transport failure, or host shutdown.

Use one `spawn` per concurrent worker and combine run references in one `wait`
call. The connection allows up to 14 positive-duration waits and up to 15
calls total across those waits, `interrupt`, and `release_session`. This leaves
room for an approval response even when an interrupt is awaiting settlement.
Collect a finished run's result and use `release_run` to reclaim its slot
while keeping the worker and session journal. Use `release_session` to close
the worker and reclaim its remaining slots. To shut down an embedded
connection, signal its shutdown future and await `serve` for the cleanup outcome.

```rust
use due_mcp::{Config, serve};
use tokio::io::{AsyncRead, AsyncWrite};

async fn host_connection(
    reader: impl AsyncRead + Send + Unpin,
    writer: impl AsyncWrite + Send + Unpin,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = Config::new("/path/to/authorized/workspace");
    serve(config, reader, writer, std::future::pending()).await
}
```

The Due executable uses `serve_stdio` for its standard streams. Build it with
`cargo build --locked -p due-cli` and configure your MCP
client to launch `due mcp --cwd /path/to/authorized/workspace`. Without
`--cwd`, the server uses its working directory. The CLI accepts the executable
overrides `DUE_MCP_CLAUDE_BINARY` and `DUE_MCP_CODEX_BINARY` from its environment.

The optional `recall` feature adds the `recall_find`, `recall_index`, `recall_search`, and
`recall_sessions` tools and the two `session://` resource templates to both server entry points
when running without a profile catalog.
Recall's archive scope is machine-wide. Enable this feature when clients
connected to the server should have access to local session history.

Read the [MCP guide](../../plugin/due/skills/setup/references/mcp.md) for tools, run references,
follow-ups, and approvals. The same guide is available in the default
binary with `due skills show mcp`.

Hosts can parse a version-1 JSON catalog with
`ProfileCatalog::from_json` and assign it to `Config::profiles`. The adapter
validates each worker against the connection configuration before opening the
transport. The CLI reads the catalog from a regular JSON file supplied with
`due mcp --profiles FILE`. See the [catalog example](../../plugin/due/skills/setup/references/mcp.md#named-worker-profiles).
