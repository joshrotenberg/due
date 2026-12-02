# Summary

[Introduction](index.md)
[Install](install.md)

# Running a turn

- [Run and access modes](run/index.md)
  - [Run guide](generated/guides/run.md)
- [Request files and profiles](run/profiles.md)
  - [Requests and profiles guide](generated/guides/requests.md)
- [Provider options](run/native.md)
- [Results and structured answers](run/results.md)
  - [Result contracts guide](generated/guides/contracts.md)
- [Progress and traces](run/traces.md)
  - [Observation guide](generated/guides/observe.md)

# Sessions

- [Read local sessions](sessions/index.md)
  - [Session guide](generated/guides/session.md)
- [Search session history](sessions/recall.md)
  - [Recall guide](generated/guides/recall.md)

# Driving sessions

- [Choose a driver](driving/index.md)
- [Drive a TUI with Pilot](driving/pilot.md)
  - [Pilot guide](generated/guides/pilot.md)
- [Caller scope and verification](driving/caller-policy.md)
- [Use cases and patterns](generated/guides/use-cases.md)

# MCP

- [Serve Due over MCP](mcp/index.md)
  - [MCP setup, tools, and profiles](generated/guides/mcp.md)
- [Use mcp-repl](mcp/repl.md)
  - [REPL guide](generated/guides/repl.md)
- [JSON-RPC stdio](mcp/rpc.md)
  - [RPC client guide](generated/guides/rpc.md)

# The plugin

- [The Due plugin](plugin.md)
  - [Delegate skill](generated/guides/delegate.md)
  - [Resident workers](generated/guides/resident.md)
  - [Setup skill](generated/guides/setup.md)
  - [Overview guide](generated/guides/overview.md)
  - [Configure skill](generated/guides/configure.md)
  - [Environment guide](generated/guides/environment.md)
  - [Provider configuration guide](generated/guides/providers.md)
  - [Work-loop guide](generated/guides/work-loop.md)

# The library

- [Rust library API](library-api.md)

# Specification

- [Scope and conformance](spec/index.md)
  - [One-shot run](spec/run.md)
  - [Library operations](spec/library.md)
  - [Access modes and environment](spec/access.md)
  - [Process lifecycle](spec/lifecycle.md)
  - [Results](spec/results.md)
  - [Traces](spec/traces.md)
  - [Resident workers](spec/workers.md)
  - [Local sessions](spec/sessions.md)
  - [Recall](spec/recall.md)
  - [Surfaces](spec/surfaces.md)
  - [Plugin](spec/plugin.md)
  - [Pilot](spec/pilot.md)
  - [Review notes](spec/review.md)

# Reference

- [Schemas, exit codes, environment, and files](reference.md)
  - [Request schema](generated/schemas/request.md)
  - [Result schema](generated/schemas/result.md)
  - [Trace schema](generated/schemas/trace.md)
  - [Trace summary schema](generated/schemas/trace-summary.md)
- [Command-line help](generated/help/due.md)
  - [due build-info](generated/help/build-info.md)
  - [due mcp](generated/help/mcp.md)
  - [due pilot](generated/help/pilot.md)
  - [due plugin](generated/help/plugin.md)
  - [due recall](generated/help/recall.md)
  - [due repl](generated/help/repl.md)
  - [due rpc](generated/help/rpc.md)
  - [due run](generated/help/run.md)
  - [due schema](generated/help/schema.md)
  - [due session](generated/help/session.md)
  - [due skills](generated/help/skills.md)
  - [due trace](generated/help/trace.md)

# Troubleshooting

- [Recover an existing installation](troubleshooting.md)
- [Report issues](dogfooding.md)

# Internals and evidence

- [Build and test Due](internals/development.md)
- [CLI help style](internals/help-style.md)
- [Delegation design](internals/delegation-interface.md)
- [Core library spike](internals/core-spike.md)
- [Due and native subagents](internals/native-comparison.md)
- [Native control audit](internals/native-control-audit.md)
- [Denied-command trace evidence](internals/native-trace-evidence.md)
  - [Codex denied-command event recheck](internals/evidence/codex-denied-events-2026-10-28.md)
  - [Native schema smoke](internals/evidence/native-schema-smoke-2026-10-28.md)
- [Release readiness](internals/release-readiness.md)
