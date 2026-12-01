# Build and test Due

## Build dependencies

Due uses wrapper versions with passthrough support
([claude-wrapper #817](https://github.com/joshrotenberg/claude-wrapper/pull/817),
[codex-wrapper #148](https://github.com/joshrotenberg/codex-wrapper/pull/148)) and
cooperative shutdown
([claude-wrapper #818](https://github.com/joshrotenberg/claude-wrapper/pull/818),
[codex-wrapper #149](https://github.com/joshrotenberg/codex-wrapper/pull/149)).
Both wrappers are pinned to exact crates.io releases. Keep `Cargo.lock`
committed for reproducible application builds.

## Scope and tests

For blocked launches, missing binaries, native login/state access, task denials,
Git/resume mismatches or schema rejection, use [troubleshooting](../troubleshooting.md).
Preserve failed results, traces and partial edits before a deliberate follow-up.

The CI checks are:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Tests launch fake provider executables, not models. They exercise actual argv,
stdin, cwd, native passthrough, resume/ephemeral mapping, dry-run, final-answer
normalization, failures, and Unix timeout/SIGINT/SIGTERM/SIGHUP descendant cleanup. Tracing tests
also hold a gated fake provider mid-run to verify early event delivery, heartbeat
behavior, content omission, sink handling, and cleanup with a blocked trace
consumer. Protocol fixtures follow the wrappers' recorded CLI shapes. These
`due run` paths remain one noninteractive turn. Separate RPC tests cover
resident sessions, streamed items and process settlement.

The Provider flags workflow runs weekly on Linux and can also be dispatched
manually. It checks the latest npm releases of Claude Code and Codex against
the long options emitted by `due run --dry-run`. It uses native help for each
command, including `codex exec resume`, and requires no provider sign-in.

The implementation uses Clap, one shared request/result contract, and separate
provider adapters over the existing wrappers' cancellable execution APIs. The
`due run` scope is one invocation, one provider run, one result, and optional observation.
Shared features translate provider differences or improve execution reliability;
agent lifetimes, queues, automatic retries, context catalogs, configuration
hierarchies, and repository management belong to the caller.

The plugin and embedded skills select the installed one-shot or supervised
interface. A run request still describes one execution. Artifacts and external
effects still need the caller's independent verification; Due does not collect
verified effect receipts.

## Native provider checks

On Unix, run the same flag check against installed providers:

```sh
cargo test --offline -p due-cli --test provider_flags -- --ignored --nocapture
```

The check looks for `claude` and `codex` on `PATH`. Set `DUE_FLAGS_CLAUDE` or
`DUE_FLAGS_CODEX` to override the corresponding executable. Missing executables
are reported and skipped by default. Set `DUE_FLAGS_REQUIRE=1` to require both.
The check covers option names only. Option values, including permission mode
names, and Codex `-c` configuration keys are outside its scope.

Run the live access probes separately on Unix, outside the host sandbox, with
signed-in providers and network access. CI skips these probes.

```sh
cargo test --offline -p due-cli --test access_probe -- --ignored --nocapture --test-threads=1
```

## Archived workflow experiments

`due script`, the `due-harness` crate, `examples/harness`,
`examples/session-harness`, `examples/rpc-languages`, and their docs moved to
the [`park/harness` branch](https://github.com/joshrotenberg/due/tree/park/harness).
`due rpc` remains available through the opt-in `rpc` Cargo feature.
