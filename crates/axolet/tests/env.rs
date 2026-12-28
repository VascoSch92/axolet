//! `axolet env`, run as the real binary with its own `HOME`: a conversation
//! becomes an environment, and the agent does its task again there. The agent
//! is the one that `axolet init` makes, with no `train.toml`, and its model is
//! a server here that runs one command and then ends the turn.
//!
//! The containers are Docker's, on a small image with Python.

#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use event_log::{BlobStore, EventDraft, JsonlStore, LocalBlobStore, LogStore};
use gateway::{Secret, Secrets};
use harness::{Contents, Index};
use host::Reading;
use kernel::Window;
use serde_json::{Value, json};
use train::{Access, Placed, Record, Registry};
use types::{
    ArtifactKind, Body, By, CallDeclared, CallId, CallState, CallStateChange, Claims,
    ConversationId, ConversationStarted, Decision, Risk, RunEnd, Timestamp,
};

/// Python 3.13 on Alpine, for each processor.
const PYTHON: &str = "docker.io/library/python@sha256:\
                      2dafa4c95926379dcc636436837cce19e084c7c42cf65f141e011529febca06e";

const BUG: &str = "def total(xs):\n    return sum(xs[1:])\n";
/// What is in the known fix, in a test, in a file of the tests and in an
/// answer, and nowhere else.
const PRIVATE: [&str; 4] = ["zq-fix", "zq-test", "zq-file", "zq-answer"];
const FIXED: &str = "def total(xs):  # zq-fix\n    return sum(xs)\n";
const FIX: &str = "sed -i 's/xs.1:./xs/' total.py";

fn axolet(home: &Path, args: &[&str]) -> Command {
    static HOST: OnceLock<String> = OnceLock::new();
    // Docker finds its daemon by what is in the real home.
    let host = HOST.get_or_init(|| {
        let mut ask = Command::new("docker");
        ask.args(["context", "inspect", "--format={{.Endpoints.docker.Host}}"]);
        text(&ask.output().unwrap().stdout).trim().into()
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_axolet"));
    cmd.args(args)
        .env("HOME", home)
        .env("DOCKER_HOST", host)
        .env_remove("XDG_CONFIG_HOME");
    cmd
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c"])
        .arg("commit.gpgsign=false")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// What the model does with a task, and all that it was sent.
#[derive(Default)]
struct Model {
    /// Each a tool and its arguments.
    does: Mutex<Vec<(&'static str, Value)>>,
    sent: Mutex<Vec<String>>,
}

impl Model {
    fn serve(self: &Arc<Self>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let model = self.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let head = text(&head).to_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "));
                let mut body = vec![0; len.unwrap().trim().parse().unwrap()];
                stream.read_exact(&mut body).unwrap();
                let reply = model.reply(text(&body));
                let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close";
                let len = reply.len();
                let out = format!("{head}\r\ncontent-length: {len}\r\n\r\n{reply}");
                stream.write_all(out.as_bytes()).unwrap();
            }
        });
        port
    }

    fn reply(&self, body: String) -> String {
        let request: Value = serde_json::from_str(&body).unwrap();
        let last = request["messages"].as_array().unwrap().last().unwrap();
        let mut message = json!({"content": "ok"});
        if last["role"] != "tool" {
            let system = request["messages"][0]["content"].as_str().unwrap();
            let (_, here) = system.split_once("The workspace is ").unwrap();
            let here = here.lines().next().unwrap().trim_end_matches('.');
            let does = self.does.lock().unwrap();
            let call = |(i, (tool, args)): (usize, &(_, Value))| {
                let args = args.to_string().replace("{HERE}", here);
                json!({"id": format!("x{i}"), "type": "function",
                       "function": {"name": tool, "arguments": args}})
            };
            message["tool_calls"] = does.iter().enumerate().map(call).collect();
        }
        self.sent.lock().unwrap().push(body);
        json!({"choices": [{"message": message}],
               "usage": {"prompt_tokens": 10, "completion_tokens": 5}})
        .to_string()
    }

    fn asked(&self) -> usize {
        self.sent.lock().unwrap().len()
    }
}

fn shell(command: &str) -> (&'static str, Value) {
    ("shell", json!({"command": command, "cwd": "{HERE}"}))
}

struct World {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    model: Arc<Model>,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let model = Arc::new(Model::default());
        let url = format!("http://127.0.0.1:{}/v1/chat/completions", model.serve());
        let out = axolet(&home, &["init", "--model", "scripted", "--url", &url]).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{out:?}");
        let w = World {
            _tmp: tmp,
            home,
            model,
        };
        let manifest = w.source().join("axolet.toml");
        let was = fs::read_to_string(&manifest).unwrap();
        let was = was.replace("# stream = false", "stream = false");
        // By its path, so that a test finds it too: its `HOME` is another.
        let store = w.store().to_str().unwrap().to_string();
        let store = toml::Value::from(store);
        fs::write(&manifest, format!("store = {store}\n{was}")).unwrap();
        git(&w.source(), &["commit", "-q", "-a", "-m", "no stream"]);
        w
    }

    fn source(&self) -> PathBuf {
        self.home.join(".axolet/source")
    }

    fn store(&self) -> PathBuf {
        self.home.join(".axolet/store")
    }

    /// A directory with these files, and `total.py`.
    fn dir(&self, name: &str, total: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = self.home.join(name);
        fs::create_dir(&dir).unwrap();
        for (path, data) in files.iter().chain(&[("total.py", total)]) {
            fs::write(dir.join(path), data).unwrap();
        }
        dir
    }

    /// A conversation that counts for training: you denied a call.
    fn denied(&self, id: &str) {
        let (c, call) = (ConversationId(id.into()), CallId("1.1.1".into()));
        let blobs = LocalBlobStore::new(self.store());
        let args = blobs.put(&blobs.hold().unwrap(), b"{}").unwrap();
        let log = JsonlStore::new(self.store());
        let fence = log.acquire(&c).unwrap();
        let state = |state, verdict, reason: Option<&str>| {
            Body::CallState(CallStateChange {
                state,
                verdict,
                reason: reason.map(Into::into),
                deadline: (state == CallState::Asking).then_some(Timestamp::MAX),
            })
        };
        let started = ConversationStarted {
            workspace: "/w".into(),
            snapshot: None,
        };
        let claims = Claims {
            reads: vec![],
            writes: vec!["dir:/w".into()],
            risk: Risk::Destructive,
        };
        let tool = "shell".into();
        for (n, body) in [
            Body::ConversationStarted(started),
            Body::CallDeclared(CallDeclared { tool, claims, args }),
            state(CallState::Deciding, None, None),
            state(CallState::Asking, Some(Decision::Ask), None),
            state(CallState::Refused, None, Some(kernel::DENIED_BY_YOU)),
        ]
        .into_iter()
        .enumerate()
        {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let draft = EventDraft {
                ts: Timestamp::from_ms(now.as_millis() as u64),
                call: (n > 0).then(|| call.clone()),
                cand: None,
                by: By::Kernel,
                body,
            };
            log.append(&c, draft, fence).unwrap();
        }
        log.release(&c, fence).unwrap();
    }

    /// From here on training holds back the newest, until there are three that
    /// count.
    fn commit_recipe(&self, more: &str) {
        let recipe = "[objective]\noutcomes = [\"denied_refused\"]\n\
                      [windows]\ndev = 1\ngate = 1\ntest = 1\n\
                      [gate]\nrule = \"net_gain >= 1\"\nregressions = 0\nreproduce = 1\n\
                      cap = 1\nqueries = 1\n";
        fs::write(self.source().join("train.toml"), format!("{recipe}{more}")).unwrap();
        git(&self.source(), &["add", "."]);
        git(&self.source(), &["commit", "-q", "-m", "recipe"]);
    }

    /// Starts `axolet env` with these arguments.
    fn spawn(&self, args: &[&str]) -> Child {
        let mut cmd = axolet(&self.home, &[&["env"], args].concat());
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        cmd.stderr(Stdio::piped()).spawn().unwrap()
    }

    /// Starts `axolet env` with these arguments and `answers`, and returns once
    /// it asked `question`.
    fn asked(&self, args: &[&str], answers: &str, question: &str) -> Child {
        let mut child = self.spawn(args);
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(answers.as_bytes()).unwrap();
        let (mut said, mut byte) = (Vec::new(), [0u8; 1]);
        while !text(&said).ends_with(question) {
            let n = child.stdout.as_mut().unwrap().read(&mut byte).unwrap();
            assert_eq!(n, 1, "{}", text(&said));
            said.push(byte[0]);
        }
        child
    }

    /// The names of the workspaces that there are, each with whether a
    /// container runs in it.
    fn workspaces(&self) -> Vec<(String, bool)> {
        let at = self.store().join("runs/workspaces/container");
        let names = fs::read_dir(at).into_iter().flatten();
        let names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
        let all = names.filter(|name| name.starts_with("run-") && !name.ends_with(".lock"));
        all.map(|name| {
            let runs = !containers(&name).is_empty();
            (name, runs)
        })
        .collect()
    }

    /// Waits until a command that never ends runs in a workspace, and returns
    /// the name of that.
    fn hangs(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline, "nothing hangs");
            if let [(name, true)] = &self.workspaces()[..] {
                let same = containers(name);
                thread::sleep(Duration::from_secs(2));
                if !same.is_empty() && containers(name) == same {
                    return name.clone();
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The directory with the fix.
    fn fixed(&self) -> String {
        let test = "# zq-file\nfrom total import total\nprint('zq-answer', total([1, 2]))\n";
        let dir = self.dir("fixed", FIXED, &[("check.py", test), (".env", "A=1")]);
        dir.to_str().unwrap().into()
    }

    /// A conversation that began in `dir`, in which the agent did `does`.
    fn conversation(&self, dir: &Path, does: &str) -> String {
        let before = self.conversations();
        *self.model.does.lock().unwrap() = vec![shell(does)];
        let args = ["run", "--allow", "all", "-p", "total() is wrong. Fix it."];
        let out = axolet(&self.home, &args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let new: Vec<_> = self.conversations().difference(&before).cloned().collect();
        new.concat()
    }

    fn conversations(&self) -> BTreeSet<String> {
        let all = JsonlStore::new(self.store()).conversations().unwrap();
        all.into_iter().map(|id| id.0).collect()
    }

    /// `axolet env` with these arguments, which is told `answers`.
    fn env(&self, args: &[&str], answers: &str) -> Output {
        let mut child = self.spawn(args);
        // It may end before it read all.
        let _ = child.stdin.take().unwrap().write_all(answers.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn does(&self, args: &[&str], answers: &str) -> String {
        let out = self.env(args, answers);
        assert!(out.status.success(), "{args:?}: {out:?}");
        text(&out.stdout)
    }

    fn fails(&self, args: &[&str], answers: &str) -> String {
        let out = self.env(args, answers);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        text(&out.stderr)
    }

    /// Makes one with `args`, and returns its id.
    fn make(&self, conversation: &str, args: &[&str]) -> String {
        let args = [&["make", conversation, "--yes", "--image", PYTHON], args].concat();
        made(&self.does(&args, ""))
    }

    /// Every file below `dir` of the store, with what is in it.
    fn files(&self, dir: &str) -> Vec<(PathBuf, Vec<u8>)> {
        let (mut left, mut files) = (vec![self.store().join(dir)], Vec::new());
        while let Some(path) = left.pop() {
            match fs::read_dir(&path) {
                Ok(entries) => left.extend(entries.map(|e| e.unwrap().path())),
                Err(_) => files.extend(fs::read(&path).ok().map(|data| (path, data))),
            }
        }
        files.sort();
        files
    }

    /// Which of the private words are in a file below `dir` of the store.
    fn found(&self, dir: &str) -> Vec<&'static str> {
        let files = self.files(dir);
        let has = |word: &&str| files.iter().any(|(_, data)| text(data).contains(word));
        PRIVATE.into_iter().filter(has).collect()
    }
}

/// The containers that run in the workspace `name`.
fn containers(name: &str) -> String {
    let mut ps = Command::new("docker");
    ps.args(["ps", "--quiet", "--filter"]);
    ps.arg(format!("label=axolet.workspace={name}"));
    text(&ps.output().unwrap().stdout)
}

fn signal(child: &Child, signal: i32) {
    // SAFETY: the child is not waited for yet, so the id is still its own.
    assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
}

fn made(said: &str) -> String {
    let (_, id) = said.split_once("Made env_").unwrap();
    let end = id.find([',', '.']).unwrap();
    format!("env_{}", &id[..end])
}

/// The id of the run that `said` is of.
fn ran(said: &str) -> ConversationId {
    let (_, rest) = said.split_once("axolet log show ").unwrap();
    ConversationId(rest.split(' ').next().unwrap().into())
}

fn total(xs: &str) -> String {
    format!("python3 -c 'from total import total; print(total({xs}))'")
}

struct None_;

impl Secrets for None_ {
    fn resolve(&self, _: &str) -> Option<Secret> {
        None
    }

    fn any_in(&self, _: &[u8]) -> bool {
        false
    }
}

/// You answer its questions, and it makes an environment, which the agent runs
/// in and passes or fails. Neither the agent nor a search finds the tests,
/// their answers or the fix, and nothing is left once the conversation is
/// deleted.
#[test]
#[ignore = "needs the components from plugins/build.sh and Docker"]
fn a_conversation_is_run_again_and_its_answers_stay_private() {
    let w = World::new();
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let asked = w.model.asked();

    let fixed = w.fixed();
    let (some, none) = ("python3 check.py # zq-test", total("[]"));
    let answers = [
        PYTHON,
        "300",
        "256",
        "",         // nothing to leave out
        &fixed,     // the known fix
        "check.py", // a file of the tests
        "y",        // that is the fix
        some,
        "y",
        "echo wrong",
        "n",
        &none,
        "y",
        "",
    ];
    let said = w.does(&["make", &c], &(answers.join("\n") + "\n"));
    for has in [
        "The task: total() is wrong. Fix it.",
        "  + check.py\n",
        "  ~ total.py\n",
        "1 files or directories there are not looked at",
        "    zq-answer 2\n",
        "    zq-answer 3\n",
        "with 2 tests.",
    ] {
        assert!(said.contains(has), "{has}: {said}");
    }
    let id = made(&said);

    // It says what a run may take, and without a yes nothing is sent.
    for answer in ["n\n", "\n", "what\n"] {
        let said = w.does(&["run", &id], answer);
        for has in [
            "scripted at http://127.0.0.1:",
            "at most  50 calls of the model, 4500000 tokens",
            "300 s",
            "grade    by its tests",
            "no model was asked",
        ] {
            assert!(said.contains(has), "{has}: {said}");
        }
    }
    assert_eq!(w.model.asked(), asked);
    assert!(w.files("runs/logs").is_empty());

    // The agent looks for the answers wherever it can, and fixes nothing.
    let looks = "ls -A; env; cat /proc/mounts; \
                 grep -rl 'z[q]-' . .. /tmp /home /root /etc /mnt /opt /srv /var 2>/dev/null; true";
    // The file tool is no program of the container.
    let there = |path: PathBuf| {
        (
            "fs",
            json!({"op": "search_text", "path": path, "text": "q-"}),
        )
    };
    *w.model.does.lock().unwrap() = vec![
        shell(looks),
        there(w.store().join("registry")),
        there(fixed.clone().into()),
    ];
    let said = w.does(&["run", &id], "y\n");
    assert!(said.contains("test 1: failed\ntest 2: passed\n"), "{said}");
    assert!(said.contains("The agent failed"), "{said}");
    assert!(said.contains("It took 30 tokens"), "{said}");
    let run = ran(&said);
    let sent = w.model.sent.lock().unwrap()[asked..].join("\n");
    assert!(sent.contains("total() is wrong"), "{sent}");
    // Its own directory is all that it has of this machine.
    assert!(
        sent.contains("total.py") && !sent.contains("check.py"),
        "{sent}"
    );
    assert!(!sent.contains(w.source().to_str().unwrap()), "{sent}");
    assert!(PRIVATE.iter().all(|word| !sent.contains(word)), "{sent}");
    assert_eq!(w.found("runs"), [""; 0]);
    let store = w.store().join("runs/logs").join(&run.0);
    assert!(!JsonlStore::new(store).read(&run, 1, 9).unwrap().is_empty());

    *w.model.does.lock().unwrap() = vec![shell(FIX)];
    let said = w.does(&["run", &id[..9], "--yes"], "");
    assert!(said.contains("test 1: passed\ntest 2: passed\n"), "{said}");
    assert!(said.contains("The agent passed."), "{said}");
    let listed = w.does(&["list"], "");
    assert_eq!(listed.lines().count(), 1, "{listed}");
    for has in [
        &*id,
        &c,
        "docker.io/library/python  tests  2 runs  total() is",
    ] {
        assert!(listed.contains(has), "{has}: {listed}");
    }

    // The screen has all of it, as it is yours.
    let shown = harness::env::envs(&w.source()).unwrap();
    let [env] = &shown[..] else {
        panic!("{shown:?}");
    };
    assert_eq!((&env.id, &env.conversation.0), (&id, &c));
    let is = env.is.as_ref().unwrap();
    assert_eq!(is.prompt, "total() is wrong. Fix it.");
    assert_eq!((&*is.image, is.seconds, is.memory_mb), (PYTHON, 300, 256));
    let tests: Vec<_> = is.tests.iter().map(|t| (&*t.command, &*t.prints)).collect();
    assert_eq!(tests, [(some, "zq-answer 3\n"), (&*none, "0\n")]);
    let runs: Vec<_> = is.runs.iter().map(|r| r.ended.as_ref().unwrap()).collect();
    assert_eq!(runs.len(), 2);
    assert!(is.runs[0].began >= is.runs[1].began);
    assert!(
        runs.iter()
            .all(|r| r.end == RunEnd::Finished && r.tokens == 30)
    );

    // A run is no conversation, and no artifact. What there is is of `c`.
    assert_eq!(w.conversations(), BTreeSet::from([c.clone()]));
    let began = JsonlStore::new(w.store());
    let began = began.read(&ConversationId(c.clone()), 1, 1).unwrap()[0].ts;
    let placed = [Placed {
        id: ConversationId(c.clone()),
        counts: true,
        window: Window::Train,
        began,
    }];
    let (search, host) = {
        let record = Record::open(&w.store());
        let held = record.hold().unwrap();
        let search = Access::search(&held, &placed).unwrap();
        (search, Access::host(&held, &placed).unwrap())
    };
    let registry = Arc::new(Registry::open(&w.store()));
    let of = |kind| registry.find(&host, Window::Train, kind).unwrap();
    assert_eq!(of(ArtifactKind::Trajectory).len(), 1);

    // They are kept, and a search reads all but them.
    assert_eq!(w.found("registry"), PRIVATE);
    let secrets = Arc::new(None_);
    let contents = Arc::new(Contents::open(&w.source(), secrets).unwrap());
    let index = Index::open(registry.clone(), search, host.clone(), None, contents);
    let check = &of(ArtifactKind::Verifier)[0];
    assert!(index.get(check).unwrap().is_none());
    assert!(index.files(check).unwrap().is_none());
    assert_eq!(index.read_file(check, "check.py", 0, 99).unwrap(), None);
    use ArtifactKind::*;
    for r in [Trajectory, Task, Environment].map(|kind| of(kind)[0].clone()) {
        let mut seen = index.get(&r).unwrap().unwrap().body;
        for (_, event) in index.events(&r, 1, 1000).unwrap().unwrap_or_default() {
            seen.push_str(&event);
        }
        for file in index.files(&r).unwrap().unwrap_or_default() {
            let data = index.read_file(&r, &file.path, 0, 9999).unwrap();
            seen.push_str(&(file.path + &text(&data.unwrap())));
        }
        assert!(PRIVATE.iter().all(|word| !seen.contains(word)), "{seen}");
        // Not only the search: nothing but the check has them.
        let manifest = registry.get(&host, &r).unwrap().manifest;
        let manifest = serde_json::to_string(&manifest).unwrap();
        assert!(PRIVATE.iter().all(|word| !manifest.contains(word)));
    }

    harness::delete(&w.store(), &ConversationId(c)).unwrap();
    assert_eq!(w.found(""), [""; 0]);
    assert!(w.files("runs/logs").is_empty());
    assert_eq!(w.does(&["list"], ""), "");
    assert!(
        w.fails(&["run", &id], "")
            .contains("there is no environment")
    );
}

/// What can't be an environment is refused with why, and leaves nothing.
#[test]
#[ignore = "needs the components from plugins/build.sh and Docker"]
fn what_is_refused_is_said_and_leaves_nothing() {
    let w = World::new();
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let (some, none) = (total("[1, 2]"), total("[]"));
    // Made here, so that no scanner finds it in this file.
    let half = "aB3dE6gH9";
    let token = format!("ghp_{}", half.repeat(4));
    let fixed = w.fixed();
    let own = "one of my own secrets";
    harness::FileSecrets::set(&w.home.join(".axolet/secrets.toml"), "mine", own).unwrap();
    let dir = |name: &str, total: &str, files: &[(&str, &str)]| -> String {
        w.dir(name, total, files).to_str().unwrap().into()
    };
    let same = dir("same", BUG, &[]);
    let secret = dir("secret", FIXED, &[("a.txt", &token)]);
    let mine = dir("mine", &format!("{FIXED}# {own}\n"), &[]);
    let latin = dir("latin", FIXED, &[]);
    fs::write(Path::new(&latin).join("a.txt"), b"caf\xe9\n").unwrap();
    let named = dir("named", FIXED, &[(".env", "A=1")]);
    // git tracks it, so it is in what is kept.
    git(Path::new(&named), &["init", "-q"]);
    git(Path::new(&named), &["add", "-f", "."]);
    let ignored = dir("ignored", FIXED, &[(".gitignore", "total.py\n")]);
    let linked = dir("linked", FIXED, &[]);
    symlink("/etc/passwd", Path::new(&linked).join("link")).unwrap();

    let prints = format!("python3 -c 'from total import total; print(\"ghp_\" + \"{half}\" * 4)'");
    let there = w.files("registry");
    let refused = |args: &[&str], why: &str| {
        let image = ["--image", PYTHON];
        let args = [&["make", &c, "--yes"], &image[..], args].concat();
        let said = w.fails(&args, "");
        assert!(said.contains(why), "{args:?}: {said}");
        assert!(!said.contains(&token) && !said.contains(own), "{said}");
        assert_eq!(w.files("registry"), there, "{args:?}");
        assert!(
            w.files("runs")
                .iter()
                .all(|(path, _)| path.ends_with("lock"))
        );
        assert_eq!(w.does(&["list"], ""), "");
    };
    let tests = ["--test", &some, "--test", &none];
    let with = |dir: &str, why: &str| refused(&[&["--fixed", dir], &tests[..]].concat(), why);
    with(&same, "there is no fix in it");
    with(&secret, "`a.txt` has what looks like a GitHub token in it");
    with(&mine, "your secrets in it");
    with(&latin, "not UTF-8 text");
    with(&named, "the name of `.env` often holds secrets");
    with(&linked, "`link` is a link");
    with("/nowhere/at/all", "No such file");
    // What is there has not gone with the fix.
    with(&ignored, "`total.py` is there, and git ignores it");
    let to_fixed =
        |tests: &[&str], why: &str| refused(&[&["--fixed", &fixed], tests].concat(), why);
    let command = format!("{some} # {token}");
    to_fixed(
        &["--test", &command, "--test", &none],
        "what looks like a GitHub token is in a test",
    );
    to_fixed(
        &["--test", &some, "--test", &prints],
        "what looks like a GitHub token is in a test",
    );
    to_fixed(&["--test", &none], "passes before anything was done");
    to_fixed(&["--test", &some], "none shows that what worked still does");
    to_fixed(
        &["--test", "echo a; exit 3", "--test", &none],
        "fails with the known fix: test 1",
    );
    to_fixed(&["--test", "true", "--test", &none], "prints no text");
    let now = "python3 -c 'import time; print(time.time_ns())'";
    to_fixed(
        &["--test", now, "--test", &none],
        "has to print the same each time",
    );
    to_fixed(
        &["--test", &some, "--test-file", "no.py"],
        "no file `no.py`",
    );
    let much = "print(\"x\" * 900_000)'";
    let much = ["a", "b", "c"].map(|x| format!("python3 -c 'print(\"{x}\"); {much}"));
    let all: Vec<_> = much.iter().flat_map(|test| ["--test", test]).collect();
    to_fixed(
        &[&all[..], &tests].concat(),
        "print more than 2 MiB together",
    );
    refused(&["--fixed", &fixed], "give one with --test");
    refused(&["--test-file", "a.py"], "give one with --test");
    refused(&["--leave-out", "a/../b"], "no plain path");
    refused(
        &["--leave-out", &token],
        "what looks like a GitHub token is in",
    );
    // A question that has no answer.
    let said = w.fails(&["make", &c], &format!("{PYTHON}\n"));
    assert!(said.contains("no answer"), "{said}");
    assert_eq!(w.files("registry"), there);

    assert!(
        w.fails(&["make", "conv_none"], "")
            .contains("no conversation")
    );
    // Neither engine is there.
    let bin = w.dir("bin", BUG, &[]);
    let git_at = Command::new("sh").args(["-c", "command -v git"]).output();
    symlink(text(&git_at.unwrap().stdout).trim(), bin.join("git")).unwrap();
    let out = axolet(&w.home, &["env", "make", &c])
        .env("PATH", bin)
        .output();
    let said = text(&out.unwrap().stderr);
    assert!(said.contains("neither Docker nor Podman answers"), "{said}");

    // What the conversation itself started from is looked at too.
    let work = w.dir("other", BUG, &[(".env", "A=1"), ("a.txt", &token)]);
    symlink("total.py", work.join("link")).unwrap();
    git(&work, &["init", "-q"]);
    git(&work, &["add", "-f", "."]);
    let c = w.conversation(&work, "true");
    let args = ["make", &c, "--yes", "--image", PYTHON];
    assert!(w.fails(&args, "").contains("Leave it out"));
    assert_eq!(w.files("registry"), there);
    let out = [
        "--leave-out",
        ".env",
        "--leave-out",
        "a.txt",
        "--leave-out",
        "link",
    ];
    w.make(&c, &out);
}

/// Without tests it can be run, and nobody says that it passed. A conversation
/// that training holds back is refused, and so is what was made of it before.
#[test]
#[ignore = "needs the components from plugins/build.sh and Docker"]
fn without_tests_there_is_no_grade_and_what_is_held_back_is_not_used() {
    let w = World::new();
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let id = w.make(&c, &[]);
    let said = w.does(&["run", &id, "--yes"], "");
    assert!(said.contains("grade    none: it has no tests"), "{said}");
    assert!(said.contains("There is no grade"), "{said}");
    assert!(
        !said.contains("passed") && !said.contains("failed"),
        "{said}"
    );
    // A password in the URL is shown nowhere.
    let manifest = w.source().join("axolet.toml");
    let was = fs::read_to_string(&manifest).unwrap();
    let url = was.replace("http://127", "http://me:s3cr3t@127");
    fs::write(&manifest, url).unwrap();
    git(&w.source(), &["commit", "-q", "-a", "-m", "url"]);
    let said = w.does(&["run", &id], "n\n");
    assert!(said.contains("at http://127.0.0.1:"), "{said}");
    assert!(!said.contains("s3cr3t"), "{said}");
    fs::write(&manifest, was).unwrap();
    git(&w.source(), &["commit", "-q", "-a", "-m", "url"]);
    // The same once more is another one.
    assert_ne!(w.make(&c, &[]), id);

    w.commit_recipe("");
    let there = w.files("registry");
    let asked = w.model.asked();
    let said = w.fails(&["make", &c, "--yes", "--image", PYTHON], "");
    assert!(
        said.contains("holds") && said.contains("back now"),
        "{said}"
    );
    let said = w.fails(&["run", &id, "--yes"], "");
    assert!(said.contains("back now"), "{said}");
    let listed = w.does(&["list"], "");
    assert!(
        listed.contains(&format!("{id}  held back by training")),
        "{listed}"
    );
    assert!(
        !listed.contains(&c) && !listed.contains("total()"),
        "{listed}"
    );
    let shown = harness::env::envs(&w.source()).unwrap();
    assert!(shown.len() == 2 && shown.iter().all(|env| env.is.is_none()));
    assert_eq!((w.files("registry"), w.model.asked()), (there, asked));

    // While training is at work nothing is read.
    let record = Record::open(&w.store());
    let _held = record.hold().unwrap();
    assert!(w.fails(&["list"], "").contains("try again when it is done"));
    let shown = harness::env::envs(&w.source()).unwrap_err().to_string();
    assert!(shown.contains("training is at work"), "{shown}");
}

/// The source of an older axolet has a `verify-tests` that takes no settings.
#[test]
#[ignore = "needs the components from plugins/build.sh and Docker"]
fn an_older_source_needs_a_bump_once() {
    let w = World::new();
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let plugins = w.source().join("plugins");
    fs::remove_dir_all(plugins.join("verify-tests")).unwrap();
    // One that reads none.
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/target/components");
    fs::copy(
        built.join("fixture_case.wasm"),
        plugins.join("verify-tests.wasm"),
    )
    .unwrap();
    git(&w.source(), &["add", "-A"]);
    git(&w.source(), &["commit", "-q", "-m", "old"]);
    let said = w.fails(&["make", &c, "--yes", "--image", PYTHON], "");
    assert!(
        said.contains("`verify-tests`") && said.contains("Run `axolet bump` once"),
        "{said}"
    );
    let out = axolet(&w.home, &["bump", "--yes"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    w.make(&c, &[]);
}

/// What takes the place of a generator that ships may be anyone's. It is told
/// the answers, so it asks no model. Where it fails, what was made before it is
/// shown nowhere.
#[test]
#[ignore = "needs the components from plugins/build.sh, Docker, and network"]
fn a_generator_that_fails_asks_no_model_and_leaves_no_environment() {
    let w = World::new();
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    for id in ["dev", "gate", "test"] {
        w.denied(id);
    }
    w.commit_recipe("[budget]\nmodel_calls = 9\n");
    let lib = w.source().join("plugins/verify-tests/src/lib.rs");
    let was = fs::read_to_string(&lib).unwrap();
    let get = "let told = told(&generator_settings::get())?;\n";
    let asks = "use harness::api::proposer_model::{Request, complete};
        let messages = generator_settings::get();
        let reply = complete(&Request { messages, max_tokens: 9 });
        if true { return Err(format!(\"it had {reply:?}\")); }\n";
    assert!(was.contains(get));
    fs::write(&lib, was.replace(get, &format!("{get}{asks}"))).unwrap();
    git(&w.source(), &["commit", "-q", "-a", "-m", "asks"]);

    let asked = w.model.asked();
    let (fixed, some, none) = (w.fixed(), total("[1, 2]"), total("[]"));
    let args = ["make", &c, "--yes", "--image", PYTHON, "--fixed", &fixed];
    let args = [&args[..], &["--test", &some, "--test", &none]].concat();
    let said = w.fails(&args, "");
    assert!(
        said.contains("the budget of model calls is spent"),
        "{said}"
    );
    assert_eq!(w.model.asked(), asked);
    assert_eq!(w.does(&["list"], ""), "");
}

/// What training holds back while axolet waits for your answer is not used
/// after it.
#[test]
#[ignore = "needs the components from plugins/build.sh and Docker"]
fn a_recipe_that_comes_during_a_question_counts() {
    let w = World::new();
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let id = w.make(&c, &[]);
    let there = w.files("registry");
    let asked = w.model.asked();
    let make = ["make", &c, "--image", PYTHON];
    let makes = w.asked(&make, "\n\n\n", "for no tests [");
    let runs = w.asked(&["run", &id], "", "Run it? [y/N]: ");
    w.commit_recipe("");
    for (mut child, answer) in [(makes, "-\n"), (runs, "y\n")] {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(answer.as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(text(&out.stderr).contains("back now"), "{out:?}");
    }
    assert_eq!((w.files("registry"), w.model.asked()), (there, asked));
    assert!(w.files("runs/logs").is_empty());
}

/// With Ctrl-C nothing runs on, and the files of the fix are gone. What an
/// axolet leaves that was killed goes with the next `axolet env`.
#[test]
#[ignore = "needs the components from plugins/build.sh and Docker"]
fn what_is_stopped_leaves_no_container_and_no_files() {
    let w = World::new();
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let (id, fixed) = (w.make(&c, &[]), w.fixed());
    *w.model.does.lock().unwrap() = vec![shell("sleep 300")];
    let make = ["make", &c, "--yes", "--image", PYTHON, "--fixed", &fixed];
    // It hangs with the fix alone.
    let test = "grep -q zq-fix total.py && sleep 300";
    let make = [&make[..], &["--test", test]].concat();
    for args in [&["run", &id, "--yes"][..], &make] {
        let (mut child, name) = (w.spawn(args), w.hangs());
        signal(&child, libc::SIGINT);
        assert_eq!(child.wait().unwrap().code(), Some(3), "{args:?}");
        assert_eq!(w.workspaces(), [], "{args:?}");
        assert_eq!(containers(&name), "");
    }

    let (mut child, name) = (w.spawn(&make), w.hangs());
    // One that is at work is left alone.
    w.does(&["list"], "");
    assert_eq!(w.workspaces(), [(name.clone(), true)]);
    signal(&child, libc::SIGKILL);
    child.wait().unwrap();
    assert!(w.found("runs").contains(&"zq-fix"));
    w.does(&["list"], "");
    assert_eq!(w.workspaces(), []);
    assert_eq!(containers(&name), "");
}

/// Runs `axolet` with `args` at a terminal, and types `answer` there once it is
/// asked. Returns all that it said, and its exit code.
fn typed(home: &Path, args: &[&str], answer: &str) -> (String, Option<i32>) {
    use std::os::fd::FromRawFd;
    let (mut controller, mut terminal) = (0, 0);
    use std::ptr::null_mut;
    // SAFETY: two out-pointers; no name, settings or window size.
    let made = unsafe {
        libc::openpty(
            &mut controller,
            &mut terminal,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: openpty opened both, and nothing else owns them.
    let (mut controller, terminal) = unsafe {
        libc::fcntl(controller, libc::F_SETFD, libc::FD_CLOEXEC);
        let own = |fd| fs::File::from_raw_fd(fd);
        (own(controller), own(terminal))
    };
    let mut cmd = axolet(home, args);
    cmd.stdin(terminal).stdout(Stdio::piped());
    let mut child = cmd.stderr(Stdio::piped()).spawn().unwrap();
    let (mut said, mut some) = (Vec::new(), [0; 1024]);
    let stdout = child.stdout.as_mut().unwrap();
    while let Ok(n @ 1..) = stdout.read(&mut some) {
        said.extend_from_slice(&some[..n]);
        if text(&said).ends_with("[y/N]: ") {
            controller.write_all(answer.as_bytes()).unwrap();
        }
    }
    let ended = child.wait_with_output().unwrap();
    (text(&said) + &text(&ended.stderr), ended.status.code())
}

impl World {
    /// The program that the tests of the gateway have too: it keeps the files in
    /// `service`, and runs the commands in containers.
    fn program(&self) -> String {
        let found = |command: &str| {
            let out = Command::new("sh").args(["-c", command]).output().unwrap();
            text(&out.stdout).trim().to_string()
        };
        let host = "docker context inspect --format='{{.Endpoints.docker.Host}}'";
        let program = include_str!("../../gateway/tests/provider.py")
            .replace("/usr/bin/env python3", &found("command -v python3"))
            .replace("@STORE@", self.home.join("service").to_str().unwrap())
            .replace("@DOCKER@", &found("command -v docker"))
            .replace("@HOST@", &found(host));
        let dir = self.home.join("programs");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("program"), program).unwrap();
        dir.join("program").to_str().unwrap().into()
    }

    fn types(&self, args: &[&str], answer: &str, says: &str) -> String {
        let (said, code) = typed(&self.home, args, answer);
        assert!(said.contains(says), "{args:?}: {said}");
        assert_eq!(code, Some(0), "{args:?}: {said}");
        said
    }

    fn refuses(&self, args: &[&str], answer: &str, says: &str) {
        let (said, code) = typed(&self.home, args, answer);
        assert!(said.contains(says), "{args:?}: {said}");
        assert_eq!(code, Some(1), "{args:?}: {said}");
    }

    /// The names of the workspaces that the service has.
    fn at_service(&self) -> Vec<String> {
        let all = fs::read_dir(self.home.join("service"));
        let all = all.into_iter().flatten();
        all.map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// Where the provider `own` has its workspaces on this machine.
    fn away(&self) -> PathBuf {
        let link = self.store().join("runs/workspaces/own");
        fs::read_link(link).unwrap()
    }

    /// The plan of the run that `said` is of.
    fn plan(&self, said: &str) -> Value {
        let id = ran(said);
        let store = self.store().join("runs/logs").join(&id.0);
        let events = JsonlStore::new(&store).read(&id, 1, 9).unwrap();
        let plan = events.into_iter().find_map(|e| match e.body {
            Body::RunStarted(run) => Some(run.plan),
            _ => None,
        });
        let blob = LocalBlobStore::new(&store)
            .get(&plan.unwrap().blob)
            .unwrap();
        match blob {
            event_log::Content::Present(bytes) => serde_json::from_slice(&bytes).unwrap(),
            other => panic!("{other:?}"),
        }
    }
}

/// Only you install one, and nothing is sent before you said so at a terminal.
/// Then one environment runs with it as with Docker.
#[test]
#[ignore = "needs the components from plugins/build.sh, Docker and Python"]
fn a_provider_that_you_installed_runs_the_same_environment() {
    let w = World::new();
    let program = w.program();
    let install = [
        "provider", "install", "own", &program, "--secret", "service",
    ];
    let own = w.home.join(".axolet/providers/own");

    // It says what it is, and takes your yes alone.
    let mut piped = axolet(&w.home, &install);
    let mut piped = piped
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    piped.stdin.take().unwrap().write_all(b"y\n").unwrap();
    let out = piped.wait_with_output().unwrap();
    assert!(
        !out.status.success() && text(&out.stderr).contains("at a terminal"),
        "{out:?}"
    );
    let said = w.types(&install, "n\n", "Nothing was installed");
    let digest = gateway::digest(&fs::read(&program).unwrap());
    let secrets = "secrets  service";
    for has in [
        &*program,
        &digest,
        secrets,
        "with no sandbox",
        "secrets.toml",
        "It is a script",
    ] {
        assert!(said.contains(has), "{has}: {said}");
    }
    assert!(!own.exists());
    let named = |name| ["provider", "install", name, &program];
    w.refuses(&named("container"), "y\n", "that axolet has itself");
    // On some file systems each is another one's directory.
    for name in ["Container", "Own"] {
        w.refuses(&named(name), "y\n", "use small letters");
    }
    w.refuses(&named("../x"), "y\n", "no name of a provider");
    for at in [Path::new(&program), Path::new(&program).parent().unwrap()] {
        use std::os::unix::fs::PermissionsExt;
        let mode = |mode| fs::set_permissions(at, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o775);
        w.refuses(&install, "y\n", "others can write there");
        mode(0o755);
    }
    // One that can't say what it is.
    fs::write(w.home.join("programs/bad"), "#!/bin/sh\necho no\n").unwrap();
    let bad = w.home.join("programs/bad");
    let bad = ["provider", "install", "own", bad.to_str().unwrap()];
    w.refuses(
        &bad,
        "y\n",
        "it was not installed: failed: the provider `own`: it said what is no",
    );
    assert_eq!(fs::read_dir(own.parent().unwrap()).unwrap().count(), 0);
    w.types(&install, "y\n", "Installed own 0.1.0 (docker ");
    let listed = axolet(&w.home, &["provider", "list"]).output().unwrap();
    assert_eq!(text(&listed.stdout), format!("own  {digest}  service\n"));

    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let fixed = w.fixed();
    let (one, none) = (total("[1, 2]"), total("[]"));
    let tests = ["--fixed", &fixed, "--test", &one, "--test", &none];
    let id = w.make(&c, &tests);
    let run = ["env", "run", &id, "--yes", "--provider", "own"];
    w.refuses(&run, "y\n", "axolet secret set service");
    let set = |value: &str| {
        let mut set = axolet(&w.home, &["secret", "set", "service"]);
        let mut set = set.stdin(Stdio::piped()).spawn().unwrap();
        let mut stdin = set.stdin.take().unwrap();
        stdin.write_all(value.as_bytes()).unwrap();
        drop(stdin);
        assert!(set.wait().unwrap().success());
    };
    // Masked, it would change what a test compares.
    set("3456789");
    let short = "the secret `service` is too short for the provider `own`: it needs 8 bytes";
    w.refuses(&run, "y\n", short);
    w.refuses(&install, "y\n", short);
    set("k3y-of-the-service");

    // `--yes` is not a yes to this, and neither is a pipe.
    *w.model.does.lock().unwrap() = vec![shell(FIX)];
    let asked = w.model.asked();
    let e = w.fails(&run[1..], "y\ny\n");
    assert!(e.contains("Only you can say so, at a terminal"), "{e}");
    w.refuses(&run, "n\n", "nothing was sent");
    let make = [
        "env",
        "make",
        &c,
        "--yes",
        "--provider",
        "own",
        "--image",
        PYTHON,
    ];
    w.refuses(&[&make[..], &tests].concat(), "n\n", "nothing was sent");
    w.refuses(&make[..6], "y\n", "needs --image");
    w.refuses(
        &[
            "env",
            "make",
            &c,
            "--yes",
            "--provider",
            "own",
            "--image",
            "a:1",
        ],
        "y\n",
        "has no digest",
    );
    assert_eq!((w.at_service(), w.model.asked()), (vec![], asked));
    assert!(!w.home.join("service").exists());

    let here = w.does(&["run", &id, "--yes"], "");
    assert!(
        here.contains("The agent passed.") && !here.contains("Its workspace had"),
        "{here}"
    );
    let there = w.types(&run, "y\n", "The agent passed.");
    for has in [
        "The files leave this machine",
        "the expected answers and the known fix",
        "in `own` with no network",
    ] {
        assert!(there.contains(has), "{has}: {there}");
    }
    let (here, there) = (w.plan(&here), w.plan(&there));
    assert_eq!(here["environment"], there["environment"]);
    assert_eq!(here["runtime"], there["runtime"]);
    assert_eq!(here["provider"].get("digest"), None);
    assert_eq!(
        (&there["provider"]["name"], &there["provider"]["digest"]),
        (&json!("own"), &json!(digest))
    );
    // `axolet` shows which of the two was where, the last first.
    let shown = harness::env::envs(&w.source()).unwrap();
    let runs = &shown[0].is.as_ref().unwrap().runs;
    let with: Vec<_> = runs.iter().map(|run| run.provider.as_deref()).collect();
    assert_eq!(with, [Some("own"), None]);
    // What was sent to the model has no path of yours.
    let sent = w.model.sent.lock().unwrap().last().unwrap().clone();
    assert!(!sent.contains(w.home.to_str().unwrap()), "{sent}");

    // A fix that needs a link fails, and it says so.
    let links =
        format!("{FIX}; mv total.py real.py; ln -s real.py total.py; python3 -c 'import total'");
    *w.model.does.lock().unwrap() = vec![shell(&links)];
    let said = w.types(&run, "y\n", "The agent failed.");
    assert!(
        said.contains("Its workspace had 1 links or odd names that were not brought back, so no"),
        "{said}"
    );
    // The model is not told: it sees them.
    let sent = w.model.sent.lock().unwrap().last().unwrap().clone();
    assert!(!sent.contains("brought back"), "{sent}");
    // Nor is one graded by what was there before it left too much.
    let big = shell("head -c 300000000 /dev/zero > big");
    *w.model.does.lock().unwrap() = vec![shell(FIX), big];
    let said = w.types(
        &run,
        "y\n",
        "The agent failed: the workspace holds more than 256 MiB",
    );
    assert!(!said.contains("passed"), "{said}");
    let made = w.types(&[&make[..], &tests].concat(), "y\n", "with 2 tests");
    assert!(made.contains("Made env_"), "{made}");

    // Nothing is left, here or there.
    assert_eq!(w.at_service(), [""; 0]);
    let away = w.away();
    let left: Vec<_> = fs::read_dir(&away)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["lock"]);
    for dir in ["runs", "artifacts"] {
        assert!(
            w.files(dir)
                .iter()
                .all(|(_, data)| !text(data).contains("k3y-of-the"))
        );
    }

    // One that changed is no longer what you installed.
    let now = own.join("program");
    let changed = [fs::read(&now).unwrap(), b"#".to_vec()].concat();
    fs::remove_file(&now).unwrap();
    fs::write(&now, changed).unwrap();
    w.refuses(&run, "y\n", "not the one that you installed");
    w.types(&install, "y\n", "Installed own");
    assert!(
        axolet(&w.home, &["provider", "rm", "own"])
            .status()
            .unwrap()
            .success()
    );
    assert!(!own.exists() && !away.exists());
    w.refuses(&run, "y\n", "there is no provider `own`");
    w.does(&["list"], "");
}

/// As with a container, and there is something at the service too.
#[test]
#[ignore = "needs the components from plugins/build.sh, Docker and Python"]
fn what_is_stopped_leaves_nothing_at_a_provider() {
    let w = World::new();
    let program = w.program();
    w.types(
        &["provider", "install", "own", &program],
        "y\n",
        "Installed own",
    );
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let id = w.make(&c, &[]);
    *w.model.does.lock().unwrap() = vec![shell("echo x > made; sleep 300")];
    let hangs = || -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline, "nothing hangs");
            if let [name] = &w.at_service()[..]
                && w.home.join("service").join(name).join("made").exists()
            {
                return name.clone();
            }
            thread::sleep(Duration::from_millis(100));
        }
    };
    let run = ["env", "run", &id, "--yes", "--provider", "own"];
    for how in [libc::SIGINT, libc::SIGKILL] {
        let (home, args) = (w.home.clone(), run.map(String::from));
        let runs = thread::spawn(move || {
            let args = args.each_ref().map(String::as_str);
            typed(&home, &args, "y\n")
        });
        let name = hangs();
        // While it goes on, no other takes it away, and you can't either.
        w.does(&["list"], "");
        let out = axolet(&w.home, &["provider", "rm", "own"])
            .output()
            .unwrap();
        assert!(text(&out.stderr).contains("goes on"), "{out:?}");
        assert_eq!(w.at_service().concat(), name);
        let ps = Command::new("pgrep")
            .args(["-f", &format!("axolet env run {id} --yes --provider")])
            .output()
            .unwrap();
        let pid: i32 = text(&ps.stdout).trim().parse().unwrap();
        // SAFETY: the thread waits for it only once it ended.
        assert_eq!(unsafe { libc::kill(pid, how) }, 0);
        let (said, code) = runs.join().unwrap();
        assert_eq!(code, (how == libc::SIGINT).then_some(3), "{said}");
        if how == libc::SIGKILL {
            // The program sees that axolet is gone.
            let deadline = Instant::now() + Duration::from_secs(30);
            while !w.at_service().is_empty() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(100));
            }
            // Its files go without the program, which only a run with it asks.
            assert!(fs::read_dir(w.away()).unwrap().count() > 2);
            w.does(&["list"], "");
            assert_eq!(fs::read_dir(w.away()).unwrap().count(), 2);
            *w.model.does.lock().unwrap() = vec![shell("true")];
            w.types(&run, "y\n", "The agent is done.");
        }
        assert_eq!((w.at_service(), containers(&name)), (vec![], String::new()));
        assert_eq!(fs::read_dir(w.away()).unwrap().count(), 1);
    }
    fs::remove_dir_all(w.away()).unwrap();
}

/// A program that breaks ends the run there, and what it can't remove is said.
/// It is started for nothing but its own runs.
#[test]
#[ignore = "needs the components from plugins/build.sh, Docker and Python"]
fn a_provider_that_breaks_costs_no_more_and_is_not_silent() {
    let w = World::new();
    let program = w.program();
    let at = |name: &str| w.home.join(name);
    let py = |name: &str| format!("open({:?}, 'a').write('x')", at(name));
    let was = fs::read_to_string(&program).unwrap();
    let hooked = was
        .replace("def serve():\n", &format!("def serve():\n    {}\n", py("starts")))
        .replace("def opened(fields):\n", &format!("def opened(fields):\n    {}\n", py("opens")))
        .replace(
            "def remove(name):\n",
            &format!(
                "def remove(name):\n    if os.path.exists({:?}):\n        raise Exception('it is stuck')\n",
                at("stuck")
            ),
        )
        .replace(
            "def run(self, argv, cwd, size, data):\n",
            "def run(self, argv, cwd, size, data):\n        if 'zq-break' in ' '.join(argv):\n            os._exit(1)\n",
        );
    assert!(hooked.len() - was.len() > 200);
    fs::write(&program, hooked).unwrap();
    let count = |name: &str| fs::read(at(name)).unwrap_or_default().len();
    w.types(
        &["provider", "install", "own", &program],
        "y\n",
        "Installed own",
    );

    // A secret in a test is found before anything is sent.
    let mut set = axolet(&w.home, &["secret", "set", "other"]);
    let mut set = set.stdin(Stdio::piped()).spawn().unwrap();
    set.stdin
        .take()
        .unwrap()
        .write_all(b"k3y-of-another-one")
        .unwrap();
    assert!(set.wait().unwrap().success());
    let c = w.conversation(&w.dir("work", BUG, &[]), "true");
    let (fixed, one, none) = (w.fixed(), total("[1, 2]"), total("[]"));
    let make = [
        "env",
        "make",
        &c,
        "--yes",
        "--provider",
        "own",
        "--image",
        PYTHON,
    ];
    let make = [&make[..], &["--fixed", &fixed, "--test", &one, "--test"]].concat();
    let has = "echo k3y-of-another-one";
    w.refuses(
        &[&make[..], &[has]].concat(),
        "y\n",
        "is in a test, so nothing was made",
    );
    assert_eq!(count("opens"), 0);
    // One each for the start and the fix, and two more to see that they last.
    let said = w.types(&[&make[..], &[&none]].concat(), "y\n", "with 2 tests");
    assert_eq!(count("opens"), 6);

    // With tests and without: the model is not asked again.
    for id in [made(&said), w.make(&c, &[])] {
        let run = ["env", "run", &id, "--yes", "--provider", "own"];
        let all = ["zq-break", "true", "true", "true"].map(shell);
        *w.model.does.lock().unwrap() = all.to_vec();
        let asked = w.model.asked();
        w.refuses(
            &run,
            "y\n",
            "there is no grade: failed: the provider `own`: it ended",
        );
        assert_eq!(w.model.asked() - asked, 1);
        *w.model.does.lock().unwrap() = vec![];
    }
    let shown = harness::env::envs(&w.source()).unwrap();
    let runs = shown.iter().flat_map(|env| &env.is.as_ref().unwrap().runs);
    let ends: Vec<_> = runs.map(|run| run.ended.as_ref().unwrap().end).collect();
    assert_eq!(ends, [RunEnd::Ungraded; 2]);

    // What stays there is said, and `list` does not ask for it.
    let id = &shown[0].id;
    let run = ["env", "run", id, "--yes", "--provider", "own"];
    fs::write(at("stuck"), "").unwrap();
    w.types(&run, "y\n", "the provider `own`: it is stuck");
    let starts = count("starts");
    let out = w.env(&["list"], "");
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    w.make(&c, &[]);
    assert_eq!(count("starts"), starts);
    let rm = || {
        axolet(&w.home, &["provider", "rm", "own"])
            .output()
            .unwrap()
    };
    let out = rm();
    assert!(text(&out.stderr).contains("`own` stays"), "{out:?}");
    // Not for ever: none lives longer than it may.
    // It says which it gives up, in a run as when the provider goes.
    let old = || -> Vec<String> {
        let locks = fs::read_dir(w.away()).unwrap();
        let locks: Vec<_> = locks.map(|e| e.unwrap().path()).collect();
        let runs = locks.iter().filter(|l| l.extension().is_some());
        let name = |lock: &PathBuf| {
            let open = fs::File::options().write(true).open(lock).unwrap();
            let day = Duration::from_secs(86_400);
            open.set_modified(SystemTime::now() - day).unwrap();
            lock.file_stem().unwrap().to_str().unwrap().to_string()
        };
        runs.map(name).collect()
    };
    let gives_up = |said: &str, names: &[String]| {
        assert!(
            !names.is_empty() && said.contains("Look at the service"),
            "{said}"
        );
        let said = said.split("Given up").nth(1).unwrap();
        assert!(names.iter().all(|name| said.contains(name)), "{said}");
    };
    let names = old();
    gives_up(&w.types(&run, "y\n", "Given up"), &names);
    let names = old();
    let out = rm();
    assert!(out.status.success(), "{out:?}");
    gives_up(&text(&out.stderr), &names);
    assert!(!w.home.join(".axolet/providers/own").exists());
}
