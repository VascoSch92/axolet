"""Prints the page of the CLI, made from the help that `cargo test` checks."""

import re
import sys
import textwrap

START = """# CLI

Every command of `axolet`, with each argument it takes. The first block of a command
shows how to type it: you can leave out what is in `[…]`. `-h` or `--help` works
with each command.

The commands exit with one of these:

| Code | What it means |
|---|---|
| `0` | ok |
| `1` | error |
| `2` | the command was typed wrong |
| `3` | you stopped it with `Ctrl-C` |
| `4` | `axolet log verify` found the log broken |"""

# What is code in a text, though the help has no backticks there.
CODE = r"(`[^`]*`)|((?<!\w)(?:--?[a-z][\w-]*|~/[\w./]*\w|\w+/<\w+>|\w+\.toml|/help|\[plugins\]))"


def text(s):
    """`s` as Markdown, with its default as a sentence."""
    s = re.sub(r" \[default: ([^\]]*)\]\.?", lambda m: f". Default: {default(m[1])}.", s)
    parts = re.split(CODE, s)
    out = []
    for plain, ticked, bare in zip(parts[::3], parts[1::3] + [""], parts[2::3] + [""]):
        out.append(re.sub(r"([<*\[\]])", r"\\\1", plain))
        out.append(ticked or (f"`{bare}`" if bare else ""))
    return "".join(out).replace("|", "\\|")


def default(s):
    return s if " " in s else f"`{s}`"


def table(head, rows):
    lines = [f"| {head} | What it does |", "|---|---|"]
    return "\n".join(lines + [f"| {name} | {text(about)} |" for name, about in rows])


def section(name, body, names):
    """One command: its help, as Markdown."""
    blocks = re.split(r"\n\n", body.strip())
    out = [f"{'###' if name.count(' ') > 1 else '##'} `{name}`", text(" ".join(blocks[0].split("\n")).removeprefix(f"{name}: ")) + "."]
    arguments, notes, usage, examples = [], [], None, None
    for block in blocks[1:]:
        title, _, rest = block.partition("\n")
        # A line that goes on with the entry above it is far to the right.
        rest = re.sub(r"\n {7,}(?=\S)", " ", rest)
        # An entry is a name, two spaces or more, and what it is.
        entries = [re.split(r"\s{2,}", line.strip(), maxsplit=1) for line in rest.split("\n")]
        if title.startswith("Usage: "):
            usage = re.sub(r"(?m)^(Usage:)? +", "", block)
            out.append(f"```text\n{usage}\n```")
        elif title == "Commands:":
            rows = [(f"{name} {c}", about) for c, about in entries if c != "help"]
            for command, _ in rows:
                assert command in names, f"no help of `{command}`"
            linked = [(f"[`{c}`](#{c.replace(' ', '-')})", about) for c, about in rows]
            out.append(table("Command", linked))
        elif title in ("Arguments:", "Options:"):
            for entry in entries:
                assert len(entry) == 2, f"{name}: {entry}"
            arguments += [(f"`{a}`", about) for a, about in entries if a != "-h, --help"]
        elif title in ("Example:", "Examples:"):
            examples = textwrap.dedent(block.partition("\n")[2])
        elif title != "Exit codes:":
            notes.append(text(" ".join(block.split("\n"))))
    if arguments:
        out.append(table("Argument", arguments))
    out += notes
    if examples and examples != usage:
        out.append(f"```sh\n{examples}\n```")
    return "\n\n".join(out)


with open(sys.argv[1], encoding="utf-8") as f:
    parts = re.split(r"(?m)^── (axolet.*?) ?--help ──$", f.read())
names = parts[1::2]
assert names, "no help found"
print(START)
for name, body in zip(names, parts[2::2]):
    print("\n" + section(name, body, names))
