# Architecture

An agent that improves itself needs three things: something that runs it,
something that knows which version runs, and something that proposes a better
one. In axolet these are three separate parts, on one core:

<div class="screen"><pre><code>         <i class="line">┌───────────────────── </i>your conversations <i class="line">──────────────────────┐</i>
         <i class="line">│                                                               ▼</i>
<i class="line">┌─────────────────┐             ┌─────────────────┐             ┌─────────────────┐</i>
<i class="line">│   </i><i class="you">the harness   </i><i class="line">│             │    </i><i class="math">versions     </i><i class="line">│ </i>a change    <i class="line">│    </i><i class="core">learning     </i><i class="line">│</i>
<i class="line">│                 │ ◀────────── │                 │ ◀────────── │                 │</i>
<i class="line">│    </i>runs your    <i class="line">│ </i>the commit  <i class="line">│  </i>decide which   <i class="line">│ ──────────▶ │    </i>proposes     <i class="line">│</i>
<i class="line">│  </i>conversations  <i class="line">│   </i>to run    <i class="line">│   </i>agent runs    <i class="line">│ </i>yes or no   <i class="line">│     </i>changes     <i class="line">│</i>
<i class="line">└─────────────────┘             └─────────────────┘             └─────────────────┘</i>
                                         <i class="line">▲</i>
                                    your edits
                                and each new axolet

<i class="line">┌─────────────────────────────────────────────────────────────────────────────────┐</i>
<i class="line">│ </i><i class="ask">the core   </i>the decision on each call · the gateway · the log · the gate         <i class="line">│</i>
<i class="line">└─────────────────────────────────────────────────────────────────────────────────┘</i></code></pre></div>

- **The harness** answers *what may run now*. It gives the model its context,
  runs the tools and logs everything.
- **Versions** answer *what is running, and how it got there*. Every version of
  the agent is a git commit.
- **Learning** answers *what should change*. It reads the logs and proposes a
  change. It can't put it in place.

They are apart so that each stays simple to trust: learning never writes what
runs, versions never judge what is better, and the harness never changes itself
while it works.

## Who decides

One idea is in all three parts: **the one who knows declares, the core decides,
and the gateway enforces.**

<div class="screen"><pre><code><i class="line">┌──────────────────────┐      ┌──────────────────────┐      ┌─────────────────────┐</i>
<i class="line">│       </i><i class="you">declares       </i><i class="line">│      │       </i><i class="ask">decides        </i><i class="line">│      │      </i><i class="core">enforces       </i><i class="line">│</i>
<i class="line">│       a plugin       │      │       the core       │      │     the gateway     │</i>
<i class="line">│                      │ ───▶ │                      │ ───▶ │                     │</i>
<i class="line">│ </i>what this call would <i class="line">│      │     </i>may it run?      <i class="line">│      │ </i>does it touch only  <i class="line">│</i>
<i class="line">│    </i>read and write    <i class="line">│      │ </i>yes, ask you, or no  <i class="line">│      │ </i>what was declared?  <i class="line">│</i>
<i class="line">└──────────────────────┘      └──────────────────────┘      └─────────────────────┘</i></code></pre></div>

What a plugin declares is a claim, never a permission. If it says nothing, it
counts as touching everything. Each policy votes, and the strictest vote wins,
so one more policy can only make the agent stricter.

Every check is in the core, and the agent can't edit the core. So you have one
place to look, and nothing goes around it. The gap today is a command that you
allow: once it runs, it is [not held back](harness/permissions.md#what-is-not-protected)
yet.

[A turn, step by step](harness/turn.md) · [The plugins](harness/plugins.md)

## Versions

Three write to the agent: you, each new axolet, and learning.

<div class="screen"><pre><code>                               <i class="line">a change, on a branch of its own</i>
                                <i class="ask">╭────●────●─── the gate ───╮</i>
<i class="core">main    ●───────────●───────────●──────────────────────────●───────────●────▶</i>
  axolet init   your edit  a new axolet                  learned    your edit</code></pre></div>

- **Each has its own files.** Learning can't touch the plugins that axolet ships
  or your settings, and a new axolet doesn't touch your own plugins.
- **`main` only grows.** No commit is ever changed, so going back is exact, and
  each turn in the log names the commit it ran.
- **What lands is what was tested.** If `main` moved while a change was at the
  gate, the change is tested again.
- **A new axolet always gets in.** If one of your plugins no longer works with it,
  that plugin is turned off, and axolet tells you.

[More about versions](harness/versions.md)

## Learning

It has the shape of training a model. What is trained is not the model, but the
plugins around it:

<div class="screen"><pre><code>   <i class="line">model(x)           loss           backward           step           validate</i>
      <i class="line">│                │                │                │                │</i>
<i class="line">┌────────────┐   ┌────────────┐   ┌────────────┐   ┌────────────┐   ┌────────────┐</i>
<i class="line">│    </i><i class="ask">run     </i><i class="line">│   │   </i><i class="ask">score    </i><i class="line">│   │   </i><i class="core">blame    </i><i class="line">│   │   </i><i class="core">change   </i><i class="line">│   │ </i><i class="ask">test, keep </i><i class="line">│</i>
<i class="line">│            │──▶│            │──▶│            │──▶│            │──▶│            │</i>
<i class="line">│  </i>harness   <i class="line">│   │  </i>the core  <i class="line">│   │  </i>a plugin  <i class="line">│   │  </i>a plugin  <i class="line">│   │  </i>the core  <i class="line">│</i>
<i class="line">└────────────┘   └────────────┘   └────────────┘   └────────────┘   └────────────┘</i>
                                                         <i class="line">▲                  │</i>
                                                         <i class="line">└─── </i>yes or no <i class="line">────┘</i></code></pre></div>

The two blue steps are plugins, so you can use another way to learn. The yellow
ones are not: the core scores, and the core has the last word.

It learns from your conversations, not from a benchmark. There are few of them,
so they are split by time, and each group has one use:

<div class="screen"><pre><code><i class="line">older                                                                        newer</i>
<i class="you">├─────────────── train ────────────────┤ </i><i class="math">├── dev ───┤ </i><i class="ask">├─── gate ───┤ </i><i class="core">├─── test ───┤</i>
          it learns from these           it tries on    yes or no      held back</code></pre></div>

From the gate, learning hears only yes or no. If it saw the scores, it would
learn to pass the test instead of to work better for you. The number of changes
that one gate may accept is limited too.

Today it learns one thing: [to refuse what you keep denying](harness/learning.md).

## What is on your machine

| Where | What it is |
|---|---|
| `axolet` | the program: the core and the screen, one binary written in Rust |
| `~/.axolet/source` | your agent: a git repository with its settings and its plugins |
| `~/.axolet/store` | your history: the log of each conversation, with its texts and files |
| `~/.axolet/secrets.toml` | your keys |

You can update the program and keep your agent, or go back to an old agent and
keep your history.

## The code

The program is made of small crates, in `crates/`:

| Part | Crates |
|---|---|
| **The core** | `kernel` decides, as pure functions · `gateway` reaches files, commands and the network · `event-log` writes the log · `types` has what all share |
| **The harness** | `agent-loop` runs a turn · `host` runs the plugins, in WebAssembly |
| **Versions** | `versions` has the commits and the gate |
| **Learning** | `train` splits the conversations and scores |
| **To use it** | `harness` is all of this as [one crate for your program](harness/api/index.md) · `tui` draws · `axolet` has the commands, the chat and the screen |
