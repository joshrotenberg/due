# Contributing

Due is open for development. It supports one-shot execution, resident workers
over MCP, and opt-in JSON-RPC sessions. Preserve existing `due run` behavior
and versioned contracts. Rust owns provider/process lifecycle and limits. Caller
scripts own assignment composition and independent acceptance checks. Do not
move a policy loop into the RPC server.

## Workspace layout

The root Cargo manifest defines the workspace, shared dependency versions, and
common package metadata. Member manifests inherit dependency declarations and
select features and optional dependencies for their own targets.

| Path | Responsibility |
| --- | --- |
| `crates/due-cli` | The `due` binary, build identity, embedded guides and schemas, and CLI integration tests. |
| `crates/due-core` | Provider execution, resident session lifecycle, and result contracts. |
| `crates/due-mcp` | The MCP adapter over the resident core. |
| `crates/due-plugin` | Managed plugin setup and native host registration. |
| `crates/regia` | Starting and driving TUI agent sessions through tmux. Depends on no `due-*` crate. |
| `plugin/due` | Source plugin assets for the repository marketplace and managed installer. |
| `docs`, `examples`, `scripts` | Reference material, runnable consumers, and repository tooling. |

Run Cargo commands from the workspace root. Use `cargo build --locked -p due-cli`
for the executable and `cargo install --path crates/due-cli --locked` to install
it. The workspace shares the root lockfile and target directory.

## Checks and feature combinations

Normal builds ship the stdio MCP adapter through the default `mcp-stdio`
feature. Raw RPC uses the opt-in `rpc` feature. Use `--no-default-features`
for the foreground CLI alone. Test the feature combinations when changing
gated code. The workspace test command omits RPC, so run its suite explicitly:

```sh
cargo clippy --locked -p due-cli --all-targets --features rpc -- -D warnings
cargo test --locked -p due-cli --features rpc
```

Exercise the MCP library and CLI entry points with fake providers:

```sh
cargo test --locked -p due-mcp
cargo test --locked -p due-cli --test mcp --test skills --test build_info
```

The macOS and Linux CI jobs also run the same MCP tests against an installed
binary. To repeat the check, install into a disposable directory and pass the
path to the fixture client.

```sh
install_root=$(mktemp -d)
cargo install --path crates/due-cli --locked --debug --root "$install_root"
DUE_MCP_TEST_BINARY="$install_root/bin/due" cargo test --locked -p due-cli --test mcp
```

The earlier source-trial requirements are retired. Development does not require
Due-only delegation, reporting every successful call, or periodic A/B runs.
Follow the current task's authorized tools, provider choices and reporting scope.

Use [installation](docs/src/install.md) for local setup and
[dogfooding](docs/src/dogfooding.md) for issue reports. Keep changes small and include
a reproduction or explanation of the behavior they protect.
Use [troubleshooting](docs/src/troubleshooting.md) for layer-specific recovery and
repairing an existing checkout build without updating the installation.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo clippy --locked -p due-cli --all-targets --features rpc -- -D warnings
cargo test --locked -p due-cli --features rpc
cargo +1.90 check --locked
cargo build --release --locked
```

Tests use fake providers and do not need model credentials. Real provider runs
consume the caller's account resources and can mutate files; use them only for an
authorized, bounded task in a disposable workspace and retain the result/trace.
Each `due run` invocation owns one foreground turn. Each RPC process owns one
resident session. The caller owns orchestration and independent verification.

The optional [Node caller example](examples/node-caller/README.md) has separate
offline lifecycle and answer-validation tests. Run them with Node 22 or later:

```sh
node --test examples/node-caller/caller.test.mjs
```

These tests launch a fake Due executable and make no provider calls. Node is not
a dependency of the Due binary or its plugin.

The optional [offline validator](examples/offline-validation/README.md) and
[native schema smoke](examples/native-schema-smoke/README.md) have provider-free
Python suites. In a caller-chosen environment with the pinned optional
[requirements](examples/offline-validation/requirements.txt) already available:

```sh
python3 -B -m unittest discover -s examples/offline-validation -p 'test_*.py' -v
python3 -B -m unittest discover -s examples/native-schema-smoke -p 'test_*.py' -v
node --check examples/native-schema-smoke/fake-due.fixture.mjs
```

The smoke suite uses the existing Node launcher and a fake Due executable; it
does not run native models. CI installs the optional Python dependencies in its
own job, retaining the default Rust/MSRV and Node matrices. These examples add
no runtime dependency, command, feature or workflow engine.

The [native control audit](docs/src/internals/native-control-audit.md) and
[trace evidence](docs/src/internals/native-trace-evidence.md) retain historical, versioned
caller observations. Extracting them onto this stable branch does not revalidate
them on current provider versions or replace an installed build automatically.

Keep Cargo.lock committed and preserve the exact wrapper dependency pins. Review
dependency updates separately. Workspace packages inherit `publish = false`; source readiness
does not authorize a crates.io release or wrapper release.

Runtime help, README/reference docs, exported schemas and embedded skills should
agree. Changes to embedded guides or schemas require rebuilding the binary.
The plugin entry skill should remain short and route into installed guidance.
Keep plugin and crate versions aligned. Source reports also need the Git commit
because the version alone does not distinguish local builds.

CI covers macOS/Linux and checks Rust 1.90. Any untested platform or native CLI
behavior should be identified in the report rather than inferred from a green
fake-provider test.

Help uses progressive disclosure: `-h` is the concise command/option reference;
`--help` adds workflow examples and contracts. Keep command help in `crates/due-cli/src/help.rs`
and its option-specific details aligned with embedded guides. `crates/due-cli/src/skills.rs`
provides the installed catalog; keep its names/descriptions consistent with each
guide's frontmatter. Feature-gate guides and help routes with their commands.
The plugin entry skill explains purpose/scope and routes into installed discovery;
mode-specific procedures belong in the binary. Check examples offline with fake
providers, and rebuild after any embedded text or plugin package change.

## Build the documentation

From the workspace root, use Python 3.13 and mdbook 0.5.4.

```sh
cargo build --locked -p due-cli --features pilot,rpc
python3 docs/generate.py target/debug/due
mdbook build docs
python3 docs/check_links.py docs/book
python3 docs/check_headings.py
```

Open `docs/book/index.html`. The generator reads installed help, guides, and
schemas from the built executable. Update their sources in the CLI, then
regenerate the book. The heading check needs the pre-book revision in the Git
checkout.
