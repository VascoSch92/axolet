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
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use event_log::{JsonlStore, LogStore};
use gateway::{Secret, Secrets};
use harness::{Contents, Index};
use host::Reading;
use kernel::Window;
use serde_json::{Value, json};
use train::{Access, Placed, Record, Registry};
use types::{ArtifactKind, ConversationId};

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
        fs::write(&manifest, was.replace("# stream = false", "stream = false")).unwrap();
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

    /// The directory with the fix.
    fn fixed(&self) -> String {
        let test = "# zq-file\nfrom total import total\nprint('zq-answer', total([1, 2]))\n";
        let dir = self.dir("fixed", FIXED, &[("check.py", test)]);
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
        let mut cmd = axolet(&self.home, &[&["env"], args].concat());
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = cmd.stderr(Stdio::piped()).spawn().unwrap();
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
    // The same once more is another one.
    assert_ne!(w.make(&c, &[]), id);

    let recipe = r#"
[objective]
outcomes = ["denied_refused"]
[windows]
dev = 1
gate = 1
test = 1
[gate]
rule = "net_gain >= 1"
regressions = 0
reproduce = 1
cap = 1
queries = 1
"#;
    fs::write(w.source().join("train.toml"), recipe).unwrap();
    git(&w.source(), &["add", "."]);
    git(&w.source(), &["commit", "-q", "-m", "recipe"]);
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
    assert_eq!((w.files("registry"), w.model.asked()), (there, asked));

    // While training is at work nothing is read.
    let record = Record::open(&w.store());
    let _held = record.hold().unwrap();
    assert!(w.fails(&["list"], "").contains("try again when it is done"));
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
    let out = axolet(&w.home, &["bump"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    w.make(&c, &[]);
}
