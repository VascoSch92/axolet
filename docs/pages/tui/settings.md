# Settings

Open the **Settings** card on the screen of `axolet`, or press `s`. There is a
window for each group below: `Enter` opens one, and `Esc` goes back. To change a
value, press `Enter` on it, type the new one and press `Enter` again.

Each change is saved in `~/.axolet/source/axolet.toml` as a git commit, so you can
[go back](../harness/versions.md#go-back). A chat that is open has it from its next turn.
Only secrets are [kept apart](#secrets).

You can type a number as `64000`, `64,000` or `64k`.

## Model

| Setting | In `axolet.toml` | What it is |
|---|---|---|
| Model | `model.name` | the model's name at the provider |
| URL | `model.url` | the server; `https`, or `http` on this machine |
| Key | `model.key.secret` | the name of the [secret](../harness/permissions.md#secrets) that holds the key |
| Longest reply | `model.max_tokens` | the most tokens one reply may use, reasoning included |
| Context | `model.context_tokens` | the most tokens of the conversation sent with each request |

## Limits

A turn is all the agent does between your message and its answer. It stops
when it reaches one of these:

| Setting | In `axolet.toml` | What it limits |
|---|---|---|
| Calls per turn | `budget.model_calls` | requests to the model |
| Tokens per turn | `budget.tokens` | tokens in and out; each request counts all it sends again |
| Time per turn | `budget.wall_ms` | time, with the wait for your answers |

Type `no limit` to take away the limit on tokens or time.

## Permissions

| Setting | In `axolet.toml` | What it is |
|---|---|---|
| Permissions | `allow` | what a new conversation may do [without asking](../harness/permissions.md#ask-less): `ask`, `edits` or `all` |
| Wait for you | `ask_ms` | how long a question waits before the call is refused |

## Skills

Turns your [skills](../harness/extend.md#skills) on or off, and lists them.
`Enter` on one shows its text.

## MCP servers

Your [MCP servers](../harness/extend.md#mcp-servers). **New MCP server** asks for
a name, a URL and a key, `Enter` changes the URL of one, and `D` deletes it.

## Secrets

The names of your [secrets](../harness/permissions.md#secrets), never their
values. **New secret** adds one, `Enter` gives one a new value, `e` says what it
is for, and `D` deletes it.

They are in `~/.axolet/secrets.toml`, not in git, so you can't go back. A chat that is
open has the change once you open it again.

## Stats

How much you did with axolet: the tokens, the conversations, your messages, and
a calendar of the last year with a column for each week. The more messages you
sent on a day, the darker it is.

The tokens are those in and out. Each request to the model counts all it sends
again, so most are in. A conversation that you delete is gone from here too.

## Only in the file

Some things are changed only by hand, in `~/.axolet/source/axolet.toml`:

- `[plugins]`: which other plugins the agent has,
- `model.effort`: how hard the model reasons, such as `"high"`,
- `model.stream`: `false` if the server can't send a reply in pieces,
- `store`: where conversations are kept.

In the file, times are in milliseconds. axolet reads the last commit, not the
file as it is, so commit your change:

```sh
cd ~/.axolet/source
git commit -am "Reason harder"
```
