# Quickstart

The crate `harness` is the agent without a screen: use it to put the agent
inside your own Rust program. `axolet` itself is built on it.

## Set up

It is not on crates.io. Clone axolet beside your project, not in it, build the
plugins, and name the crates by their path:

```sh
git clone https://github.com/VascoSch92/axolet
axolet/plugins/build.sh
```

```toml
[dependencies]
harness = { path = "../axolet/crates/harness" }
event-log = { path = "../axolet/crates/event-log" }
types = { path = "../axolet/crates/types" }
serde_json = "1"
```

It uses the agent in `~/.axolet/source`, so run `axolet init` first.

## An example

This sends one message and prints the answer. It is
[`crates/harness/examples/chat.rs`](https://github.com/VascoSch92/axolet/blob/main/crates/harness/examples/chat.rs).

```rust
--8<-- "crates/harness/examples/chat.rs:6"
```

## What is in it

- [`Harness`](harness.md) is one version of the agent, loaded.
- [`Conversation`](conversation.md) is a handle on one conversation of it. What
  happens comes back as [events](events.md).

`cargo doc --open -p harness`, in the clone, has every function.

!!! note "This is version 0.1"

    The API may still change with any new axolet.
