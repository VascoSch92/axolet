# Conversation

A handle on one conversation, from `start` or `resume` of a
[`Harness`](harness.md). Its turns run on a thread of their own, so `send`
does not wait for the answer.

## Talk to it

| Function | What it does |
|---|---|
| `send(text)` | sends a message; it opens the next turn |
| `steer(text)` | says something to the turn that runs, at its next step |
| `answer(call, seq, answer)` | answers a question |
| `allow(level)` | what runs without asking from now on |
| `stop()` | stops the turn |

## Watch it

| Function | What it does |
|---|---|
| `subscribe(from)` | each [event](events.md) from this number on, the old ones first |
| `watch()` | only its state: `Running`, `AwaitingAnswer`, `Ended` |
| `state()` | its state now |
| `stream(call)` | what a call puts out while it runs, as the text of a reply |
| `blob(ref)` | a text that an event refers to |
| `failure()` | the error that ended its thread, if one did |
| `id()` | its id, for `resume` |

When a turn ends by an error of the thread, no event says so. Look at
`failure()` while you wait.

## Answer its questions

A call that needs your yes is in the state `Asking`. It waits 5 minutes, unless
`axolet.toml` says otherwise, and is then refused.

```rust
use harness::UserAnswer;
use types::{Body, CallState};

if let (Body::CallState(change), Some(call)) = (&event.body, &event.call) {
    if change.state == CallState::Asking {
        chat.answer(call, event.seq, UserAnswer::Allow)?;
    }
}
```

The answer is `Allow`, `Deny`, or `Edit(args)` to run it with other arguments,
which are decided again. Pass the sequence number from the `Asking` event
that you displayed. After an edit, wait for the new event before answering
again. A delayed answer to the earlier event cannot approve the edit.

To answer in advance, set the [level](../permissions.md#ask-less):

```rust
use types::Allow;

chat.allow(Allow::Edits)?;
```

A new conversation starts with `Ask`. For what the settings say, use
`chat.allow(agent.allow())?`.

## Go on later

The conversation is its log, so it outlives the handle:

```rust
let id = chat.id().clone();
drop(chat);

let chat = agent.resume(&id)?;
chat.send("And now the tests")?;
```

Dropping the handle stops the turn that runs, and a message that still waits for
its turn is lost. Only one program at a time can run
a conversation, but others can watch it.
