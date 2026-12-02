# Reference

The command pages show `--help` from a Due build with the default features and
`pilot,rpc` enabled. The [command list](generated/help/due.md) describes the
available groups. Use `due COMMAND --help` to inspect your installed build.

## JSON schemas

| Contract | Schema | Operating rules |
| --- | --- | --- |
| Request | [`due schema request`](generated/schemas/request.md) | [JSON requests and profiles](run/profiles.md#json-requests-and-profiles) |
| Result | [`due schema result`](generated/schemas/result.md) | [Results and errors](run/results.md#results-and-errors) |
| Trace | [`due schema trace`](generated/schemas/trace.md) | [Trace records](run/traces.md#trace-records) |
| Trace summary | [`due schema trace-summary`](generated/schemas/trace-summary.md) | [Summarizing a saved trace](run/traces.md#summarizing-a-saved-trace) |

## Exit codes

See [Run](run/results.md#results-and-errors), [Session](sessions/index.md#sessions),
[Recall](sessions/recall.md#recall), [Pilot](driving/pilot.md#pilot), and
[trace summary](run/traces.md#summarizing-a-saved-trace) for their exit statuses.
See the [RPC wire contract](mcp/rpc.md#wire-contract) for protocol errors.

## Environment variables

| Variables | Where they apply |
| --- | --- |
| `PATH`, `VISUAL`, `EDITOR`, and provider variables | [Run options](run/index.md#shared-options) and the [access environment policy](run/index.md#environment-policy) |
| `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PILOT_STATE_DIR` | [Local session discovery](sessions/index.md#sessions) |
| `DUE_RECALL_*`, `TROVADOR_*`, `XDG_CACHE_HOME` | [Recall archives, index, and tunables](sessions/recall.md#index-and-settings) |
| `DUE_MCP_REPL` | [REPL executable selection](mcp/repl.md#repl) |
| `XDG_DATA_HOME` | [Plugin marketplace directory](install.md#install-the-bundled-plugin) |
| `DUE_PROFILES_DIR`, `XDG_CONFIG_HOME`, `DUE_WORKER_DEPTH`, `DUE_MAX_WORKER_DEPTH` | [Named profiles](run/profiles.md#named-profiles) and [worker depth](run/index.md) |

The [environment guide](generated/guides/environment.md) lists the variables
`due run` and `due plugin` read, with defaults.

## Files

- [Request and profile files](run/profiles.md#json-requests-and-profiles)
- [Trace files](run/traces.md#trace-files-and-loss)
- [Provider session roots and Pilot state](sessions/index.md#sessions)
- [Recall archives and `index.db`](sessions/recall.md#index-and-settings)
- [Named MCP worker profiles](generated/guides/mcp.md#named-worker-profiles)
- [Managed plugin files](install.md#install-the-bundled-plugin)
