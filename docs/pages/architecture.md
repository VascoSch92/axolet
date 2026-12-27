# Architecture

eft has three parts: a program, your agent, and what the two have done together.

<div class="screen"><pre><code>        <i class="you">you</i>
         │
         ▼
 ┌───────────────┐
 │ screen, chat  │   or a program of yours
 └───────┬───────┘
         ▼
 ┌───────────────┐        ┌─ plugins, in WebAssembly ─────────────┐
 │   <i class="core">the core</i>    │ ─────▶ │  context · model · policies · tools   │
 │               │ ◀───── │                                       │
 │    decides    │        └───────────────────────────────────────┘
 │    checks     │
 │  writes down  │        ┌─ gateway ─────────────────────────────┐
 │               │ ─────▶ │  files · commands · network           │
 └───────┬───────┘        └───────────────────────────────────────┘
         ▼
  the log, on disk</code></pre></div>

| Part | Where it is | What it is |
|---|---|---|
| **The program** | `eft` | the core and the screen, one binary written in Rust |
| **Your agent** | `~/.eft/source` | a git repository with its settings and its plugins |
| **Your history** | `~/.eft/store` | the log of each conversation, with its texts and files |

They are apart on purpose. You can update the program and keep your agent, go
back to an old agent and keep your history, or look at your history without
running either.

Your keys are in none of them, but in a file of their own, `~/.eft/secrets.toml`.

## The core

It is the part that no plugin can change:

- **The loop** runs a turn step by step, and counts what it spends.
- **The decision** on each call is made from the votes of all policies.
- **The gateway** is the only way a plugin gets to files, commands and the
  network. It also holds your keys: a plugin can only name one. A command that
  you allow is not [held back](harness/permissions.md#what-is-not-protected)
  yet.
- **The log** is written only here, and before anything runs.
- **The gate** decides if a change to the agent becomes its next version.

[A turn, step by step](harness/turn.md)

## The plugins

Each is a small Rust crate, compiled to WebAssembly. That matters for two
reasons:

- **It is closed in.** A plugin can't open a file or a connection by itself. It
  has only the functions that its kind gets, and only a tool gets the gateway.
- **It can be replaced.** The interface between the core and a plugin is
  written down, so you can change one without touching the rest.

A plugin remembers nothing between two calls. What it has to know about the
conversation, it reads from the log.

[The kinds of plugins](harness/plugins.md)

## The code

The program is made of small crates, in `crates/`:

| Crate | What it does |
|---|---|
| `types` | the events, and the other types that all share |
| `kernel` | the decisions, as pure functions: no files, no network |
| `event-log` | the log and its texts, on disk |
| `gateway` | files, commands and the network, each checked first |
| `host` | loads the plugins and runs them, with limits |
| `agent-loop` | carries out what the kernel decides, step by step |
| `versions` | the agent's repository: its versions and the gate |
| `train` | learning: the windows, the replay and the score |
| `harness` | all of the above as one agent, [for your own program](harness/api/index.md) |
| `tui` | the input box and the drawing |
| `eft` | the commands, the chat and the screen |

The decisions are in a crate that can't touch anything, so they can be tested,
and some of them proved, without a model or a disk.
