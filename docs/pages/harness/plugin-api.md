# Plugin API

A plugin is a Rust crate that fills one **world**: what it has to give, and
what it may call. The worlds are written in
[WIT](https://component-model.bytecodealliance.org/design/wit.html), and your
agent has them in `~/.axolet/source/wit/`. [Write a plugin](plugins.md#write-a-plugin)
goes through one from start to end.

## The worlds

| World | You write | You may call |
|---|---|---|
| `policy` | `vote_on(proposal) -> vote` | the log |
| `tool` | `spec()`, `declare(args) -> claims`, `invoke(args, grant) -> output` | the log, the gateway, the model, a sub-agent and the settings |
| `projection` | `files() -> paths`, `view(at, budget_tokens) -> text` | the log |
| `messages` | `build(at, budget_tokens, system) -> messages` | the log |
| `model-adapter-v2` | `encode(request)`, `decode(response)`, `piece(events)` | nothing |

`wit/agent.wit` has more worlds, such as `driver` and `verifier`. axolet does not
load those yet. The worlds of training are in
`wit/train.wit` and `wit/tasks.wit`.

Name the world of your plugin at the top of its `src/lib.rs`:

```rust
wit_bindgen::generate!({ path: "../../wit", world: "harness:api/policy" });
```

## Projection

`files` names the files of the workspace that `view` needs, 16 at most, such as
`AGENTS.md`. axolet reads each once in a conversation and logs it, and `view` finds
it in the log. It returns an empty list if it needs none.

One part of a path may be `*`, as in `.agents/skills/*/SKILL.md`. Of the home
folder it can name only skills: a path that starts with `~/` must end with
`/SKILL.md`.

## Policy

It gets a **proposal** and gives a **vote**:

| Of the proposal | What it is |
|---|---|
| `call` | the id of the call |
| `tool` | the tool, such as `shell` or `fs` |
| `args` | its arguments, as JSON text |
| `claims` | what the tool said it touches |

A vote is `Vote::Cast((decision, reason))`, with `Decision::Allow`, `Ask` or
`Deny`, or it is `Vote::Abstain`, which leaves the call to the others.

## Tool

- `spec` gives its name, what it does and the JSON schema of its arguments. The
  model reads these.
- `declare` says what a call with these arguments would touch. It does nothing
  yet.
- `invoke` does it, with the **grant** that the core made for this call.

### Claims

A claim lists the keys that a call `reads` and `writes`, and its `risk`:
`read-only`, `reversible` or `destructive`.

| Key | What it is |
|---|---|
| `file:/abs/a.py` | one file |
| `dir:/abs/src/` | a folder and what is below it |
| `workspace:*` | the whole workspace; a command needs it, in `writes` |
| `host:api.example.com` | the network, to one host, in `reads` |
| `secret:NAME` | one of your secrets, in `reads` |

### The gateway

Each function takes the grant, and fails with `not-granted` if the claims don't
cover it:

| Function | What it does |
|---|---|
| `read_file` | reads a file, and gives its version |
| `read_lines` | reads a range of UTF-8 text under the same file grant |
| `write_file` | writes one, and fails if it changed since the version you read |
| `list_dir` | lists a folder |
| `search_text` | finds a text in the files below a folder |
| `exec` | runs a command, with your secrets as variables if you name them |
| `fetch` | sends an HTTP request |
| `fetch_with_secrets` | the same, with your secrets as headers |

`read_lines(grant, path, first, count)` starts at line 1 or later. An absent
`count` asks for all remaining lines. Only 16 KiB of text can be returned,
ending at a line break unless the first requested line alone is longer. In
that case `cut` gives the line's full byte length. Only a complete copy of
the file has a replacement version.

The gateway scans the file in fixed-size chunks to count all lines and check
UTF-8, including the text it leaves out. It reports the first invalid line
even when it falls outside the requested range. The built-in `fs` tool uses
this call for reads. Edits and older tools can still use `read_file`.

### The model

A tool that reads a lot and gives back little can ask the model that you set,
with `side_model::ask(grant, instructions, text)`. The model sees only these two
texts, not the conversation. It counts in the budget of the turn.

### A sub-agent

`sub_agent::run(grant, task, tools)` gives a task to a
[sub-agent](extend.md#sub-agents) and returns its answer. It has only the tools
that you name, and may do only what your call claims.

### The settings

`settings::get("mcp")` gives the MCP servers of `axolet.toml`, as JSON. There is no
other table yet.

## Model adapters

Use `kind = "model-adapter"` in `plugin.toml`. Adapters import nothing. When
loading a component the host checks the signatures of its exports, starting
with `model-adapter-v2`, then `metered-model-adapter`, `model-adapter` and
`legacy-model-adapter`. It picks a world once, before the first call. A
WebAssembly trap remains a crash.

To migrate, use the current `wit/agent.wit`, generate bindings for
`harness:api/model-adapter-v2` and rebuild. Keep `encode` and `piece` as
they are. Change the return type of `decode` to
`Result<ModelResponse, DecodeFailure>`. Put the diagnostic in `message`.
Only `kind` and the HTTP response affect how axolet handles the error.

| Kind | When to return it | What happens |
|---|---|---|
| `Cutoff(usage)` | The provider ended the reply early, such as at the token cap. | The loop records `model.cut`, discards all calls and counts no outage. Set `complete` only if both token counts are known. |
| `Interrupted(status)` | A stream lacks its end marker, or the stream itself reports a numeric status. | Pass `None` for a missing end or `Some(502)` for a reported 502. The kernel decides whether to retry. A retry counts the estimated tokens of the interrupted call. |
| `InvalidResponse` | The reply is malformed. | A successful HTTP response with unusable content fails without a retry. |
| `Provider` | A refusal or explicit error without a numeric stream status. | The HTTP status and any retry delay govern the failure. |

An HTTP refusal keeps its own status and retry delay. A tool's question uses
the same classification for cutoffs and outages. Only the agent retries.
Existing logs keep their formats.

Older components can continue to run. The host recognizes their
`the reply broke off halfway` and `the reply broke off with status 502`
prefixes. A metered adapter supplies cutoff usage in `decode-error.cut`.
For string-only adapters `the reply was cut` records incomplete usage.

## The log

Policies, tools, projections and message builders can read [the events](log.md)
of their own conversation.


| Function | What it does |
|---|---|
| `head()` | the number of the last event |
| `read(start, limit)` | the events from `start` on |
| `blob(hash, max_bytes)` | the start of a text that an event refers to |
| `blob_range(hash, start, max_bytes)` | a part of it |

## Limits

A call to a plugin has a limit on its time, its memory and its work. When it
goes over one, or crashes, a policy counts as a no, and any other call fails.
