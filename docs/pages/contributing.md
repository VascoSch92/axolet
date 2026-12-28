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
