# Philosophy

## An agent is personal

A benchmark says how well an agent works on average. You are not the average.
You have your own projects, your own habits and your own idea of what is
dangerous. The best agent for you is the one that learns these, even if another
one has a better score.

So eft doesn't try to be right for everyone. It starts small, and grows with
one person.

## It learns, and has to prove it

You already tell your agent what you want, each time you say yes or no. eft
keeps those answers and can learn from them, so that you don't have to say the
same thing again.

But a change is not better because the agent says so. It is tested on
conversations that the agent did not learn from, and kept only if it does
better there. An agent that could mark its own homework would learn to get good
marks.

[How it learns](harness/learning.md)

## You are in control

The more an agent can change itself, the more you need to trust what it can't
change. In eft, the checks are in one place that the agent can't edit. That
gives you three things:

- **You can look.** Everything it does, and why it was allowed, is in the log.
- **You can stop it.** Each turn has a budget, and you can end it at any time.
- **You can go back.** Each version of your agent is a commit.

What it learns can make it more careful, but never gives it more permission.

[Permissions and secrets](harness/permissions.md)

## It is yours

Your agent, its history and all your conversations are on your machine, in
files and a git repository that you can read without eft. What the model has to
see goes to the provider you chose, or nowhere if the model runs on your
machine. If you share your data or your agent, it is because you decided to.

## Small parts that you can read

The plugins do the work: what the model sees, the tools, the rules. Each is a
small program with its source next to it. You can read it, change it or replace
it, and so can the agent. What is left is the core: it decides, checks and
writes down.

[Architecture](architecture.md)
