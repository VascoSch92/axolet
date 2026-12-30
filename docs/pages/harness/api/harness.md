# Harness

One version of the agent, with its plugins and settings loaded. It takes
three things:

```rust
use std::sync::Arc;
use harness::{FileSecrets, Harness};

let source = harness::default_source().ok_or("HOME is not set")?;
let secrets = harness::default_secrets().ok_or("HOME is not set")?;
let secrets = Arc::new(FileSecrets::open(&secrets)?);
let agent = Harness::load(&source, None, secrets)?;
```

- **The source:** the agent's git repository, `~/.axolet/source` by default.
- **The version:** `None` loads the current selection under the policy
  on `main`. Passing a commit explicitly requests historical replay,
  including its policy and settings. Only a trusted operator should
  select this mode.
- **The secrets:** where the model's key is. See [below](#your-own-secrets).

Two versions side by side are two `Harness` values.

## Functions

| Function | What it does |
|---|---|
| `start(spec)` | starts a [conversation](conversation.md) |
| `resume(id)` | gives a handle on one that exists |
| `replay(id)` | how the policies of this version would decide its calls; nothing runs |
| `version()` | the selected behavioral commit |
| `selection()` | the behavioral and governing commits loaded for this harness |
| `model()` | the model, as `axolet.toml` sets it |
| `allow()` | the [permissions](conversation.md#answer-its-questions) that `axolet.toml` sets for a new conversation; it is for you to pass them on |
| `store()` | the folder with the logs |

## Start in a folder

`ConversationSpec` says where the agent works, and what a turn may spend:

```rust
use harness::ConversationSpec;
use kernel::Budget;

let mut spec = ConversationSpec::new("/home/me/code/app");
spec.budget = Some(Budget {
    model_calls: 10,
    tokens: 100_000,
    wall_ms: 60_000,
    cost_micro_usd: Budget::UNLIMITED,
});
let chat = agent.start(spec)?;
```

Without a `budget`, it is that of `axolet.toml`. `Budget` is in the crate `kernel`,
at `../axolet/crates/kernel`.

## Your own secrets

`FileSecrets` reads `~/.axolet/secrets.toml`. To take the keys from somewhere else,
write the trait `Secrets` of the crate `gateway`:

```rust
use gateway::{Secret, Secrets};

struct FromEnv;

impl Secrets for FromEnv {
    fn resolve(&self, name: &str) -> Option<Secret> {
        std::env::var(name.to_uppercase()).ok().map(Secret::new)
    }

    fn any_in(&self, data: &[u8]) -> bool {
        let keys = ["openai"]; // all that you have
        keys.iter().filter_map(|k| self.resolve(k)).any(|k| k.is_in(data))
    }
}
```

`name` is what `axolet.toml` calls the secret, such as `openai`. `any_in` says
whether a text has one of your keys in it: [training](../learning.md) never gets
such a text.

## Errors

What fails gives a `harness::Error`. These are the ones to expect:

| Error | Why |
|---|---|
| `Source`, `Manifest` | the source or its `axolet.toml` can't be read |
| `Build`, `Plugin` | a plugin was not built, or does not load |
| `Workspace` | the folder is not one |
| `NotFound` | no conversation has this id |
| `Leased` | another program runs this conversation |
| `NotAsking` | the call does not wait for an answer |
