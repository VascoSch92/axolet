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
of each policy in voting order. If the governing source differs from
the selected code, `policy_source` records the additional commit.
`file_workspace` identifies the canonical workspace when the host uses
the file-only gateway. A change from that recorded gateway to an ordinary
one closes the interrupted turn. This also applies to a change of workspace.

The host must reinstate other sandbox settings, provider restrictions
and runtime limits. A pin written before these optional fields existed
cannot attest to the old gateway. Only resume such logs in the original
environment. Advance permissions are separate `input.allow` events and
remain in force across turns and version changes. They may answer an ask,
but cannot override a policy denial.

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

Model retries belong to the same turn and spend its remaining budget.
Tool callbacks execute within the running call and use its grant, which
names the turn, call and claims. There is no API for delivering a delayed
tool callback or a retry into a different turn. A stop invalidates the
running call for subsequent gateway checks. It cannot recall a request
that the gateway has already dispatched.
