# Environments

An environment lets the agent do the task of a conversation again, from the same
files. With it you can see whether a new version of your agent, or another
model, does better.

It runs in a container with no network, so your own files are not touched. You
need [Docker](https://www.docker.com) or [Podman](https://podman.io), and if your
agent is older than this feature, run `axolet bump` first.

## Make one

```sh
axolet env make conv_01JE7Q
```

The task is the first message of the conversation, and the files are those it
[started from](../tui/screen.md#data). axolet asks you for the rest:

- the **image** of the container, which has to have all the task needs,
- the **limits** on time and memory,
- the **files to leave out**, if the agent should not get some,
- a **known fix**: a folder where the task is done well,
- your **tests**.

You can leave out the fix and the tests. Then a run gets no grade.

## Tests

A test is a command that prints what the program computes:

```sh
python3 -c "from total import total; print(total([1, 2]))"
```

axolet runs it before and after the fix, shows you both, and asks whether the
result with the fix is right. Later, the agent passes if its program prints
exactly the same.

- At least one test has to change with the fix, and at least one has to stay as
  it was.
- A test has to print the same each time. So a plain `pytest` is none: it prints
  how long it took.

The agent sees neither the tests nor the fix.

## Run the agent in it

```sh
axolet env list                    # those you have
axolet env run env_3f9a1c2e5b70
```

It first says which version and model it uses and what the run may spend, and asks
you. At the end it says which tests passed, what it took, and how to read
[the log](log.md) of the run.

An environment is deleted with its conversation. All options are in
[the CLI](../cli.md#axolet-env).
