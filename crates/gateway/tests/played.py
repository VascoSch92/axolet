#!/usr/bin/env python3
"""A provider that runs nothing: it says to each message what the test wrote for
it, and keeps what it was told in the file LOG."""

import json
import os
import sys
import time

LOG = "@LOG@"
# What to say to a message, by its name: a list of texts, `hang` and `die`.
SAYS = json.loads(r"""@SAYS@""")

stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
with open(LOG, "a") as log:
    print(json.dumps({"argv": sys.argv, "env": dict(os.environ)}), file=log, flush=True)
    before = None
    for line in stdin:
        ((what, fields),) = json.loads(line).items()
        fields["data"] = stdin.read(fields.get("size", 0)).decode("latin-1")
        print(json.dumps({what: fields}), file=log, flush=True)
        if what in ("open", "put"):
            before = what
            continue
        if what in ("dir", "file", "gone"):
            continue
        of = before if what == "end" else what
        says = SAYS.get(of, [])
        # To the next one it may say something else.
        SAYS[of] = SAYS.get(of + "2", says)
        for say in says:
            if say == "wait":
                time.sleep(0.5)
                stdout.write(b'{"still": {}}\n')
                stdout.flush()
            elif say == "hang":
                time.sleep(600)
            elif say == "die":
                sys.exit("it died: " + json.dumps(SAYS.get("why", "")))
            else:
                stdout.write(say.encode("latin-1"))
                stdout.flush()
