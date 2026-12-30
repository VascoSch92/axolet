# Versions

The Git repository `~/.axolet/source` contains the agent's settings and
plugins. The card **Versions** on the [screen](../tui/screen.md) shows
the branches. A default load requires a Git repository with a `main` branch.
Ordinarily the running code and the policy both come from
the last commit on `main`. After rollback, two revisions can govern a turn.

## Go back

```sh
axolet rollback h/2026-12-21.1    # a version, by its tag or commit
axolet rollback main              # the latest again
```

Rollback selects an earlier revision of the message builder, context
plugins and tools. The latest accepted commit on `main` still supplies
the policy plugins, model adapter code, model settings, default permissions,
approval timeout, budget, store and MCP settings. For example, an older
prompt can run with a rule requiring review that was introduced later.

Selection checks that the chosen commit belongs to the history of `main`,
that its tool and model bindings are still available and that it requires
the same active model adapter. This check concerns declared bindings.
Loading and starting the selected plugins still have to succeed.
Incompatible selections leave the checkout unchanged. When `HEAD` is
pinned, a promotion that would invalidate the selection is refused.
Accepted changes can advance `main` without moving the pin.

An open chat reloads the selection between turns. A running turn and
its sub-agents finish with the components they started with. An embedded
host must load a fresh `Harness` for a switch. If a new version fails to
load, the chat can keep the previous one only after checking for changes
to the governing policies, model settings, budget, store, MCP servers and
retained bindings.
If the source itself cannot be read, the existing chat warns and keeps
its last loaded configuration. The host must maintain access to the
source for timely enforcement of updates.

The operator can change policy by reviewing and committing to `main`.
A candidate can add a policy subject to the gate. It cannot remove or
rewrite an existing policy. To withdraw a restriction, review and commit
that change explicitly. An explicit `axolet run --version REV` or
`Harness::load(..., Some(version), ...)` requests the exact historical
configuration, including its policy. Reserve this mode for trusted
operators running a historical version. The default chat and ordinary
rollback use the current governing policy.

## Selection records

`Versions::selections()` reads `.git/axolet-selections.jsonl`. Each
operator rollback records the requested revision, previous and resulting
selections, governing source commits, timestamp and any error. On Unix
the actor is the effective user ID. Other platforms record a generic
local operator. Access control depends on the OS protecting the source,
Git metadata and log store. A command running under the same account
can have the same rights. Keep them outside the evaluated workspace
and disable unrestricted commands.

The journal is separate from the candidate ledger. It writes an intent
before checkout and a result afterwards. An interruption can leave an
unpaired intent, which the reader reports as an error. Git checkout and
the journal do not form one atomic transaction. The host must protect
these files and serialize direct Git writes with axolet. The journal
cannot establish who performed a direct Git checkout or whether each
ancestor on a candidate branch passed review in isolation.

A policy source commit identifies a complete source snapshot. Two
different commits may supply the same policy. For the actual policy
builds and restrictions recorded at runtime see [turn recovery](turn.md#if-axolet-stops-in-the-middle).
Rollback leaves previous external writes and standing permissions intact.

## Candidates

A change to the plugins does not go straight to `main`. It starts as a
**candidate**, a branch with a folder of its own, and has to pass the **gate**:

```sh
axolet cand new               # make one, and say where it is
axolet cand submit 3f9a1c2e   # check it, and make it the agent if it passes
axolet cand list              # those there are
axolet cand show 3f9a1c2e     # what happened to it
axolet cand gate              # what the gate measured
axolet cand drop 3f9a1c2e     # remove it
```

The gate checks that the candidate:

- changes only plugins that axolet does not ship, and in `axolet.toml` only which
  plugins are used. The model, its key and the budget are yours,
- takes no policy out and changes none,
- builds, loads and can start.

A candidate that changes a tool or a `gated` plugin also needs your yes: `axolet cand review`
shows what it changes and asks. With no answer in a week it is rejected. If the
agent [learns](learning.md), a candidate must also do better than the version
it replaces.

The gate is for changes that the agent makes, or that you want checked. The
repository is yours: you can also commit to `main` yourself, and the
[settings](../tui/settings.md) do just that.

## A new axolet

`axolet bump` brings what a new axolet ships into your agent, as one commit. If a
plugin of yours no longer works with it, it is turned off, and axolet says which.

It replaces axolet's own plugins, `wit/` and `rust-toolchain.toml`. If one of
their files was edited, axolet names it and asks first; without a terminal it
stops, unless you give `--yes`. Your edit stays in the history. To go on using a
plugin as you edited it, copy its directory in `plugins/` to a name of its own,
and put that name in place of the old one in `axolet.toml` or `train.toml`.
