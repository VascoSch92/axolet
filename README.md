<h1 align="center"><img src="docs/pages/assets/logo-side.svg" alt="axolet" width="351"></h1>

<p align="center">
  <a href="#build">Build</a> ·
  <a href="#the-screen">The screen</a> ·
  <a href="#skills">Skills</a> ·
  <a href="#sub-agents">Sub-agents</a> ·
  <a href="https://github.com/VascoSch92/axolet/issues">Issues</a> ·
  <a href="LICENSE">License</a>
</p>

axolet — a personal, self-improving, plugin-based agent harness.

The design lives in the architecture repo:
[VascoSch92/agent-framework-architecture](https://github.com/VascoSch92/agent-framework-architecture).

## Layout

- `crates/` — the native Rust workspace (`types`, `kernel`, `event-log`,
  `gateway`, `host`, `agent-loop`, `versions`, which reads the agent's
  source at a commit and builds the plugins that are crates there,
  `harness`, the agent without a UI, `tui`, the input box of `axolet run`, and
  `axolet`, the CLI).
- `wit/` — the WIT contract between kernel and plugins, copied from the architecture repo.
- `RULES.md` — the rules that comments cite by a code, such as L2.
- `plugins/` — the default plugins, each a crate of its own, built for
  `wasm32-unknown-unknown`. `axolet init` writes them into the agent's source.
  The `plugin.toml` of each says its kind and its tier.
  Those named `fixture-` are for tests, and not shipped.

## The screen

`axolet` with no command opens on a card for each of its pages: Archive has the
conversations, Data what they give to train the agent on, Versions the
versions of the agent, and Plugins those of the version that runs. Plugins is
the steps of a turn and, under them, those of training, each with its plugins;
what the chosen one is and did is below. Versions draws the branches of the
agent's source as git has them: `main`, the forks that `axolet cand new` makes,
and what is not committed; beside them is what the chosen one changed.

`n` starts a conversation from there, and Enter in Archive goes on with one:
each opens the chat of `axolet run`, and leaving it comes back. In the middle of
a turn, the left arrow comes back at once, and the turn goes on: the lists under
the box say whether it works or asks you something, and Enter opens it again.
Leaving `axolet` stops what goes on, once you say yes. The right arrow
reads one instead. `D` in Archive deletes one for good, once you say yes: its
log, its name, and the messages, outputs and files that no other
conversation has too.

`[⚙]` above the card of Data, or `s`, opens the settings, a list of windows:
Model, Limits, Permissions, Skills, MCP servers and Secrets. Enter or a click opens
one, and Escape goes back. Model has its URL too, the name of its key, and how
long a reply and the context may be; Limits is what a turn may spend; and
Permissions also says how long a question waits for you. Skills lists yours,
and turns them on or off; Enter or a click on one shows its text. Each is changed in
its place, and saved in `axolet.toml` as a commit, so Versions has it
and `axolet rollback` takes it back. An open chat has it from its next turn. The
other plugins are changed in the file.

The agent uses the tools of your MCP servers. New MCP server asks
for a name, a URL and, if the server needs one, a key, which goes to your
secrets as `mcp-<name>`. Enter changes a server's URL and `D` deletes it. In a
shell, `axolet mcp add github https://api.githubcopilot.com/mcp/readonly --key
github` adds one and says how many tools it has. Servers that ask you to sign
in with a browser don't work yet.

Your secrets are there by name. A value is never shown, and is in no
commit: it goes to `~/.axolet/secrets.toml`, which only you can read, as with
`axolet secret`. Enter gives one a new value, `e` says what it is for, `D`
deletes it, and New secret adds one. An open chat has the change once you open
it again.

Every new conversation starts with the permissions of the settings: `ask`,
`edits` or `all`. `/permissions` in a chat, or `axolet run --allow`, changes
them for that conversation alone, and one that has begun keeps its own.

Under the box are three lists of conversations: those you pinned with `p`,
those that need you, as one that waits for an answer in another terminal,
and the recent ones. Each is in one of them. Enter goes on with it. `R`
names it, as `/rename` does in its chat: the names are in `names.json` in
the store.

Data has three columns, each made from the one before it. A trajectory is
what the agent did in a conversation. An env is the files that conversation
started from: `axolet run` keeps them, in `snapshots.git` in the store, but not
of a folder that holds the store itself, such as your home. An RL env is an
env with a task and a check, which would say whether the task was done. None
can be named yet, so there are none. The conversation chosen in one column is
marked in the others. A conversation is shown in parts that open
and close: what you sent, what the agent thought or said before it acted,
its tool calls, each with what it did, who allowed it and what it gave, and
its answer.

## Skills

A skill is a folder with a `SKILL.md`: instructions for one kind of task, which
begin with a `name` and a `description`. The plugin `context-skills` lists
those in `.agents/skills` of the workspace and of your home folder in the
system prompt, and the agent reads one when it fits the task. It is off until
you turn it on under Skills in the settings, or name it in `axolet.toml` and
commit that:

```toml
context = ["context-agents-md", "context-skills"]
```

A repo's skills can steer the agent, as its `AGENTS.md` can, but the
permissions still decide what it may do. By default axolet asks you before the
agent reads a skill in your home folder. To load skills from elsewhere, such as
`.claude/skills`, change `DIRS` in the plugin.

## Sub-agents

With the plugin `tool-agent`, the agent can give a task to a sub-agent, which
reads as many files as it takes and gives back only its answer. So the
conversation stays short. It is off until you name it in `axolet.toml`, and
commit that:

```toml
tools = ["tool-fs", "tool-shell", "tool-fetch", "tool-agent"]
```

A sub-agent only reads the workspace: it can't write, run commands or use the
network. It gets half of what the turn may still spend, what it spends counts in
the turn, Ctrl-C stops it too, and it starts no other. Its log is next to that
of its conversation, as `<conversation>.agent-<call>-1`: `axolet log show`
shows it, the lists leave it out, and it is deleted with the conversation.

## Environments

`axolet env make <conversation>` makes an environment of a conversation: the
files that it started from, in a container with no network, and its first message
as the task. It asks for the image, the limits, a known fix and your tests, and
shows what each test prints before and after the fix. `axolet env run <id>` lets
the agent do the task again, and says first what that may take. The agent sees
neither the tests nor the fix. All of it is deleted with the conversation. It
needs Docker or Podman, and a source from before `axolet env` needs `axolet bump`
once.

## Build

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

The ignored tests need these components, and those of fresh runs need Docker,
and on Linux Podman too:

```sh
cargo test --workspace --tests -- --ignored
```

### The whole path

One test takes a recorded conversation all the way: to tasks, a candidate that
the gate rejects, one that lands with its tag, and a rollback. It does so with
two generators of tasks. It runs the real binary with a home of its own, a
scripted model and no key, and needs no Docker. It builds plugins, so it needs
the network for their crates. It takes about three minutes:

```sh
plugins/build.sh
cargo test -p axolet --test path -- --ignored
```

What it checks you can look up in your own store, `~/.axolet/store`, too.
`axolet cand gate` says what the gate decided. Which versions that was made
with is in files of JSON:

- `gate/log/` has a line `gate.query` for each decision, with the commits of the
  candidate and of `main`, and a line `gate.opened` with the digests of the task,
  the environment and the verifier of each case. Each `gate.run.started` names a
  run, whose log is in `runs/logs/<run>/`.
- `registry/blobs/sha256/ab/cd/abcd…` is the manifest of the artifact
  `sha256:abcd…`: the plugin that made it with the hash of its build, its
  settings, and the artifacts that it was made from, down to the conversation.
- `git show <commit>` in `~/.axolet/source` shows the version.
