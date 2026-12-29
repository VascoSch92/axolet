# A turn

A **turn** starts with your message and ends with the agent's answer. It has
one or more **steps**, and each step is one request to the model with the calls
that the model asks for.

## Each step

1. **Budget.** The core checks what the turn has spent. If it is over, the turn
   ends here.
2. **Context.** Plugins build what the model sees, from the log. The `AGENTS.md`
   of the folder is part of it, as it was when the conversation began. When the
   conversation is too long, the oldest parts are left out, and one line says
   so.
3. **Model.** The request goes out, and the reply is shown as it is written.
4. **Calls.** For each call in the reply, the tool declares what it would read
   and write, the policies vote, and the core decides.
5. **Run.** What is allowed runs, one call after the other, and each result is
   logged.
6. **Again?** If there were calls, the next step starts, with their results. If
   not, the reply is the answer and the turn ends.

## The life of a call

| State | What it means |
|---|---|
| proposed | the model asked for it |
| declared | the tool said what it touches |
| deciding | the policies vote |
| asking | it waits for your answer, until a deadline |
| granted, running | it was allowed, and goes through the gateway |

It always ends in one of four ways, and the log says which:

| End | Why |
|---|---|
| done | it ran |
| refused | a policy said no, you said no, or nobody answered in time |
| failed | it touched something it had not declared, or went wrong |
| cancelled | you stopped the turn |

The model is told about each end, so it can try something else.

## How a turn ends

- The agent **answers**.
- The **budget** is spent: requests, tokens or time. You set
  [the limits](../tui/settings.md#limits).
- **You stop it** with `Ctrl-C`. That reaches the call that runs too.
- It **fails**, for example because the model's server doesn't answer. axolet
  first tries again a few times, for about half a minute.

## If axolet stops in the middle

Before the first step, `turn.pinned` records the source commit, the base
decision, the time allowed to answer and the name and built artifact hash
of each policy in voting order. The host supplies these identities. The
record leaves the model endpoint, sandbox backend, host build and runtime
limits to the host. Before resuming an interrupted turn the host must
rebuild the same gateway restrictions. For example, replacing a file-only
gateway with the ordinary backend can enable commands even when the pin
matches. Advance permissions are recorded separately as `input.allow`
and remain in force across turns and version changes.

On restart, the worker takes the conversation lease and cancels unfinished
calls. If the pin matches, the turn continues at a new step with its
previous spending. If the commit or policy changed, the old turn ends as
`Failed` under its original commit. Only a fresh message starts work on
the new version. A turn interrupted before its first pin, including a turn
from an older log, takes the loaded version's pin before continuing.
Earlier work in such a log has no recorded pin to compare.

Answers name the call and its exact `Asking` event. A new turn has new
call IDs. A grant belongs to one running call of one turn, and recovery
never restores a grant. A cancelled call may already have changed a file
or sent a request. Check those effects before asking for the same work
again.
