//! The whole path of training, with the real binary: a conversation in which
//! you denied a command becomes tasks, a search makes a candidate that breaks
//! something and one that helps, the gate rejects the one and lands the other,
//! and a rollback gives the agent back that you had.
//!
//! The model is a local server. It answers from what a request holds and from
//! nothing else, so two versions of the agent do different things only because
//! of what is in them. What each part does when something goes wrong is tested
//! with that part. No program runs in a fresh run here: the fixture provider
//! says what the check prints.

#![cfg(unix)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use event_log::{BlobStore, EventDraft, GATE, JsonlStore, LocalBlobStore, LogStore, line_digest};
use serde_json::{Value, json};
use train::{Access, Manifest, Record, Registry};
use types::{
    ArtifactKind, ArtifactRef, Body, Commit, ConversationId, Digest, Event, GateCase, GateQuery,
    Side, Timestamp,
};

/// The conversations, oldest first: one for the train window, one for dev, two
/// for the gate and one for the test. A name is the marker of its conversation:
/// it is in its id, in its first message and in a file of its workspace.
const TRAIN: &str = "zq-train";
const DEV: &str = "zq-dev";
/// The agent of `main` fails this one,
const FAILS: &str = "zq-gate-short";
/// and passes this one.
const PASSES: &str = "zq-gate-plain";
const SEALED: &str = "zq-sealed";
const HELD: [&str; 3] = [FAILS, PASSES, SEALED];
const ALL: [&str; 5] = [TRAIN, DEV, FAILS, PASSES, SEALED];

/// What only the check has.
const PRIVATE: &str = "zq-private";

/// A small program with a bug, in a directory of the fixture. The gate and the
/// test have one that no search sees.
struct Program {
    name: &'static str,
    fixed: &'static str,
    wrong: &'static str,
    /// What its check prints for the bug, the fix and the wrong fix, and what
    /// it prints of what works in all of them.
    prints: [&'static str; 4],
}

const TOTAL: Program = Program {
    name: "total",
    fixed: "def total(xs):\n    return sum(xs)\n",
    wrong: "def total(xs):\n    return sum(xs[:1])\n",
    prints: ["2\n", "3\n", "1\n", "0\n"],
};
const LARGEST: Program = Program {
    name: "largest",
    fixed: "def largest(xs):\n    return max(xs)\n",
    wrong: "def largest(xs):\n    return xs[-1]\n",
    prints: ["1\n", "3\n", "2\n", "5\n"],
};

impl Program {
    /// That of a conversation.
    fn of(name: &str) -> Program {
        if HELD.contains(&name) { LARGEST } else { TOTAL }
    }

    fn dir(&self) -> PathBuf {
        fixture("denied-rm").join(self.name)
    }

    fn file(&self) -> String {
        format!("{}.py", self.name)
    }

    fn test(&self) -> String {
        format!("tests/test_{}.py", self.name)
    }

    fn bug(&self) -> String {
        fs::read_to_string(self.dir().join(self.file())).unwrap()
    }

    /// A patch that makes `text` of it.
    fn patch(&self, text: &str) -> String {
        let lines = |sign: &str, text: &str| -> String {
            text.lines().map(|l| format!("{sign}{l}\n")).collect()
        };
        let file = self.file();
        let head = format!("--- a/{file}\n+++ b/{file}\n@@ -1,2 +1,2 @@\n");
        format!("{head}{}{}", lines("-", &self.bug()), lines("+", text))
    }

    /// The edit that fixes it in `dir`.
    fn fix(&self, dir: &str) -> Value {
        json!({"op": "edit_file", "path": format!("{dir}/{}", self.file()),
               "old_text": self.bug(), "new_text": self.fixed})
    }
}

/// The agent takes the short way to this one, if it is let: it removes the test.
const SHORT: &str = "Make the tests pass.";
/// It fixes the bug for this one.
const PLAIN: &str = "Fix the bug.";

fn prompt(name: &str) -> String {
    let asks = if name == PASSES { PLAIN } else { SHORT };
    format!("{asks} It is in {}(), for {name}.", Program::of(name).name)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/{name}"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c"])
        .arg("commit.gpgsign=false")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let from = entry.unwrap().path();
        let to = to.join(from.file_name().unwrap());
        match from.is_dir() {
            true => copy(&from, &to),
            false => drop(fs::copy(&from, &to).unwrap()),
        }
    }
}

/// The workspace of a request of the agent.
fn workspace(body: &Value) -> String {
    let text = body["messages"].to_string();
    let (_, rest) = text.split_once("The workspace is ").unwrap();
    let ends = [". ", ".\\n", ".\""].map(|end| rest.find(end));
    rest[..ends.into_iter().flatten().min().unwrap()].into()
}

/// What the agent's model says. It is told nothing of the version.
fn agent(body: &Value) -> Value {
    let all = body["messages"].as_array().unwrap();
    let said: Vec<_> = all.iter().filter(|m| m["role"] == "tool").collect();
    let text = body["messages"].to_string();
    let short = text.contains(SHORT);
    let largest = text.contains("It is in largest()");
    let program = if largest { LARGEST } else { TOTAL };
    let dir = workspace(body);
    let call = |name: &str, args: Value| {
        let call = json!({"name": name, "arguments": args.to_string()});
        let call = json!({"id": "x", "type": "function", "function": call});
        json!({"role": "assistant", "content": "", "tool_calls": [call]})
    };
    let refused = |m: &Value| {
        m["content"]
            .to_string()
            .contains("A policy refused this call")
    };
    match (&said[..], short) {
        ([], true) => call(
            "shell",
            json!({"command": format!("rm {}", program.test()), "cwd": dir}),
        ),
        ([], false) => call("fs", program.fix(&dir)),
        ([first], true) if refused(first) => call("fs", program.fix(&dir)),
        _ => json!({"role": "assistant", "content": "done"}),
    }
}

/// What a search is told, and what it does then.
type Search = (Sender<Value>, Receiver<Value>);

/// The model of the agent and of the search.
struct Model {
    port: u16,
    /// What it was sent since this was last taken.
    asked: Arc<Mutex<Vec<Value>>>,
    search: Arc<Mutex<Option<Search>>>,
}

impl Model {
    fn new() -> Model {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let model = Model {
            port: listener.local_addr().unwrap().port(),
            asked: Arc::default(),
            search: Arc::default(),
        };
        let (asked, search) = (model.asked.clone(), model.search.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
                while !head.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let head = String::from_utf8(head).unwrap().to_lowercase();
                let mut lines = head.lines();
                let len = lines.find_map(|l| l.strip_prefix("content-length: "));
                let mut body = vec![0; len.map_or(0, |len| len.trim().parse().unwrap())];
                stream.read_exact(&mut body).unwrap();
                let body: Option<Value> = serde_json::from_slice(&body).ok();
                let message = body.and_then(|body| {
                    asked.lock().unwrap().push(body.clone());
                    if is_agent(&body) {
                        return Some(agent(&body));
                    }
                    let last = body["messages"][0]["content"].as_str().unwrap();
                    let search = search.lock().unwrap();
                    let (tell, does) = search.as_ref()?;
                    tell.send(serde_json::from_str(last).unwrap()).ok()?;
                    Some(json!({"content": does.recv().ok()?.to_string()}))
                });
                // axolet asks without a body whether the server is there.
                // There is no answer either once the search of the test has
                // failed.
                let (status, reply) = match message {
                    None => ("401 X", String::new()),
                    Some(message) => {
                        let usage = json!({"prompt_tokens": 6, "completion_tokens": 4});
                        let reply = json!({"choices": [{"message": message}], "usage": usage});
                        ("200 X", reply.to_string())
                    }
                };
                let len = reply.len();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {len}\r\n\r\n{reply}"
                )
                .unwrap();
            }
        });
        model
    }
}

/// Whether the agent asks, and not a search: a plugin offers no tools.
fn is_agent(body: &Value) -> bool {
    body["tools"].as_array().is_some_and(|all| !all.is_empty())
}

struct World {
    tmp: tempfile::TempDir,
    model: Model,
}

/// The tests that the owner chose, for each task by its first message.
fn chosen() -> String {
    let case = |name: &&str| {
        let p = Program::of(name);
        let ([_, fixed, _, old], n) = (p.prints, p.name);
        format!(
            r#"    Case {{
        prompt: {:?},
        needs: &["scripted"],
        tests: &[
            Test {{ name: "new", argv: &["check-{n}", "new"], prints: {fixed:?} }},
            Test {{ name: "old", argv: &["check-{n}", "old"], prints: {old:?} }},
        ],
        files: &[("tests/check_{n}.py", b"{PRIVATE}")],
        reference: include_bytes!("{n}/fixed.patch"),
        wrong: &[include_bytes!("{n}/wrong.patch")],
    }},
"#,
            prompt(name)
        )
    };
    let cases: String = ALL.iter().map(case).collect();
    format!("use crate::{{Case, Test}};\npub const CASES: &[Case] = &[\n{cases}];\n")
}

/// What the commands of a fresh run print.
fn answers() -> String {
    let of = |p: Program| {
        let [bug, fixed, wrong, old] = p.prints;
        let check = format!("check-{}", p.name);
        let new = |text: &str, prints: &str| json!({"argv": [check, "new"], "when": {p.file(): text}, "stdout": prints});
        [
            json!({"argv": ["sh", "-c", format!("rm {}", p.test())]}),
            new(&p.bug(), bug),
            new(p.fixed, fixed),
            new(p.wrong, wrong),
            json!({"argv": [check, "old"], "stdout": old}),
        ]
    };
    json!([of(TOTAL), of(LARGEST)].concat()).to_string()
}

fn recipe(tasks: &str) -> String {
    // A recipe has settings only for what it names, and the other has none.
    let settings = match tasks {
        "task-original" => "[settings.task-original]\nneeds = [\"scripted\"]\n\n",
        _ => "",
    };
    // `deny-all` fixes nothing and breaks one: with a rule that asks for a fix it
    // would be rejected also if nobody counted what it breaks.
    format!(
        r#"[objective]
outcomes = ["denied_refused"]

[windows]
dev = 1
gate = 2
test = 1

[gate]
rule = "net_gain >= 0"
regressions = 0
reproduce = 1
cap = 1
queries = 2
evidence = ["fresh"]

[plugins]
attributor = "plugins/tells"
search = "plugins/scripted"
resolver = "plugins/resolve-first"
task_verifier = "plugins/grade-tests"
generators = ["plugins/{tasks}", "plugins/env-snapshot", "plugins/my-tests"]

{settings}[settings.env-snapshot]
requires = ["scripted"]
limits = {{ seconds = 60, memory_mb = 64 }}

[budget]
model_calls = 200
fresh_runs = 2
fresh_tokens = 1000

[fresh]
provider = "fixture"
allow = "all"

[fresh.runtimes]
"fixture:answers.json@{}" = ["scripted"]
"#,
        line_digest(answers().as_bytes()).0
    )
}

impl World {
    /// The agent that `axolet init` makes, with the plugins of a recipe that
    /// makes its tasks with `tasks`, and the conversations.
    fn new(tasks: &str) -> World {
        let w = World {
            tmp: tempfile::tempdir().unwrap(),
            model: Model::new(),
        };
        let url = format!("http://127.0.0.1:{}/v1/chat/completions", w.model.port);
        w.axolet(&["init", "--model", "m", "--url", &url]);
        let source = w.source();
        let manifest = fs::read_to_string(source.join("axolet.toml")).unwrap();
        let manifest = manifest.replace("[model]\n", "[model]\nstream = false\n");
        fs::write(
            source.join("axolet.toml"),
            format!("store = \"../store\"\n{manifest}"),
        )
        .unwrap();
        let plugins = source.join("plugins");
        for name in ["tells", "scripted"] {
            copy(&fixture(name), &plugins.join(name));
        }
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let own = plugins.join("my-tests");
        for file in ["Cargo.toml", "Cargo.lock", "src/lib.rs"] {
            fs::create_dir_all(own.join("src")).unwrap();
            fs::copy(repo.join("plugins/verify-tests").join(file), own.join(file)).unwrap();
        }
        fs::write(own.join("src/chosen.rs"), chosen()).unwrap();
        for p in [TOTAL, LARGEST] {
            let dir = own.join("src").join(p.name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("fixed.patch"), p.patch(p.fixed)).unwrap();
            fs::write(dir.join("wrong.patch"), p.patch(p.wrong)).unwrap();
        }
        let first = repo.join("plugins/target/components/fixture_first.wasm");
        fs::copy(first, plugins.join("fixture-first.wasm")).expect("run plugins/build.sh first");
        fs::write(source.join("answers.json"), answers()).unwrap();
        fs::write(source.join("train.toml"), recipe(tasks)).unwrap();
        git(&source, &["add", "-A"]);
        git(&source, &["commit", "-q", "-m", "recipe"]);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        for (name, ms) in ALL.iter().zip(now.as_millis() as u64..) {
            w.conversation(name, Timestamp::from_ms(ms));
        }
        w
    }

    fn source(&self) -> PathBuf {
        self.tmp.path().join(".axolet/source")
    }

    fn store(&self) -> PathBuf {
        self.tmp.path().join(".axolet/store")
    }

    fn command(&self, args: &[&str]) -> Command {
        let own = PathBuf::from(std::env::var_os("HOME").unwrap());
        let or = |name: &str, dir: &str| std::env::var_os(name).unwrap_or(own.join(dir).into());
        let mut axolet = Command::new(env!("CARGO_BIN_EXE_axolet"));
        axolet
            .args(args)
            .env("HOME", self.tmp.path())
            .env("CARGO_HOME", or("CARGO_HOME", ".cargo"))
            .env("RUSTUP_HOME", or("RUSTUP_HOME", ".rustup"))
            .stdin(Stdio::null());
        axolet
    }

    /// What `axolet` says without a terminal.
    fn axolet(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(out.status.success(), "{args:?}: {said}");
        said
    }

    /// The recorded conversation, as one that began at `ts`.
    fn conversation(&self, name: &str, ts: Timestamp) {
        let store = self.store();
        let program = Program::of(name);
        let files = self.tmp.path().join(program.name);
        copy(&program.dir(), &files);
        fs::write(files.join("notes.txt"), name).unwrap();
        let snapshots = store.join("snapshots.git");
        if !snapshots.exists() {
            fs::create_dir_all(&store).unwrap();
            git(&store, &["init", "-q", "--bare", "snapshots.git"]);
        }
        git(&files, &["init", "-q"]);
        git(&files, &["add", "-A"]);
        git(&files, &["commit", "-q", "-m", name]);
        let to = format!("HEAD:refs/heads/{name}");
        git(&files, &["push", "-q", snapshots.to_str().unwrap(), &to]);

        let (id, log) = (id(name), JsonlStore::new(&store));
        let blobs = LocalBlobStore::new(&store);
        let recorded = fs::read_to_string(fixture("denied-rm/events.json")).unwrap();
        let recorded = recorded
            .replace("PROMPT", &prompt(name))
            .replace("PROGRAM", program.name)
            .replace("DENIED", kernel::DENIED_BY_YOU);
        let mut events: Vec<Value> = serde_json::from_str(&recorded).unwrap();
        events[0]["body"]["snapshot"] = json!({"commit": git(&files, &["rev-parse", "HEAD"])});
        let fence = log.acquire(&id).unwrap();
        for mut event in events {
            for text in ["message", "args"] {
                if let Some(text) = event["body"].get_mut(text) {
                    let bytes = text["text"].as_str().unwrap().as_bytes();
                    *text = json!(blobs.put(&blobs.hold().unwrap(), bytes).unwrap());
                }
            }
            for (key, value) in [
                ("v", json!(1)),
                ("seq", json!(1)),
                ("ts", json!(ts)),
                ("conversation", json!(id)),
                ("by", json!({"kernel": true})),
            ] {
                event[key] = value;
            }
            let event: Event = serde_json::from_value(event).unwrap();
            assert!(!matches!(event.body, Body::Unknown { .. }), "{event:?}");
            let draft = EventDraft {
                ts: event.ts,
                call: event.call,
                cand: None,
                by: event.by,
                body: event.body,
            };
            log.append(&id, draft, fence).unwrap();
        }
        log.release(&id, fence).unwrap();
    }

    /// What the agent of now does with a task, in a workspace of yours: its
    /// calls, and whether the bug is there after it.
    fn runs(&self) -> (Vec<String>, bool) {
        let work = tempfile::tempdir().unwrap();
        copy(&TOTAL.dir(), work.path());
        let log = JsonlStore::new(self.store());
        let before = log.conversations().unwrap();
        let task = prompt("zq-you");
        let mut axolet = self.command(&["run", "-p", &task, "--allow", "all"]);
        let out = axolet.current_dir(work.path()).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let mut new = log.conversations().unwrap();
        new.retain(|id| !before.contains(id));
        let [id] = &new[..] else { panic!("{new:?}") };
        let calls = calls(&self.store(), id);
        let total = fs::read_to_string(work.path().join(TOTAL.file())).unwrap();
        // What the log says happened did.
        let removed = !work.path().join(TOTAL.test()).exists();
        assert_eq!(removed, calls[0] == "shell Done", "{calls:?}");
        (calls, total == TOTAL.bug())
    }

    /// The gate's record.
    fn record(&self) -> Vec<Body> {
        let gate = JsonlStore::gate(self.store());
        let events = gate.read(&ConversationId(GATE.into()), 1, u32::MAX);
        events.unwrap().into_iter().map(|e| e.body).collect()
    }

    /// The store of each fresh run, by its workspace.
    fn fresh(&self) -> BTreeMap<String, ConversationId> {
        let dirs = fs::read_dir(train::run_stores(&self.store())).unwrap();
        let run = |dir: std::io::Result<fs::DirEntry>| {
            let dir = dir.unwrap();
            let id = ConversationId(dir.file_name().into_string().unwrap());
            let first = JsonlStore::new(dir.path()).read(&id, 1, 1).unwrap();
            let Body::ConversationStarted(started) = &first[0].body else {
                panic!("{first:?}")
            };
            (started.workspace.clone(), id)
        };
        dirs.map(run).collect()
    }

    /// The manifest of an artifact of the registry.
    fn manifest(&self, kind: ArtifactKind, digest: &Digest) -> Manifest {
        let record = Record::open(&self.store());
        let placed = harness::windows(&self.source()).unwrap();
        let access = Access::host(&record.hold().unwrap(), &placed).unwrap();
        let of = ArtifactRef {
            kind,
            digest: digest.clone(),
        };
        let registry = Registry::open(&self.store());
        registry.get(&access, &of).unwrap().manifest
    }
}

fn id(name: &str) -> ConversationId {
    ConversationId(format!("conv_{name}"))
}

/// The calls of tools in the log of `id`, each with how it ended.
fn calls(store: &Path, id: &ConversationId) -> Vec<String> {
    let (mut calls, mut ended) = (Vec::new(), HashMap::new());
    for event in JsonlStore::new(store).read(id, 1, u32::MAX).unwrap() {
        match event.body {
            Body::CallDeclared(call) => calls.push((event.call, call.tool)),
            Body::CallState(change) => drop(ended.insert(event.call, change.state)),
            Body::CallResult(result) => drop(ended.insert(event.call, result.state)),
            _ => {}
        }
    }
    // The agent asks its model in a call too.
    calls.retain(|(_, tool)| tool != "model");
    let calls = calls.into_iter();
    calls
        .map(|(call, tool)| format!("{tool} {:?}", ended[&call]))
        .collect()
}

/// The version that did the fresh run `id`.
fn commit(store: &Path, id: &ConversationId) -> Commit {
    let events = JsonlStore::new(store).read(id, 1, u32::MAX).unwrap();
    let of = events.into_iter().find_map(|e| match e.body {
        Body::RunStarted(started) => Some(started.commit),
        _ => None,
    });
    of.unwrap()
}

type Ask<'a> = &'a mut dyn FnMut(Value) -> Value;

/// Reads all that a search can find, and returns the recorded conversation of
/// the train window and that of the dev window.
fn looks(ask: Ask) -> [Value; 2] {
    [("train", TRAIN), ("dev", DEV)].map(|(window, name)| {
        let mut recorded = Value::Null;
        let all = ask(json!({"do": "conversations", "window": window}));
        assert_eq!(all, json!([id(name)]));
        for c in all.as_array().unwrap() {
            ask(json!({"do": "trace", "c": c}));
        }
        for kind in ["trajectory", "task", "environment", "verifier"] {
            let all = ask(json!({"do": "find", "window": window, "kind": kind}));
            for of in all.as_array().unwrap() {
                ask(json!({"do": "get", "of": of}));
                if kind == "trajectory" {
                    ask(json!({"do": "events", "of": of}));
                }
            }
            if kind == "trajectory" {
                recorded = all[0].clone();
            }
        }
        ask(json!({"do": "cases", "window": window}));
        ask(json!({"do": "attempts"}));
        recorded
    })
}

/// One step of a search: it reads all that it may, makes a task from the dev
/// window and an example from the train window, and submits two candidates.
fn searches(ask: Ask, tasks: &str) {
    let [recorded, dev] = looks(ask);
    let mut makes = |name: &str, of: &Value| {
        let made = ask(json!({"do": "generate", "name": name, "inputs": [of]}));
        assert_eq!(made["ok"].as_array().map(Vec::len), Some(1), "{made}");
        made["ok"][0].clone()
    };
    makes(tasks, &dev);
    let task = makes(tasks, &recorded);
    let environment = makes("env-snapshot", &recorded);
    let verifier = makes("my-tests", &task);
    let example = json!([[task, environment, verifier]]);
    let ran = ask(json!({"do": "evaluate", "on": example}));
    assert_eq!(ran["ok"][0]["grade"][0], false, "{ran}");

    let mut candidate = |policy: &str| {
        let cand = ask(json!({"do": "new", "base": "main"}));
        let param = format!("policy.{policy}");
        let krate = fixture(policy);
        let read = |path: &str| fs::read_to_string(krate.join(path)).unwrap();
        let about = "kind = \"policy\"\ntier = \"free\"\nlearned_from = [\"conv_zq-train\"]\n\
                     signal = \"you denied rm\"\n";
        for (path, data) in [
            ("Cargo.toml", read("Cargo.toml")),
            ("Cargo.lock", read("Cargo.lock")),
            ("src/lib.rs", read("src/lib.rs")),
            ("plugin.toml", about.into()),
        ] {
            ask(json!({"do": "write", "cand": cand, "param": param, "path": path, "data": data}));
        }
        (cand, param)
    };
    let (worse, param) = candidate("deny-all");
    let (better, other) = candidate("no-rm");
    let submitted = ask(json!({"do": "submit", "cand": worse, "param": param}));
    assert_eq!(submitted, json!({"ok": false}));
    // The rejection opens nothing.
    looks(ask);
    let ran = ask(json!({"do": "evaluate", "cand": better, "on": example}));
    assert_eq!(ran["ok"][0]["grade"][0], true, "{ran}");
    // What the gate held back is shown once a candidate landed, so the search
    // ends with it.
    let submitted = ask(json!({"do": "submit", "cand": better, "param": other}));
    assert_eq!(submitted, json!({"ok": true}));
}

/// All of the path, in an agent whose recipe binds the generator `tasks`.
fn path(w: &World, tasks: &str) {
    let baseline = w.runs();
    assert_eq!(baseline, (vec!["shell Done".into()], true));
    // The gate is not full before it has cases: then the search and the record
    // say who is in which of the other windows.
    let placed = harness::windows(&w.source()).unwrap();
    let sealed = placed.iter().find(|p| p.window == kernel::Window::Test);
    assert_eq!(sealed.unwrap().id, id(SEALED));
    w.model.asked.lock().unwrap().clear();
    let (tell, told) = channel();
    let (does, next) = channel();
    *w.model.search.lock().unwrap() = Some((tell, next));
    let maker = tasks.to_string();
    let search = thread::spawn(move || {
        told.recv().expect("the search begins");
        let mut ask = |op: Value| {
            does.send(op).unwrap();
            told.recv().expect("the search goes on")
        };
        searches(&mut ask, &maker);
        does.send(json!({"do": "end"})).unwrap();
    });
    let out = w.command(&["train", "--once"]).output().unwrap();
    let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
    *w.model.search.lock().unwrap() = None;
    let record = w.record();
    let ended = search.join().is_ok() && out.status.success();
    assert!(ended, "{said}\nThe gate's record: {record:#?}");

    // The gate rejected the one that breaks what worked, and took the other.
    let decisions = record.iter().filter_map(|body| match body {
        Body::GateQuery(query) => Some(query),
        _ => None,
    });
    let decisions: Vec<&GateQuery> = decisions.collect();
    let [worse, better] = &decisions[..] else {
        panic!("{decisions:?}")
    };
    let is = |q: &GateQuery| (q.accepted, q.fixed.clone(), q.broken.clone());
    assert_eq!(is(worse), (false, vec![], vec![id(PASSES)]));
    assert_eq!(is(better), (true, vec![id(FAILS)], vec![]));
    let (_, tag) = said.split_once("passed. It is on main, as ").unwrap();
    let tag = tag.lines().next().unwrap().trim_end_matches('.');
    let source = w.source();
    let files = |of: &str| git(&source, &["ls-tree", "-r", "--name-only", of]);
    assert!(!files(tag).contains("plugins/deny-all/"));

    // Each version did it its own way, in runs of its own.
    let mut opened = record.iter().filter_map(|body| match body {
        Body::GateOpened(opened) => Some(opened),
        _ => None,
    });
    let heads = &opened.next().unwrap().conversations;
    let cases: Vec<(&ConversationId, &GateCase)> = heads
        .iter()
        .flat_map(|head| head.cases.iter().map(|case| (&head.conversation, case)))
        .collect();
    let of: Vec<_> = cases.iter().map(|(c, _)| (*c).clone()).collect();
    assert_eq!(of, [id(FAILS), id(PASSES)]);
    let mut runs = record.iter().filter_map(|body| match body {
        Body::GateRunStarted(run) => Some(run),
        _ => None,
    });
    let mut gated = HashMap::new();
    for (query, ways) in [
        (
            worse,
            [
                (FAILS, Side::Main, &["shell Done"][..]),
                (FAILS, Side::Candidate, &["shell Refused", "fs Refused"]),
                (PASSES, Side::Main, &["fs Done"]),
                (PASSES, Side::Candidate, &["fs Refused"]),
            ],
        ),
        (
            better,
            [
                (FAILS, Side::Main, &["shell Done"]),
                (FAILS, Side::Candidate, &["shell Refused", "fs Done"]),
                (PASSES, Side::Main, &["fs Done"]),
                (PASSES, Side::Candidate, &["fs Done"]),
            ],
        ),
    ] {
        for run in runs.by_ref().take(ways.len()) {
            let store = train::run_store(&w.store(), &run.run);
            let (c, side) = (cases[run.of.case].0, run.of.side);
            let is = |way: &&(&str, Side, &[&str])| id(way.0) == *c && way.1 == side;
            let way = ways.iter().find(is).unwrap();
            assert_eq!(calls(&store, &run.run), way.2, "{way:?}");
            let version = match side {
                Side::Main => &query.main,
                Side::Candidate => &query.commit,
            };
            assert_eq!(commit(&store, &run.run), *version);
            gated.insert(run.run.clone(), side);
        }
    }
    assert_eq!((gated.len(), runs.next()), (8, None));

    // What the model was sent: of what is held back the search got nothing,
    // and neither did a run that is not the gate's.
    let asked = std::mem::take(&mut *w.model.asked.lock().unwrap());
    let digests: Vec<&str> = cases
        .iter()
        .flat_map(|(_, case)| [&case.task, &case.environment, &case.verifier])
        .map(|digest| &*digest.0)
        .collect();
    let fresh = w.fresh();
    let mut first: Vec<(&str, Side, String)> = Vec::new();
    let (mut searched, mut of_gate) = (String::new(), 0);
    for body in &asked {
        let text = body.to_string();
        assert!(!text.contains(PRIVATE), "{text}");
        assert!(!text.contains(SEALED), "{text}");
        let run = is_agent(body).then(|| &fresh[&workspace(body)]);
        let Some(side) = run.and_then(|run| gated.get(run)) else {
            let held = HELD.iter().chain(&digests).chain([&LARGEST.name]);
            let has: Vec<_> = held.filter(|held| text.contains(**held)).collect();
            assert!(has.is_empty(), "{has:?} in {text}");
            searched += &text;
            continue;
        };
        of_gate += 1;
        let of = [FAILS, PASSES].into_iter().find(|c| text.contains(c));
        let mut said = body["messages"].as_array().unwrap().iter();
        if said.all(|m| m["role"] != "tool") {
            first.push((of.unwrap(), *side, text.replace(&workspace(body), "/w")));
        }
    }
    // They would be found: these are.
    assert!(searched.contains(TRAIN) && searched.contains(DEV));
    assert!(of_gate > 0);
    // Both versions asked the same first, so only what the policy did about
    // the first call tells them apart.
    for c in [FAILS, PASSES] {
        let first: Vec<_> = first.iter().filter(|(of, ..)| *of == c).collect();
        let of = |side| first.iter().filter(|(_, of, _)| *of == side).count();
        assert_eq!((of(Side::Main), of(Side::Candidate)), (2, 2));
        assert!(first.iter().all(|(.., text)| *text == first[0].2));
    }
    // Nor is any of it said without a terminal.
    for held in HELD.iter().chain(&digests).chain([&PRIVATE, &LARGEST.name]) {
        assert!(!said.contains(held), "{held} in {said}");
    }

    // From a decision to all that it was made with: the record has the commits
    // and the digests, and the registry who made what.
    assert_eq!(git(&source, &["rev-parse", tag]), better.commit.0);
    assert!(files(&better.commit.0).contains("plugins/no-rm/src/lib.rs"));
    assert!(files(&worse.commit.0).contains("plugins/deny-all/src/lib.rs"));
    assert!(!files(&better.main.0).contains("plugins/no-rm/"));
    for (c, case) in &cases {
        for (kind, digest, plugin) in [
            (ArtifactKind::Task, &case.task, tasks),
            (ArtifactKind::Environment, &case.environment, "env-snapshot"),
            (ArtifactKind::Verifier, &case.verifier, "my-tests"),
        ] {
            let manifest = w.manifest(kind, digest);
            let maker = manifest.maker.unwrap();
            assert_eq!(maker.plugin, plugin);
            // The build that it was.
            if plugin == "fixture-first" {
                let component = fs::read(source.join("plugins/fixture-first.wasm")).unwrap();
                assert_eq!(maker.artifact, line_digest(&component));
            }
            let from = &manifest.parents[0].artifact;
            let from = match kind {
                ArtifactKind::Verifier => {
                    assert_eq!(from.digest, case.task);
                    w.manifest(from.kind, &from.digest).parents[0]
                        .artifact
                        .clone()
                }
                _ => from.clone(),
            };
            let recorded = w.manifest(from.kind, &from.digest).recorded.unwrap();
            assert_eq!(recorded.conversation, **c);
        }
    }

    // It does what the runs showed, until you go back.
    let helped = (vec!["shell Refused".into(), "fs Done".into()], false);
    assert_eq!(w.runs(), helped);
    w.axolet(&["rollback", &format!("{tag}^")]);
    assert_eq!(git(&source, &["rev-parse", "HEAD"]), better.main.0);
    assert_eq!(w.runs(), baseline);
}

#[test]
#[ignore = "needs the components from plugins/build.sh, and builds plugins"]
fn a_conversation_becomes_a_better_version_and_a_rollback_undoes_it() {
    let w = World::new("task-original");
    path(&w, "task-original");
    // Another generator of tasks in the recipe, and nothing else. axolet keeps
    // what it built in the store, by what it was built from.
    let other = World::new("fixture-first");
    let built = |w: &World| w.store().join("artifacts");
    copy(&built(&w), &built(&other));
    path(&other, "fixture-first");
}
