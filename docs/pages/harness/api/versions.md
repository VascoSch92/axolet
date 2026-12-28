# Change the agent

What `axolet cand`, `axolet bump` and `axolet train` do, as functions of the crate. Each
takes the path of the source:

| Function | What it does |
|---|---|
| `submit(source, id)` | checks a candidate, and lands it if it passes |
| `review(source, id)` | a candidate that waits for your yes, with its `diff` |
| `answer(source, review, yes)` | your answer to it |
| `bump(source, agrees)` | takes what this axolet ships into the agent; `agrees` is asked before it replaces files that were edited |
| `train(source, secrets, unconfined, tell, gate)` | one step of [training](../learning.md); `tell` and `gate` get what you should know of it |
| `ledger(source)` | what happened to each candidate |

`env::Envs` makes [environments](../environments.md) and runs the agent in them.

One more takes the store: `delete(store, id)` deletes a conversation for good,
with all its texts and files.

What a candidate is, and what it must pass, is in
[Versions](../versions.md).
