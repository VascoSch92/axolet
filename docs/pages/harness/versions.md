# Versions

Your agent is the git repository `~/.axolet/source`: `axolet.toml` with its settings,
and the source of its plugins. **One commit is one version**, so you always
know what ran, and can run it again. The card **Versions** on the
[screen](../tui/screen.md) draws them as branches.

## Go back

```sh
axolet rollback h/2026-12-21.1    # a version, by its tag or commit
axolet rollback main              # the latest again
```

Nothing is lost: `main` keeps every commit. An open chat takes the version from
its next turn.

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
