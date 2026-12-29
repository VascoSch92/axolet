# The screen

`axolet` with no command opens its screen:

<div class="screen"><pre><code>     <i style="color: #d65480">a</i><i style="color: #db698e">x</i><i style="color: #e07e9d">o</i><i style="color: #e790ab">l</i><i style="color: #f0a1ba">e</i><i style="color: #fab2c8">t</i>
                                                                                     [docs]
<i class="gill">▀▄█</i> ╭ Data ────────────────────────────────────╮╭ Versions ────────────────────────────────╮
 <i class="skin">▄▄▄</i>│ 3 trajectories                           ││ 2 versions                               │
<i class="skin">██▀▀</i>│ 1 env · 0 ready to run                   ││ axolet 0.1.0 · yours aaaaaaaa            │
<i class="skin">████</i>│ 0 RL envs                                ││ 1 fork · not all committed               │
<i class="skin">██▀▀</i>╰──────────────────────────────────────────╯╰──────────────────────────────────────────╯
<i class="skin">▀███</i>╭ Plugins ─────────────────────────────────╮╭ Settings ────────────────────────────────╮
 <i class="gill">▄▄</i> │ 3 plugins                                ││ small-model                              │
<i class="gill">▀ ▀</i> │ 2 active                                 ││ permissions: ask                         │
    │ 1 missing                                ││ 1 MCP server · skills off                │
    ╰──────────────────────────────────────────╯╰──────────────────────────────────────────╯

    ╭ New conversation ────────────────────────────────────────────────────────────────────╮
    │ ❯ What should axolet do?                                                             │
    ╰ /w/app ──────────────────────────────────────────────────────────────────────────────╯

      Pinned                        Needs you                     Recent
      none                          none                          Sort the photos         3h
                                                                  Write a parser for da…  1d
                                                                  Fix the build           3d

         n new chat   ←→↑↓ choose   enter open   s settings   r read again   esc leave</code></pre></div>

The box is ready to type in. `Enter` starts the conversation, and `Tab`
changes the folder it works in. The last row always says which keys work now,
and a click on one, or a tap on a phone, does the same.

## The cards

| Card | What is there |
|---|---|
| **Data** | your conversations, and what they give to train the agent on |
| **Versions** | the versions of the agent, drawn as git branches, and what each one changed |
| **Plugins** | the plugins of the version that runs, on or off |
| **Settings** | the model, the permissions, your skills and [more](settings.md) |

`↑` goes from the box to the cards, the arrows choose one and `Enter` opens
it. Once you are out of the box, `1` to `4` open them directly.

## The lists under the box

Each conversation is in one list only:

- **Pinned**: those you pinned.
- **Needs you**: those that wait for an answer from you, and for a day those
  that failed, were cut off or ran out of budget.
- **Recent**: the latest others.

`↓` goes from the box to the lists.

On a narrow screen, such as that of a phone, a card is one row and the lists
are one under the other. Swipe, or turn the wheel, to scroll them.

## Keys

These work when you are not typing in the box, and `Esc` always does. With
something typed, it goes to the cards first:

| Key | What it does |
|---|---|
| `n` | go to the box, for a new conversation |
| `Enter` | open, or go on with a conversation |
| `p` | pin a conversation, or take the pin off |
| `R` | rename a conversation |
| `s` | open the [settings](settings.md), as the card does |
| `?` | open these docs in the browser, as a click on `[docs]` does |
| `r` | read everything again |
| `Esc` | go back, and leave on the first page |

## Plugins

The plugins are drawn as the steps of a turn, from the context to the tools.
Under them are the steps of [training](../harness/learning.md). Choose one to
see what it is and what it did. On a narrow screen the steps are one list.

## Data

The page has three columns, and each is made from the one before it. The window
under them says what the chosen one is, or why it is no env:

- **Trajectories**: what the agent did in a conversation. Those with nothing
  sent are here too, dimmed, but are not counted.
- **Envs**: the files that conversation started from. axolet keeps them for each
  conversation, but not when the folder holds axolet's own store, as your home
  folder does.
- **RL envs**: the envs with tests, which say whether the task was done.

[`axolet env make`](../harness/environments.md) gives an env the image, the
limits and the tests. `Enter` opens an env, with its parts on the left and the
chosen one on the right:

- **Task**: the message that the agent gets.
- **Spec**: the image, the limits and what is left out.
- **Files**: what a run starts from.
- **Tests**: each command, and what it prints if the program is right.
- **Runs**: when the agent ran in it, on which version, with which provider that
  you installed, and how that ended.

An env that training holds back shows none of this.

### Your conversations

In **Trajectories**, `Enter` goes on with a conversation, `v` reads it, `p` pins
it and `R` renames it.

While you read, `↑` and `↓` go from part to part, `Space` opens or closes one,
`a` opens or closes all, and `n` and `p` go to the next or previous turn.

`D` deletes a conversation for good, once you say yes: its log, its name, and
the messages, outputs and files that no other conversation has too.

To copy text, drag over it.
