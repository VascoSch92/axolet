# Skills, MCP and sub-agents

Three ways to give the agent more. They are plugins that axolet ships, and all are
off until you want them.

If your agent is older than one of them, run `axolet bump` first.

## Skills

A skill is a set of instructions for one kind of task, such as how you make a
release. The agent sees only the list of your skills, and reads one when it fits
the task.

A skill is a folder with a `SKILL.md`, which says at its top what it is for:

```text
---
name: release
description: Make a release, with its tag and its notes.
---

1. Run all the tests.
2. ...
```

axolet looks in two places:

| Folder | Its skills are for |
|---|---|
| `.agents/skills/` in the folder of the conversation | that project |
| `~/.agents/skills/` | all your projects |

If both have a skill with the same name, that of the project counts.

To turn them on, open **Skills** in the [settings](../tui/settings.md). It lists
the skills it found, and says what is wrong with one that can't be used.

A skill gives no permission: what it tells the agent to do is decided
[as always](permissions.md).

## MCP servers

An MCP server gives the agent tools of another service, such as GitHub. Add one
with its URL:

```sh
axolet mcp add deepwiki https://mcp.deepwiki.com/mcp
axolet mcp add github https://api.githubcopilot.com/mcp/readonly --key github
```

`--key` names the [secret](permissions.md#secrets) with the key for the server.
If you don't have it yet, axolet asks for it. `axolet mcp list` shows your servers, and
`axolet mcp rm` removes one. The [settings](../tui/settings.md) do the same.

axolet asks you before each call to a server, unless you
[allow everything](permissions.md#ask-less).

Only servers with a URL work: not those that run as a program on your machine,
and not those where you sign in with a browser.

## Sub-agents

To find something in a big project, the agent may have to read many files, and
they all stay in the conversation. With a sub-agent, another agent reads them
and gives back only the answer.

To turn it on, add `"tool-agent"` to `tools` in `~/.axolet/source/axolet.toml`, and
commit:

```toml
tools = ["tool-fs", "tool-shell", "tool-fetch", "tool-agent"]
```

A sub-agent:

- only reads files in the folder of the conversation. It can't change them, run
  commands or use the network,
- knows only the task it was given, not the conversation,
- may spend half of what is left of the turn's budget,
- can't start another one.

It has a log of its own, named after the conversation:

```sh
axolet log show conv_01JE7Q.agent-2.1.1-1
```
