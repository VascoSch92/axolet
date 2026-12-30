# Contributing

## Build and test

The toolchain is pinned in `rust-toolchain.toml`; rustup installs it on first use.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p axolet
```

How the terminal UI looks is checked with [insta](https://insta.rs)
snapshots, in the `snapshots/` folders of `tui` and `axolet`. When a change
moves them, `cargo test` fails; `cargo insta review` (from
`cargo install cargo-insta`) shows the difference, to accept or fix.

The plugins are built apart:

```sh
plugins/build.sh
```

It builds every plugin and wraps each one as a component in
`plugins/target/components/`. axolet embeds each plugin's crate and its
component when it is built, so run it before you build an axolet to use, and
again after a change to a plugin.

The ignored tests need these components, and some of them need Docker, and on
Linux Podman too:

```sh
cargo test --workspace --tests -- --ignored
```

One test takes a recorded conversation through all of training, to a new version
and back. It needs the network, and takes about three minutes:

```sh
cargo test -p axolet --test path -- --ignored
```

## Run a turn with file tools only

On Linux or macOS, you can give an `AgentLoop` a
`Gateway::for_file_tools(&workspace, secrets)`. Pass an existing canonical
directory below the filesystem root. Use that same directory as the
conversation workspace. Treat the contents as untrusted even after
a granted write. Running Git or a build there later can activate changes
to `.git/config` or a build script with the host's privileges.

This is a Rust API for a host that
constructs the loop. The CLI and `ConversationSpec::new` still use the
[ordinary command backend](harness/permissions.md#what-is-not-protected).

| Route | What the gateway allows |
|---|---|
| Read, write, list or search | The granted files or directories within the workspace. Context reads also stay within its bounds. |
| Command | The backend refuses every command, even if a tool has a grant for the whole workspace. Removing the shell plugin alone would leave other tools able to request commands. |
| Fetch | The host allowlist is empty. |
| Model | The loop still contacts the model, including for questions from a tool. The host must trust the adapter, destination and source of the key. |
| Sub-agent | The gateway copy keeps the same bounds and command backend. |

The host still writes events and blobs. Keep its store, the version ledger,
the agent source and settings outside the workspace. Use a private directory
with no hard links or mounts to protected files. The host and OS must keep
other writers from replacing paths during a file operation. The gateway
doesn't isolate native host code, plugin builds or other processes.

To check the boundary with the pinned Rust toolchain, run

```sh
cargo test --locked -p gateway --test gateway file_tools
plugins/build.sh
cargo test --locked -p agent-loop --test turn file_tools -- --ignored
```

The turn test uses disposable files, the Wasm file and shell tools,
`policy-base`, `context-basic` and a scripted model on loopback through
`model-http`. It gives advance permission for every call. A workspace write
succeeds. Attempts to edit sample source, settings and ledger files, create
a file outside the workspace or run a shell command end in `Failed` after
`Granted` and `Enforcing`. The test reads the files and the saved event log
to check both outcomes.

## Check rollback and interrupted turns

Build the components first. The following tests use temporary Git repositories
and local model servers.

```sh
cargo test --locked -p gateway --test gateway -- a_grant_that_is_not_live a_write_is_not_installed
cargo test --locked -p versions --test versions -- selection_keeps fallback_requires
cargo test --locked -p versions --test gate -- --ignored a_rollback a_promotion_cannot
cargo test --locked -p axolet --test conversation rollback -- --ignored
cargo test --locked -p axolet --test fresh a_fresh_run_keeps -- --ignored
cargo test --locked -p agent-loop --test turn -- --include-ignored switches:: recovery_ --test-threads=1
cargo test --locked -p types --test events
cargo test --locked -p axolet --test run -- --ignored a_new_version_of_the_agent_runs failed_credential_change the_agent_learns_to_refuse
```

The switch tests use a real promotion and rollback. To simulate a crash
where the API cannot pause, they resume from copies of a log truncated at
the ask, an accepted answer before the grant, a durable grant, enforcement
and a completed write. They check the log and the workspace after repeated
recovery, a delayed answer and an approved new write to the same target.
The completed write remains visible. Only the fresh approval permits a
new write. A separate test restarts a file-only turn on the ordinary gateway
and checks that the old turn fails.

## Where things are

- `crates/` — the program. What each crate does is in
  [Architecture](architecture.md#the-code).
- `wit/` — the WIT contract between kernel and plugins.
- [`RULES.md`](https://github.com/VascoSch92/axolet/blob/main/RULES.md) — the rules that comments cite by a code, such as L2.
- `plugins/` — the default plugins, each a crate of its own, built for
  `wasm32-unknown-unknown`. `axolet init` writes them into the agent's source.
  The `plugin.toml` of each says its kind and its tier.
  Those named `fixture-` are for tests, and not shipped.

## These docs

They are in `docs/pages/`. This shows them while you write, and needs
[uv](https://docs.astral.sh/uv/):

```sh
docs/build.sh serve
```

The page of the CLI is made from the `--help` of each command. A merge to `main`
publishes the docs.
