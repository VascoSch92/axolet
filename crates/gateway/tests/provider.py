#!/usr/bin/env python3
"""A provider for the tests: the "service" is a directory of its own, and each
command runs in a container of Docker that has it at the path axolet says.

The protocol is described in crates/gateway/src/external.rs."""

import json
import os
import queue
import shutil
import stat
import subprocess
import sys
import threading
import time

# The test fills these in, since a program gets nothing of its environment.
STORE = "@STORE@"
DOCKER = "@DOCKER@"
HOST = "@HOST@"

stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
inbox = queue.Queue()
lock = threading.Lock()


def say(what, data=b"", **fields):
    with lock:
        stdout.write(json.dumps({what: fields}).encode() + b"\n" + data)
        stdout.flush()


def listen():
    for line in stdin:
        ((what, fields),) = json.loads(line).items()
        inbox.put((what, fields, stdin.read(fields.get("size", 0))))
    inbox.put(("gone away", {}, b""))


def docker(*args):
    env = {"DOCKER_HOST": HOST, "HOME": "/var/empty"}
    return subprocess.run([DOCKER, *args], env=env, capture_output=True, text=True)


def asked(*args):
    ran = docker(*args)
    if ran.returncode != 0:
        raise Exception(f"docker {args[0]}: {ran.stderr.strip()}")
    return ran.stdout.strip()


def remove(name):
    label = f"label=axolet.workspace={name}"
    for one in asked("ps", "--all", "--quiet", "--filter", label).split():
        asked("rm", "--force", "--volumes", one)
    shutil.rmtree(os.path.join(STORE, name), ignore_errors=True)


def wipe(path):
    if os.path.isdir(path) and not os.path.islink(path):
        shutil.rmtree(path)
    elif os.path.lexists(path):
        os.unlink(path)


class Workspace:
    def __init__(self, name, dir, image, network, root, memory_mb, life_s, secrets, **_):
        self.name, self.dir, self.image, self.memory = name, dir, image, memory_mb
        self.root = os.path.join(STORE, name)
        if (network, root) != ("none", False):
            raise Exception("it only knows no network and no root")
        volumes = ["image", "inspect", "--format={{range $at, $_ := .Config.Volumes}}{{$at}} {{end}}"]
        if docker(*volumes, image).returncode != 0:
            asked("pull", "--quiet", image)
        volumes = asked(*volumes, image)
        if volumes:
            raise Exception(f"the image declares a volume: {volumes}")
        os.makedirs(self.root)

    def take(self):
        """Puts the entries that come in where they belong."""
        while True:
            what, fields, data = inbox.get()
            if what == "end":
                break
            path = self.root
            # A link that a command made must not lead out of here.
            *above, last = fields["path"].split("/")
            for name in above:
                path = os.path.join(path, name)
                if os.path.islink(path):
                    os.unlink(path)
                os.makedirs(path, exist_ok=True)
            path = os.path.join(path, last)
            wipe(path)
            if what == "dir":
                os.mkdir(path)
            elif what == "file":
                with open(path, "wb") as f:
                    f.write(data)
                os.chmod(path, fields["mode"])
                then = fields["mtime_ns"]
                os.utime(path, ns=(then, then))
        self.had = self.stamps()

    def all(self):
        """The directories, the files and how many others there are."""
        dirs, files, left_out = [], [], 0
        left = [""]
        while left:
            rel = left.pop()
            try:
                entries = list(os.scandir(os.path.join(self.root, rel)))
            except PermissionError:
                continue
            for entry in entries:
                path, is_ = rel + entry.name, entry.stat(follow_symlinks=False)
                if any("\udc80" <= c <= "\udcff" for c in entry.name):
                    left_out += 1
                    continue
                if stat.S_ISDIR(is_.st_mode):
                    dirs.append(path)
                    left.append(path + "/")
                elif stat.S_ISREG(is_.st_mode):
                    files.append((path, is_))
                else:
                    left_out += 1
        return dirs, sorted(files, key=lambda f: f[0]), left_out

    def stamps(self):
        return {path: self.stamp(s) for path, s in self.all()[1]}

    def stamp(self, s):
        return (s.st_ino, s.st_ctime_ns, s.st_size, s.st_mode)

    def run(self, argv, cwd, size, data):
        you = f"{os.geteuid()}:{os.getegid()}"
        args = ["create", "--interactive", "--init", f"--label=axolet.workspace={self.name}"]
        args += ["--network=none", "--read-only", "--tmpfs=/tmp:exec", "--cap-drop=ALL"]
        args += ["--security-opt=no-new-privileges", f"--user={you}", "--pids-limit=1024"]
        args += [f"--memory={self.memory}m", f"--memory-swap={self.memory}m", "--log-driver=none"]
        args += [f"--mount=type=bind,src={self.root},dst={self.dir}", f"--workdir={cwd}"]
        args += ["--env=HOME=/tmp", f"--entrypoint={argv[0]}", self.image, *argv[1:]]
        one = asked(*args).splitlines()[-1]
        runs = subprocess.Popen(
            [DOCKER, "start", "--attach", "--interactive", one],
            env={"DOCKER_HOST": HOST, "HOME": "/var/empty"},
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        started = "--format={{.State.StartedAt}}"
        while runs.poll() is None and asked("inspect", started, one).startswith("0001-"):
            time.sleep(0.05)
        say("started")

        def feed():
            try:
                runs.stdin.write(data)
                runs.stdin.close()
            except BrokenPipeError:
                pass

        def tell(stream, pipe):
            while some := pipe.read1(65536):
                say("out", some, stream=stream, size=len(some))

        both = [(1, runs.stdout), (2, runs.stderr)]
        tells = [threading.Thread(target=tell, args=of) for of in both]
        for thread in [threading.Thread(target=feed, daemon=True), *tells]:
            thread.start()
        while runs.poll() is None:
            try:
                what = inbox.get(timeout=0.05)[0]
            except queue.Empty:
                continue
            asked("rm", "--force", "--volumes", one)
            if what != "stop":
                raise EOFError
        for thread in tells:
            thread.join()
        docker("rm", "--force", "--volumes", one)
        self.give(runs.returncode)

    def give(self, code):
        dirs, files, left_out = self.all()
        say("ended", exit_code=code, left_out=left_out)
        for path in dirs:
            say("dir", path=path)
        same = 0
        for path, s in files:
            if self.had.get(path) == self.stamp(s):
                same += 1
                # Every second one, so that the tests see both ways.
                if same % 2:
                    say("same", path=path)
                    continue
            with open(os.path.join(self.root, path), "rb") as f:
                data = f.read()
            changed = s.st_mtime_ns
            mode = stat.S_IMODE(s.st_mode)
            say("file", data, path=path, mode=mode, mtime_ns=changed, size=len(data))
        say("end")
        self.had = self.stamps()


def opened(fields):
    here = Workspace(**fields)
    here.take()
    return here


def still(does):
    """Says that it is still at it, until it is done."""
    done = threading.Event()

    def tell():
        while not done.wait(20):
            say("still")

    tells = threading.Thread(target=tell)
    tells.start()
    try:
        return does()
    finally:
        done.set()
        tells.join()


def serve():
    here = None
    try:
        while True:
            what, fields, data = inbox.get()
            if what == "hello":
                version, platform = asked(
                    "version", "--format={{.Server.Version}} {{.Server.Os}}/{{.Server.Arch}}"
                ).split(" ")
                say("hello", protocol=1, version=f"docker {version}", platform=platform)
            elif what == "open":
                here = still(lambda: opened(fields))
                say("opened", memory_mb=fields["memory_mb"], life_s=fields["life_s"])
            elif what == "put":
                here.take()
                say("done")
            elif what == "exec":
                here.run(data=data, **fields)
            elif what == "remove":
                remove(fields["name"])
                say("removed")
            elif what == "gone away":
                raise EOFError
    except EOFError:
        if here:
            remove(here.name)
    except Exception as e:
        say("error", text=str(e))


threading.Thread(target=listen, daemon=True).start()
serve()
