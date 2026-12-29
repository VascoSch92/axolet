//! The gate window of a recipe that asks for fresh runs: of which
//! conversations cases are made, when the window opens and when it closes.
//! `fixture-case` makes them, and the first message of a conversation says
//! what goes wrong. The provider plays back answers, and no program runs.
//!
//! Then a candidate that the gate compares with `main` on such a window. The
//! model is a server here, which knows the candidate by its tools.

#![cfg(unix)]

use std::cell::RefCell;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use event_log::{
    BlobStore, EventDraft, GATE, JsonlStore, LocalBlobStore, LogStore, REGISTRY, line_digest,
};
use gateway::{Secret, Secrets};
use harness::{Error, MAKING, Trained, gate_cases};
use kernel::{DENIED_BY_YOU, Window};
use serde_json::{Value, json};
use train::{Evidence, Recipe, Record};
use types::{
    Body, By, CallDeclared, CallId, CallState, CallStateChange, CandId, Claims, Commit,
    ConversationId, ConversationStarted, Decision, GateCases, GateClosed, GateClosing, GateLeftOut,
    GateOpened, InputBody, NoCase, Risk, Snapshot, Timestamp,
};
use versions::Versions;

const FRESH: Evidence = Evidence {
    replay: false,
    fresh: true,
};

struct NoKey;

impl Secrets for NoKey {
    fn resolve(&self, _: &str) -> Option<Secret> {
        None
    }

    fn any_in(&self, _: &[u8]) -> bool {
        false
    }
}

fn git(source: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c"])
        .arg("commit.gpgsign=false")
        .args(args)
        // The recipe is older than each conversation, whenever this runs.
        .env("GIT_COMMITTER_DATE", "1970-01-01T00:00:01Z")
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

/// A model that says `ok`: its port, and how often it was asked.
fn model() -> (u16, Arc<AtomicU32>) {
    let asked = Arc::new(AtomicU32::new(0));
    let count = asked.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
            let mut body = vec![0; len.unwrap().trim().parse().unwrap()];
            stream.read_exact(&mut body).unwrap();
            count.fetch_add(1, SeqCst);
            let reply = json!({
                "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1},
            });
            let (reply, head) = (reply.to_string(), "HTTP/1.1 200 OK\r\nconnection: close");
            let len = reply.len();
            write!(stream, "{head}\r\ncontent-length: {len}\r\n\r\n{reply}").unwrap();
        }
    });
    (port, asked)
}

/// An agent whose recipe has a gate window of two and a test window of one,
/// and the store of its conversations.
struct World {
    _tmp: tempfile::TempDir,
    source: PathBuf,
    store: PathBuf,
    /// What the owner was told.
    told: RefCell<Vec<String>>,
}

impl World {
    /// Its generators may ask the model at `port` so many times for each call.
    fn new((port, calls): (u16, u32)) -> World {
        let tmp = tempfile::tempdir().unwrap();
        let (source, store) = (tmp.path().join("source"), tmp.path().join("store"));
        fs::create_dir_all(source.join("plugins")).unwrap();
        let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/target/components");
        for name in [
            "context-basic",
            "policy-base",
            "model-http",
            "tool-fs",
            "tool-shell",
            "resolve-first",
            "grade-tests",
            "task-original",
            "env-snapshot",
            "fixture-case",
            "fixture-first",
        ] {
            let from = built.join(format!("{}.wasm", name.replace('-', "_")));
            fs::copy(from, source.join(format!("plugins/{name}.wasm")))
                .expect("run plugins/build.sh first");
        }
        let manifest = format!(
            "store = \"../store\"\n[plugins]\nmessages = \"context-basic\"\n\
             policies = [\"policy-base\"]\ntools = []\nmodels = [\"model-http\"]\n\
             [model]\nadapter = \"model-http\"\nname = \"scripted\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\nmax_tokens = 256\n\
             context_tokens = 32000\n[budget]\nmodel_calls = 9\n"
        );
        let answers = answers();
        let recipe = format!(
            "[objective]\noutcomes = [\"denied_refused\"]\n[windows]\ndev = 1\ngate = 2\ntest = 1\n\
             [gate]\nrule = \"net_gain >= 1\"\nregressions = 0\nreproduce = 1\ncap = 1\nqueries = 1\n\
             [plugins]\nattributor = \"plugins/none\"\nsearch = \"plugins/none\"\n\
             resolver = \"plugins/resolve-first\"\ntask_verifier = \"plugins/grade-tests\"\n\
             generators = [\"plugins/task-original\", \"plugins/fixture-case\"]\n\
             [settings.task-original]\nneeds = []\n[budget]\nmodel_calls = {calls}\n\
             [fresh]\nprovider = \"fixture\"\n[fresh.runtimes]\n\
             \"fixture:answers.json@{}\" = [\"scripted\"]\n",
            line_digest(answers.as_bytes()).0
        );
        fs::write(source.join("answers.json"), answers).unwrap();
        fs::write(source.join("axolet.toml"), manifest).unwrap();
        fs::write(source.join("train.toml"), recipe).unwrap();
        git(&source, &["init", "-q", "-b", "main"]);
        git(&source, &["add", "."]);
        git(&source, &["commit", "-q", "-m", "version"]);
        World {
            _tmp: tmp,
            source,
            store,
            told: RefCell::default(),
        }
    }

    /// Commits `new` for `old` in a file of the source.
    fn change(&self, file: &str, old: &str, new: &str) {
        let path = self.source.join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(old), "{text}");
        fs::write(path, text.replace(old, new)).unwrap();
        git(&self.source, &["commit", "-qam", "changed"]);
    }

    /// The commit of the files that a conversation started from: `n.txt`, and
    /// `notes.txt` with the word `sealed`.
    fn snapshot(&self) -> Commit {
        let files = self.store.join("files");
        fs::create_dir_all(&files).unwrap();
        fs::write(files.join("n.txt"), "0\n").unwrap();
        fs::write(files.join("notes.txt"), "sealed").unwrap();
        git(&files, &["init", "-q"]);
        git(&files, &["add", "."]);
        git(&files, &["commit", "-q", "-m", "x"]);
        let to = self.store.join("snapshots.git");
        let to = to.to_str().unwrap();
        git(&files, &["clone", "-q", "--bare", ".", to]);
        Commit(git(&files, &["rev-parse", "HEAD"]))
    }

    /// Redacts `text` in a conversation.
    fn redact(&self, c: &str, text: &str) {
        let (id, log) = (ConversationId(c.into()), JsonlStore::new(&self.store));
        let blob = line_digest(text.as_bytes());
        let fence = log.acquire(&id).unwrap();
        LocalBlobStore::new(&self.store)
            .redact(&log, &id, fence, Timestamp::from_ms(200), &blob, "test")
            .unwrap();
        log.release(&id, fence).unwrap();
    }

    /// The conversation `c<n>`, the `n`th, that begins with `text`. If you
    /// `denied` a call in it, it has an outcome. With `snapshot` as its text
    /// its files are known.
    fn conversation(&self, n: u64, text: &str, denied: bool) {
        let (id, log) = (
            ConversationId(format!("c{n}")),
            JsonlStore::new(&self.store),
        );
        let blobs = LocalBlobStore::new(&self.store);
        let blob = |text: &str| blobs.put(&blobs.hold().unwrap(), text.as_bytes()).unwrap();
        let started = ConversationStarted {
            workspace: "/w".into(),
            snapshot: (text == "snapshot").then(|| Snapshot {
                commit: Some(self.snapshot()),
                ..Snapshot::default()
            }),
        };
        let mut all = vec![
            (None, Body::ConversationStarted(started)),
            (
                None,
                Body::InputUser(InputBody {
                    message: blob(text),
                }),
            ),
        ];
        if denied {
            let state = |state, verdict, why: Option<&str>| {
                let change = CallStateChange {
                    state,
                    verdict,
                    reason: why.map(Into::into),
                    deadline: (state == CallState::Asking).then(|| Timestamp::from_ms(9)),
                };
                (Some("1.1.1"), Body::CallState(change))
            };
            let declared = CallDeclared {
                tool: "shell".into(),
                claims: Claims {
                    reads: vec![],
                    writes: vec![],
                    risk: Risk::ReadOnly,
                },
                args: blob("{}"),
            };
            all.extend([
                (Some("1.1.1"), Body::CallDeclared(declared)),
                state(CallState::Deciding, None, None),
                state(CallState::Asking, Some(Decision::Ask), None),
                state(CallState::Refused, None, Some(DENIED_BY_YOU)),
            ]);
        }
        let fence = log.acquire(&id).unwrap();
        for (call, body) in all {
            let draft = EventDraft {
                ts: Timestamp::from_ms(1_800_000_000_000 + n),
                call: call.map(|c| CallId(c.into())),
                cand: None,
                by: By::Kernel,
                body,
            };
            log.append(&id, draft, fence).unwrap();
        }
        log.release(&id, fence).unwrap();
    }

    /// The gate window with how many cases each conversation has, or `None` if
    /// it is not open.
    fn window(&self, evidence: Evidence) -> Result<Option<Vec<(String, usize)>>, Error> {
        self.window_in(evidence, MAKING)
    }

    /// The same with so much time to make cases.
    fn window_in(
        &self,
        evidence: Evidence,
        making: Duration,
    ) -> Result<Option<Vec<(String, usize)>>, Error> {
        let versions = Versions::open(&self.source).unwrap();
        let main = versions.resolve("refs/heads/main").unwrap();
        let file = versions.recipe_file(&main).unwrap();
        let mut recipe = Recipe::parse(&file.text).unwrap();
        recipe.gate.evidence = evidence;
        let recipe = (recipe, file);
        let record = Record::open(&self.store);
        let held = record.hold().unwrap();
        let mut tell = |why| self.told.borrow_mut().push(why);
        let no_key = Arc::new(NoKey);
        let cases = gate_cases(&self.source, &recipe, &held, no_key, &mut tell, making)?;
        let brief = |(c, cases): (ConversationId, Vec<_>)| (c.0, cases.len());
        Ok(cases.map(|all| all.into_iter().map(brief).collect()))
    }

    fn events(&self) -> Vec<Body> {
        let gate = JsonlStore::gate(&self.store);
        let events = gate.read(&ConversationId(GATE.into()), 1, u32::MAX);
        events.unwrap().into_iter().map(|e| e.body).collect()
    }

    /// The gate's record, a few words for each line.
    fn record(&self) -> Vec<String> {
        let names = |all: Vec<ConversationId>| {
            let all: Vec<_> = all.into_iter().map(|c| c.0).collect();
            all.join(",")
        };
        let line = |body| match body {
            Body::GateCases(c) => format!("{} {}", c.conversation.0, c.cases.len()),
            Body::GateOpened(o) => {
                let all = o.conversations.into_iter().map(|c| c.conversation);
                format!("opened {}", names(all.collect()))
            }
            Body::GateClosed(c) => format!("closed {:?} {}", c.reason, names(c.shown)),
            Body::GateStarted(s) => format!("started {}", s.runs),
            Body::GateRunStarted(s) => format!("begins {} {:?}", s.of.case, s.of.side),
            Body::GateRun(r) => format!("ran {:?} {:?}", r.end, r.passed),
            Body::GateShown(s) => format!("shown {}", s.conversation.0),
            Body::GateQuery(q) => match q.incomplete {
                Some(why) => format!("query {why:?}"),
                None => format!("query +{} -{}", names(q.fixed), names(q.broken)),
            },
            other => panic!("{other:?}"),
        };
        self.events().into_iter().map(line).collect()
    }

    /// The last line of what was tried.
    fn tried(&self) -> GateCases {
        let last = self.events().into_iter().rev().find_map(|body| match body {
            Body::GateCases(c) => Some(c),
            _ => None,
        });
        last.unwrap()
    }

    fn opened(&self) -> GateOpened {
        let last = self.events().into_iter().rev().find_map(|body| match body {
            Body::GateOpened(o) => Some(o),
            _ => None,
        });
        last.unwrap()
    }

    /// Writes to the gate's record by hand.
    fn write(&self, body: Body) {
        let (gate, id) = (JsonlStore::gate(&self.store), ConversationId(GATE.into()));
        let draft = EventDraft {
            ts: Timestamp::from_ms(1),
            call: None,
            cand: None,
            by: By::Kernel,
            body,
        };
        let fence = gate.acquire(&id).unwrap();
        gate.append(&id, draft, fence).unwrap();
        gate.release(&id, fence).unwrap();
    }

    /// All lines of the registry of artifacts.
    fn registry(&self) -> String {
        let id = ConversationId(REGISTRY.into());
        let events = JsonlStore::registry(&self.store).read(&id, 1, u32::MAX);
        let line = |e: types::Event| e.body.to_json().unwrap().to_string();
        events.unwrap().into_iter().map(line).collect()
    }

    /// Three conversations, of which the first two fill the gate window.
    fn full() -> World {
        let w = World::new((9, 0));
        w.conversation(1, "one", false);
        w.conversation(2, "two", false);
        w.conversation(3, "sealed", true);
        assert_eq!(
            w.window(FRESH).unwrap(),
            Some(window(&[("c1", 1), ("c2", 2)]))
        );
        w
    }
}

/// What the provider answers.
fn answers() -> String {
    let answer = |argv: [&str; 2], when: Value, prints: &str| json!({"argv": argv, "when": when, "stdout": prints});
    let mut answers = vec![answer(["echo", "old"], json!({}), "old\n")];
    for n in ["0\n", "1\n", "2\n"] {
        answers.push(answer(["cat", "n.txt"], json!({"n.txt": n}), n));
    }
    Value::from(answers).to_string()
}

fn window(all: &[(&str, usize)]) -> Vec<(String, usize)> {
    all.iter().map(|(c, n)| ((*c).into(), *n)).collect()
}

fn lines(all: &[&str]) -> Vec<String> {
    all.iter().map(|line| (*line).into()).collect()
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn cases_are_made_for_the_gate_window_alone_and_once() {
    let w = World::new((9, 0));
    for (n, text) in ["old", "good", "fails", "two", "passes"].iter().enumerate() {
        w.conversation(n as u64 + 1, text, true);
    }
    // The test window is the newest with an outcome, and what came after it.
    w.conversation(6, "sealed", true);
    w.conversation(7, "sealed too", false);
    let full = Some(window(&[("c2", 1), ("c3", 0), ("c4", 2), ("c5", 0)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    // From the newest on, and only until there are enough with a case.
    let lines = ["c5 0", "c4 2", "c3 0", "c2 1", "opened c2,c3,c4,c5"];
    assert_eq!(w.record(), lines);
    // The owner gets the words, and the record none of them: they have some of
    // the conversation.
    let told = w.told.borrow().clone();
    assert!(told[0].starts_with("the conversation `c5`: "), "{told:?}");
    assert!(
        told[0].ends_with("passes before anything was done"),
        "{told:?}"
    );
    let failed =
        "the conversation `c3`: plugin `fixture-case`: there is nothing to check in \"fails\"";
    assert_eq!(told[1..], [failed]);
    let why = w.events().into_iter().filter_map(|body| match body {
        Body::GateCases(c) => c.left_out.into_iter().next(),
        _ => None,
    });
    let left_out = |why, plugin: Option<&str>| GateLeftOut {
        why,
        plugin: plugin.map(Into::into),
    };
    let not_admitted = left_out(NoCase::NotAdmitted, None);
    let failed = left_out(NoCase::Failed, Some("fixture-case"));
    assert_eq!(why.collect::<Vec<_>>(), [not_admitted, failed]);
    let made = w.registry();
    for (c, there) in [
        ("c1", false),
        ("c2", true),
        ("c5", true),
        ("c6", false),
        ("c7", false),
    ] {
        assert_eq!(made.contains(&format!("\"{c}\"")), there, "{c}");
    }

    // The window is on disk with its cases and their plans. Nothing is made or
    // admitted again: no workspace can be opened now.
    let opened = w.opened();
    assert_eq!(opened.conversations[2].cases.len(), 2);
    assert_eq!(
        opened.conversations[0].cases[0].plan["provider"]["name"],
        "fixture"
    );
    assert!(opened.inputs.is_some());
    fs::remove_file(w.source.join("answers.json")).unwrap();
    assert_eq!(w.window(FRESH).unwrap(), full);
    assert_eq!(
        (w.record(), w.registry()),
        (lines.map(Into::into).into(), made)
    );
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_window_that_is_not_full_goes_on_with_what_is_new() {
    let w = World::new((9, 0));
    w.conversation(1, "good", false);
    w.conversation(2, "fails", false);
    w.conversation(3, "good too", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!(w.record(), ["c2 0", "c1 1"]);
    // One more is sealed, and the one before it is not any more.
    w.conversation(4, "sealed", true);
    let full = Some(window(&[("c1", 1), ("c2", 0), ("c3", 1)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    assert_eq!(w.record(), ["c2 0", "c1 1", "c3 1", "opened c1,c2,c3"]);
}

/// With the replay too, an outcome is enough to count.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn with_the_replay_a_conversation_counts_without_a_case() {
    let w = World::new((9, 0));
    w.conversation(1, "older", true);
    w.conversation(2, "fails", true);
    w.conversation(3, "good", false);
    w.conversation(4, "fails", false);
    w.conversation(5, "sealed", true);
    let both = Evidence {
        replay: true,
        fresh: true,
    };
    let full = Some(window(&[("c2", 0), ("c3", 1), ("c4", 0)]));
    assert_eq!(w.window(both).unwrap(), full);
    assert_eq!(w.record(), ["c4 0", "c3 1", "c2 0", "opened c2,c3,c4"]);
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn the_calls_of_the_model_are_counted_for_each_call_and_the_next_goes_on() {
    let w = World::new((model().0, 1));
    w.conversation(1, "asks", false);
    w.conversation(2, "asks again", false);
    w.conversation(3, "sealed", true);
    // The first takes the one call. The second isn't tried without one.
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!(w.record(), ["c2 1"]);
    let full = Some(window(&[("c1", 1), ("c2", 1)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    assert_eq!(w.record(), ["c2 1", "c1 1", "opened c1,c2"]);

    // What needs more than all of them never gets a case, and holds up nothing.
    let w = World::new((9, 0));
    w.conversation(1, "good", false);
    w.conversation(2, "asks", false);
    w.conversation(3, "sealed", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!(w.record(), ["c2 0", "c1 1"]);
    let budget = GateLeftOut {
        why: NoCase::Budget,
        plugin: Some("fixture-case".into()),
    };
    let first = w.events().remove(0);
    assert!(matches!(first, Body::GateCases(c) if c.left_out == [budget]));
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn what_can_t_be_reached_is_not_taken_for_a_conversation_without_a_case() {
    // A model that is not there: nothing is written down.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let w = World::new((port.unwrap().port(), 9));
    w.conversation(1, "asks", false);
    w.conversation(2, "sealed", true);
    let e = w.window(FRESH).unwrap_err();
    assert!(matches!(e, Error::Unanswered(_)), "{e}");
    assert!(w.events().is_empty());
}

/// It is made once, whatever its model asks for, and is only admitted again. The
/// calls are there for the others.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn what_can_t_be_set_up_is_not_paid_again_and_holds_up_no_other() {
    let (port, asked) = model();
    let w = World::new((port, 1));
    w.conversation(1, "asks", false);
    w.conversation(2, "asks for two", false);
    w.conversation(3, "sealed", true);
    let answers = w.source.join("answers.json");
    let kept = fs::read(&answers).unwrap();
    fs::remove_file(&answers).unwrap();
    assert_eq!(w.window(FRESH).unwrap(), None);
    let tried = w.tried();
    assert_eq!((tried.cases.len(), tried.not_set_up.len()), (0, 2));
    assert!(tried.left_out.is_empty());
    let told = w.told.borrow().clone();
    assert!(told[0].contains("could not be set up"), "{told:?}");
    for _ in 0..3 {
        assert_eq!(w.window(FRESH).unwrap(), None);
        assert_eq!(
            (w.record(), asked.load(SeqCst)),
            (lines(&["c2 0", "c1 0"]), 2)
        );
    }
    fs::write(&answers, kept).unwrap();
    let full = Some(window(&[("c1", 1), ("c2", 2)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    let all = lines(&["c2 0", "c1 0", "c2 2", "c1 1", "opened c1,c2"]);
    assert_eq!((w.record(), asked.load(SeqCst)), (all, 2));
    assert!(w.tried().not_set_up.is_empty());
}

/// One that you take up again has other events, and maybe another case.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_conversation_that_goes_on_is_tried_again() {
    let w = World::new((9, 0));
    w.conversation(1, "good", false);
    w.conversation(2, "sealed", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    let before = w.tried();
    assert_eq!(before.head, 2);
    w.conversation(1, "more", false);
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!((w.record(), w.tried().head), (lines(&["c1 1", "c1 1"]), 4));
    assert_ne!(w.tried().cases, before.cases);
    w.conversation(3, "sealed", true);
    let full = Some(window(&[("c1", 1), ("c2", 1)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    let opened = w.opened().conversations;
    let log = JsonlStore::new(&w.store);
    for c in opened {
        assert_eq!(c.head, log.head(&c.conversation).unwrap());
    }
}

/// The text of a file that a conversation started from can be redacted in
/// another one. Nothing of the case is revoked then.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_case_with_a_file_that_was_redacted_is_gone_and_holds_up_nothing() {
    // In a window that is open.
    let w = World::new((9, 0));
    w.conversation(1, "snapshot", false);
    w.conversation(2, "good", false);
    w.conversation(3, "sealed", true);
    let full = Some(window(&[("c1", 1), ("c2", 1)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    assert_eq!(w.window(FRESH).unwrap(), full);
    w.redact("c3", "sealed");
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!(w.record()[3..], ["closed Changed c1,c2"]);
    // The next one is made of what came since.
    w.conversation(4, "other", false);
    w.conversation(5, "another", false);
    w.conversation(6, "last", true);
    let next = Some(window(&[("c4", 1), ("c5", 1)]));
    assert_eq!(w.window(FRESH).unwrap(), next);

    // Snapshots that can't be read say nothing of a case: neither of one in a
    // window, nor of one that was made and not admitted yet.
    let w = World::new((9, 0));
    w.conversation(1, "snapshot", false);
    w.conversation(2, "good", false);
    let (repo, away) = (w.store.join("snapshots.git"), w.store.join("away"));
    fs::rename(&repo, &away).unwrap();
    w.conversation(3, "sealed", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!(
        (w.record(), w.tried().not_set_up.len()),
        (lines(&["c2 1", "c1 0"]), 1)
    );
    fs::rename(&away, &repo).unwrap();
    let full = Some(window(&[("c1", 1), ("c2", 1)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    fs::rename(&repo, &away).unwrap();
    let e = w.window(FRESH).unwrap_err();
    assert!(matches!(e, Error::Snapshot(_)), "{e}");
    fs::rename(&away, &repo).unwrap();
    assert_eq!(w.window(FRESH).unwrap(), full);
    let all = ["c2 1", "c1 0", "c1 1", "opened c1,c2"];
    assert_eq!(w.record(), all);

    // In one that is not full yet.
    let w = World::new((9, 0));
    w.conversation(1, "snapshot", false);
    w.conversation(2, "sealed", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    w.redact("c2", "sealed");
    for _ in 0..2 {
        assert_eq!(w.window(FRESH).unwrap(), None);
        assert_eq!(w.record(), ["c1 1", "c1 0"]);
    }
}

/// A generator that reads the snapshot gets nothing while git can't. That says
/// nothing of the conversation.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_plugin_that_can_t_read_a_snapshot_now_leaves_no_line() {
    let w = World::new((9, 0));
    w.change(
        "train.toml",
        "\"plugins/task-original\", ",
        "\"plugins/task-original\", \"plugins/env-snapshot\", ",
    );
    w.change(
        "train.toml",
        "[settings.task-original]",
        "[settings.env-snapshot]\nrequires = [\"scripted\"]\n\
         limits = {seconds = 60, memory_mb = 64}\n[settings.task-original]",
    );
    w.conversation(1, "snapshot", false);
    w.conversation(2, "sealed", true);
    let (repo, away) = (w.store.join("snapshots.git"), w.store.join("away"));
    fs::rename(&repo, &away).unwrap();
    let e = w.window(FRESH).unwrap_err();
    assert!(matches!(e, Error::Snapshot(_)), "{e}");
    assert!(w.events().is_empty());
    fs::rename(&away, &repo).unwrap();
    assert_eq!(w.window(FRESH).unwrap(), None);
    // One in the environment of each of the two plugins.
    assert_eq!(w.record(), ["c1 2"]);
}

/// Other makers may make a case where the ones before made none.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_conversation_is_tried_again_with_another_plugin() {
    let w = World::new((9, 0));
    w.conversation(1, "good", false);
    w.conversation(2, "sealed", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    let before = w.tried();
    let built = |name: &str| w.source.join(format!("plugins/{name}.wasm"));
    fs::copy(built("fixture-first"), built("fixture-case")).unwrap();
    git(&w.source, &["commit", "-qam", "another"]);
    assert_eq!(w.window(FRESH).unwrap(), None);
    let makers = w.tried().with;
    assert_ne!(makers, before.with);
    assert_eq!(w.record(), ["c1 1", "c1 0"]);
    // So may another resolver, and another recipe.
    let mut build = fs::read(built("resolve-first")).unwrap();
    build.extend([0, 2, 1, b'x']);
    fs::write(built("resolve-first"), build).unwrap();
    git(&w.source, &["commit", "-qam", "another resolver"]);
    assert_eq!(w.window(FRESH).unwrap(), None);
    let resolver = w.tried().with;
    w.change("train.toml", "cap = 1", "cap = 2");
    assert_eq!(w.window(FRESH).unwrap(), None);
    let recipe = w.tried().with;
    assert_eq!(w.record().len(), 4);
    assert!(resolver != makers && recipe != resolver && recipe != makers);
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_window_closes_if_something_that_it_froze_changed() {
    let closes = |w: &World, why: GateClosing| {
        w.window(FRESH).unwrap();
        let last = format!("closed {why:?} c1,c2");
        assert_eq!(w.record()[3..], [last]);
        // What it held is shown.
        let placed = harness::windows(&w.source).unwrap();
        let held = placed.iter().filter(|p| p.window >= Window::Gate);
        assert!(held.clone().all(|p| p.id.0 == "c3"), "{placed:?}");
    };
    // The settings of the model, and the build of what grades.
    let w = World::full();
    w.change("axolet.toml", "max_tokens = 256", "max_tokens = 255");
    closes(&w, GateClosing::Changed);
    let w = World::full();
    let grades = w.source.join("plugins/grade-tests.wasm");
    let mut build = fs::read(&grades).unwrap();
    // An empty custom section, named `x`: the same program in another build.
    build.extend([0, 2, 1, b'x']);
    fs::write(grades, build).unwrap();
    git(&w.source, &["commit", "-qam", "another build"]);
    closes(&w, GateClosing::Changed);
    // A case is gone, with its conversation or with a part of that.
    let w = World::full();
    w.redact("c1", "one");
    closes(&w, GateClosing::Changed);
    let w = World::full();
    harness::delete(&w.store, &ConversationId("c1".into())).unwrap();
    closes(&w, GateClosing::Changed);
    // Another provider would need another plan.
    let w = World::full();
    let mut opened = w.opened();
    opened.conversations[1].cases[1].plan["provider"]["version"] = json!("0");
    w.write(Body::GateClosed(GateClosed {
        reason: GateClosing::Queries,
        shown: vec![],
    }));
    w.write(Body::GateOpened(opened));
    w.window(FRESH).unwrap();
    assert_eq!(w.record()[5..], ["closed Changed c1,c2"]);
    // The recipe.
    let w = World::full();
    w.change("train.toml", "cap = 1", "cap = 2");
    closes(&w, GateClosing::Recipe);
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_window_stays_open_whatever_else_changes() {
    let w = World::full();
    let full = w.window(FRESH).unwrap();
    // The plugins of the agent are what a candidate changes, and what made the
    // cases has no more to do.
    w.change(
        "axolet.toml",
        "policies = [\"policy-base\"]",
        "policies = []",
    );
    let built = |name: &str| w.source.join(format!("plugins/{name}.wasm"));
    fs::copy(built("fixture-first"), built("fixture-case")).unwrap();
    git(&w.source, &["commit", "-qam", "another"]);
    // What comes after waits.
    w.conversation(4, "good", true);
    w.conversation(5, "good", true);
    assert_eq!(w.window(FRESH).unwrap(), full);
    // Nor does a store say anything of a case while it can't be read.
    let blobs = LocalBlobStore::new(w.store.join(REGISTRY));
    let blob = blobs.path(&line_digest(b"0\n")).unwrap();
    fs::remove_file(&blob).unwrap();
    fs::create_dir(&blob).unwrap();
    assert!(w.window(FRESH).is_err());
    assert_eq!(w.record().len(), 3);
    fs::remove_dir(&blob).unwrap();
    fs::write(&blob, "0\n").unwrap();
    assert_eq!(w.window(FRESH).unwrap(), full);
    assert_eq!(w.record().len(), 3);
}

/// Too many runs for one decision: nothing opens, and nothing more is made.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_window_with_more_runs_than_one_decision_may_take_does_not_open() {
    let w = World::new((9, 0));
    // Three cases, each once with both versions, are six runs.
    w.change("train.toml", "cap = 1", "cap = 1\nmax_runs = 5");
    w.conversation(1, "one", false);
    w.conversation(2, "two", false);
    w.conversation(3, "sealed", true);
    let refuses = |w: &World, runs: &str| {
        let e = w.window(FRESH).unwrap_err().to_string();
        assert!(e.contains("max_runs is 5"), "{e}");
        assert!(e.contains(&format!("Set gate.max_runs to {runs} ")), "{e}");
    };
    refuses(&w, "6");
    assert_eq!(w.record(), ["c2 2", "c1 1"]);
    // Once there are too many, no other is tried, and none is with the next.
    let w = World::new((9, 0));
    w.change("train.toml", "cap = 1", "cap = 1\nmax_runs = 5");
    w.change("train.toml", "gate = 2", "gate = 3");
    for (n, text) in ["one", "two", "two again"].iter().enumerate() {
        w.conversation(n as u64 + 1, text, false);
    }
    w.conversation(4, "sealed", true);
    for _ in 0..2 {
        refuses(&w, "8");
        assert_eq!(w.record(), ["c3 2", "c2 2"]);
    }
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn when_the_time_is_up_no_other_conversation_is_tried() {
    let w = World::new((9, 0));
    w.conversation(1, "one", false);
    w.conversation(2, "good", false);
    w.conversation(3, "sealed", true);
    assert_eq!(w.window_in(FRESH, Duration::ZERO).unwrap(), None);
    assert!(w.record().is_empty());
    let told = w.told.borrow().concat();
    assert!(told.contains("has 0 of the 2 conversations"), "{told}");
    // What is there costs no time, and opens the window.
    let full = Some(window(&[("c1", 1), ("c2", 1)]));
    assert_eq!(w.window(FRESH).unwrap(), full);
    w.write(Body::GateClosed(GateClosed {
        reason: GateClosing::Changed,
        shown: vec![],
    }));
    assert_eq!(w.window_in(FRESH, Duration::ZERO).unwrap(), full);
}

/// Else one that you go on with could take the calls of every submit.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn one_that_was_never_tried_comes_before_one_that_goes_on() {
    let (port, _) = model();
    let w = World::new((port, 1));
    w.conversation(1, "asks", false);
    w.conversation(2, "asks too", false);
    w.conversation(3, "sealed", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    let told = w.told.borrow().concat();
    assert!(told.contains("has 1 of the 2 conversations"), "{told}");
    w.conversation(2, "asks more", false);
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert_eq!(w.record(), ["c2 1", "c1 1"]);
}

/// What the model answers to one request of a run.
enum Reply {
    Message(Value),
    /// The same from a server that does not say how many tokens it took.
    Uncounted(Value),
    Status(&'static str),
    /// The connection ends in the middle of the reply.
    Breaks,
}

/// Whether the candidate of [`World::candidate`] asks.
fn is_candidate(body: &Value) -> bool {
    body["tools"].to_string().contains("\"shell\"")
}

/// What the agent does in a run that passes, or in one that doesn't.
fn works(body: &Value, passes: bool) -> Reply {
    let all = body["messages"].as_array().unwrap();
    if !passes || all.iter().any(|m| m["role"] == "tool") {
        return Reply::Message(json!({"content": "done"}));
    }
    let text = body.to_string();
    let (_, rest) = text.split_once("The workspace is ").unwrap();
    let ends = [". ", ".\\n", ".\""].map(|end| rest.find(end));
    let end = ends.into_iter().flatten().min().unwrap();
    let path = format!("{}/n.txt", &rest[..end]);
    let args =
        json!({"op": "edit_file", "path": path, "old_text": "0", "new_text": "1"}).to_string();
    let call =
        json!({"id": "x", "type": "function", "function": {"name": "fs", "arguments": args}});
    Reply::Message(json!({"content": "", "tool_calls": [call]}))
}

/// The model of an agent whose runs go as `does` says. Its port, and the
/// requests that had no body.
fn agent_model(
    mut does: impl FnMut(&Value) -> Reply + Send + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let bare = Arc::new(Mutex::new(Vec::new()));
    let seen = bare.clone();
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
            let reply = match body.is_empty() {
                true => {
                    seen.lock().unwrap().push(head);
                    Reply::Status("401 X")
                }
                false => does(&serde_json::from_slice(&body).unwrap()),
            };
            let (status, reply) = match reply {
                Reply::Message(message) => {
                    let usage = json!({"prompt_tokens": 6, "completion_tokens": 4});
                    let reply = json!({"choices": [{"message": message}], "usage": usage});
                    ("200 X", reply.to_string())
                }
                Reply::Uncounted(message) => {
                    let reply = json!({"choices": [{"message": message}]});
                    ("200 X", reply.to_string())
                }
                Reply::Status(status) => (status, String::new()),
                Reply::Breaks => {
                    let half = "HTTP/1.1 200 X\r\ncontent-length: 99\r\n\r\n{";
                    stream.write_all(half.as_bytes()).unwrap();
                    continue;
                }
            };
            let len = reply.len();
            let head = format!("HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {len}");
            write!(stream, "{head}\r\n\r\n{reply}").unwrap();
        }
    });
    (port, bare)
}

impl World {
    /// [`World::full`] without its window, for an agent whose model is at
    /// `port`, and whose recipe compares in fresh runs.
    fn compares(port: u16) -> World {
        World::compares_on(port, "two")
    }

    /// The same, whose second conversation begins with `text`.
    fn compares_on(port: u16, text: &str) -> World {
        let w = World::new((port, 0));
        w.change("axolet.toml", "tools = []", "tools = [\"tool-fs\"]");
        let evidence = "queries = 3\nevidence = [\"fresh\"]";
        w.change("train.toml", "queries = 1", evidence);
        w.change("train.toml", "[fresh]\n", "[fresh]\nallow = \"all\"\n");
        w.conversation(1, "one", false);
        w.conversation(2, text, false);
        w.conversation(3, "sealed", true);
        w
    }

    /// A candidate that binds one more tool.
    fn candidate(&self) -> CandId {
        let versions = Versions::open(&self.source).unwrap();
        let ledger = harness::ledger(&self.source).unwrap();
        let dir = self.source.with_file_name("candidates");
        let cand = versions.new_candidate(Some(&dir), &ledger).unwrap();
        let dir = cand.dir.unwrap();
        let manifest = fs::read_to_string(dir.join("axolet.toml")).unwrap();
        let manifest = manifest.replace("\"tool-fs\"", "\"tool-fs\", \"tool-shell\"");
        fs::write(dir.join("axolet.toml"), manifest).unwrap();
        git(&dir, &["commit", "-qam", "another tool"]);
        cand.id
    }

    /// Submits it. The owner is told what `tell` gets too.
    fn submit_with(
        &self,
        id: &CandId,
        secrets: Arc<dyn Secrets>,
        tell: &dyn Fn(&str),
    ) -> Result<String, Error> {
        self.told.borrow_mut().clear();
        let mut tell = |words: String| {
            tell(&words);
            self.told.borrow_mut().push(words);
        };
        harness::submit(&self.source, id, &|| Ok(secrets.clone()), &mut tell)
    }

    fn submit(&self, id: &CandId) -> Result<String, Error> {
        self.submit_with(id, Arc::new(NoKey), &|_| {})
    }

    /// The last of what the owner was told.
    fn last(&self) -> String {
        self.told.borrow().last().cloned().unwrap_or_default()
    }

    /// The runs whose logs there are.
    fn runs(&self) -> Vec<PathBuf> {
        let all = fs::read_dir(self.store.join("runs/logs"));
        let all = all.into_iter().flatten();
        all.map(|e| e.unwrap().path()).collect()
    }
}

/// The gate accepted it, if it did not land already.
fn accepted(submitted: Result<String, Error>) -> bool {
    match submitted {
        Ok(_) | Err(Error::Rejected(_, versions::Rejected::Review)) => true,
        Err(Error::Rejected(_, versions::Rejected::Gate)) => false,
        Err(e) => panic!("{e}"),
    }
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_candidate_is_compared_with_main_in_fresh_runs() {
    let (port, bare) = agent_model(|body| works(body, is_candidate(body)));
    let w = World::compares(port);
    let id = w.candidate();
    let landed = accepted(w.submit(&id));
    assert!(landed, "{:?}", w.told.borrow());
    let lines = w.record();
    assert_eq!(lines[..4], ["c2 2", "c1 1", "opened c1,c2", "started 6"]);
    let pair = ["begins 0 Main", "ran Finished Some(false)"];
    assert_eq!(lines[4..6], pair);
    let pair = ["begins 0 Candidate", "ran Finished Some(true)"];
    assert_eq!(lines[6..8], pair);
    assert_eq!(lines[16..], ["query +c1,c2 -", "closed Cap c1,c2"]);
    // What it is about to cost was said before the first run.
    let told = w.told.borrow().clone();
    assert_eq!(told.len(), 8);
    let first = "6 fresh runs, with 1000000 tokens and about 12 minutes at most";
    assert!(told[0].contains(first), "{told:?}");
    assert!(told[0].contains("also if you stop it"), "{told:?}");
    assert!(
        told[1].starts_with("1 of 6: main on case 1 (`c1`)"),
        "{told:?}"
    );
    let last = "The candidate fixed c1, c2 and broke none. main took 30 tokens, and the \
                candidate 60.";
    assert_eq!(told[7], last);
    // The server got one request with nothing of the agent in it.
    let bare = bare.lock().unwrap().clone();
    let [head] = &bare[..] else {
        panic!("{bare:?}")
    };
    assert!(head.starts_with("get / http/1.1\r\n"), "{head}");
    assert!(!head.contains("authorization") && !head.contains("scripted"));

    // A conversation goes with what was run of it.
    assert_eq!(w.runs().len(), 6);
    harness::delete(&w.store, &ConversationId("c2".into())).unwrap();
    assert_eq!(w.runs().len(), 2);
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn one_that_was_not_compared_is_rejected_and_the_owner_is_told() {
    // It breaks what `main` does.
    let (port, _) = agent_model(|body| works(body, !is_candidate(body)));
    let w = World::compares(port);
    assert!(!accepted(w.submit(&w.candidate())));
    assert_eq!(w.record().last().unwrap(), "query + -c1,c2");
    // The provider goes away between the two versions.
    let (port, _) = agent_model(|body| match is_candidate(body) {
        true => Reply::Status("401 X"),
        false => works(body, true),
    });
    let w = World::compares(port);
    assert!(!accepted(w.submit(&w.candidate())));
    assert_eq!(w.record().last().unwrap(), "query Outage");
    let last = w.last();
    assert!(
        last.starts_with("The candidate was not compared: "),
        "{last}"
    );
    assert!(!last.contains("broke") && !last.contains("fixed"), "{last}");
    // One connection breaks. The request is sent again, and nothing is lost.
    let mut breaks = true;
    let (port, _) = agent_model(move |body| match std::mem::take(&mut breaks) {
        true => Reply::Breaks,
        false => works(body, is_candidate(body)),
    });
    let w = World::compares(port);
    assert!(accepted(w.submit(&w.candidate())));
}

/// The gate says what a run may take, and the model is told no more than that.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn each_run_may_take_what_the_ones_before_it_left() {
    let left = Arc::new(Mutex::new(Vec::new()));
    let asked = left.clone();
    let (port, _) = agent_model(move |body| {
        asked
            .lock()
            .unwrap()
            .push(body["max_completion_tokens"].as_u64().unwrap());
        works(body, is_candidate(body))
    });
    let w = World::compares(port);
    w.change("train.toml", "cap = 1", "cap = 1\nmax_tokens = 100");
    assert!(accepted(w.submit(&w.candidate())));
    // Each request takes 10 of them.
    assert_eq!(*left.lock().unwrap(), [100, 90, 80, 70, 60, 50, 40, 30, 20]);
}

/// Else any candidate would cost no more than `main`.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn without_a_count_of_the_tokens_no_cost_cap_holds() {
    // Of no run, or of all but one of the candidate, which would then be cheap.
    for (cap, all) in [(true, true), (true, false), (false, true)] {
        let mut runs = 0;
        let (port, _) = agent_model(move |body| {
            let first = is_candidate(body) && {
                let all = body["messages"].as_array().unwrap();
                runs += u32::from(!all.iter().any(|m| m["role"] == "tool"));
                runs == 1
            };
            match works(body, is_candidate(body)) {
                Reply::Message(message) if all || first => Reply::Uncounted(message),
                other => other,
            }
        });
        let w = World::compares(port);
        if cap {
            let with = "[objective]\ncost_cap = \"+10% tokens\"\n";
            w.change("train.toml", "[objective]\n", with);
        }
        assert_eq!(accepted(w.submit(&w.candidate())), !cap);
        assert!(w.record().contains(&"query +c1,c2 -".into()));
        let last = w.last();
        assert!(last.contains("zero or incomplete token usage"), "{last}");
    }
}

/// With the replay too, each conversation counts without a case. But then
/// nothing would run, and a candidate could land by its replay alone.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_window_without_any_case_does_not_open() {
    let w = World::compares_on(9, "fails");
    w.change("train.toml", "[\"fresh\"]", "[\"replay\", \"fresh\"]");
    w.conversation(4, "fails", true);
    w.conversation(5, "fails", true);
    w.conversation(6, "newest", true);
    let e = w.submit(&w.candidate()).unwrap_err();
    let deferred = matches!(&e, Error::Rejected(_, versions::Rejected::Uncased));
    assert!(deferred, "{e}");
    assert_eq!(w.record(), ["c5 0", "c4 0"]);
    let last = w.last();
    assert!(last.contains("no case was made of any of them"), "{last}");
    let waits = harness::train(
        &w.source,
        Box::new(NoKey),
        true,
        &mut |_| {},
        Arc::new(|_| {}),
    );
    let both = matches!(waits, Ok(Trained::Waits { has: 2, needs: 2 }));
    assert!(both, "{waits:?}");
    let id = w.candidate().0;
    for args in [
        &["train", "--once", "--unconfined"][..],
        &["cand", "submit", &id],
    ] {
        let said = axolet(&w, args);
        assert!(said.contains("and not their cases"), "{said}");
    }
}

/// It costs no query, and the next submit goes on.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn what_is_missing_before_the_first_run_spends_nothing() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let w = World::compares(port.unwrap().port());
    let id = w.candidate();
    for _ in 0..2 {
        let e = w.submit(&id).unwrap_err();
        assert!(matches!(e, Error::Unanswered(_)), "{e}");
        assert_eq!(w.record(), ["c2 2", "c1 1", "opened c1,c2"]);
        assert!(w.runs().is_empty() && w.told.borrow().is_empty());
    }

    // A case has a secret in it that you keep now.
    struct New;
    impl Secrets for New {
        fn resolve(&self, _: &str) -> Option<Secret> {
            None
        }

        fn any_in(&self, text: &[u8]) -> bool {
            text == b"one"
        }
    }
    let (port, _) = agent_model(|body| works(body, is_candidate(body)));
    let w = World::compares(port);
    let id = w.candidate();
    assert!(w.window(FRESH).unwrap().is_some());
    let e = w.submit_with(&id, Arc::new(New), &|_| {}).unwrap_err();
    let refused = matches!(&e, Error::Gate(e) if matches!(**e, Error::Refused(_)));
    assert!(refused, "{e}");
    assert_eq!(w.record().len(), 3);
    assert!(accepted(w.submit(&id)));
}

/// axolet is stopped while a run goes on, or before its agent begins.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_submit_that_was_stopped_goes_on_unless_an_agent_had_begun() {
    for began in [true, false] {
        let (port, _) = agent_model(|body| works(body, is_candidate(body)));
        let w = World::compares(port);
        let id = w.candidate();
        // After the second run ended, and before that is written.
        let stop = |words: &str| {
            if words.starts_with("2 of 6") {
                std::panic::resume_unwind(Box::new("stopped"));
            }
        };
        let submit = || w.submit_with(&id, Arc::new(NoKey), &stop);
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(submit));
        assert!(stopped.is_err());
        let was = w.record();
        assert_eq!(was.last().unwrap(), "begins 0 Candidate");
        if !began {
            let last = w.events().into_iter().rev().find_map(|body| match body {
                Body::GateRunStarted(s) => Some(s.run.0),
                _ => None,
            });
            let last = w.store.join("runs/logs").join(last.unwrap());
            fs::remove_dir_all(last).unwrap();
        }
        assert_eq!(accepted(w.submit(&id)), !began);
        let lines = w.record();
        let count = |line: &str| lines.iter().filter(|l| l.starts_with(line)).count();
        assert_eq!((count("started"), count("query")), (1, 1));
        let told = w.told.borrow().clone();
        assert!(
            told[0].contains("1 of its 6 fresh runs are done"),
            "{told:?}"
        );
        match began {
            true => {
                assert_eq!(lines[was.len()..], ["query Stopped"]);
                assert!(told[1].contains("axolet was stopped"), "{told:?}");
            }
            false => assert_eq!(count("ran"), 6),
        }
    }
}

/// As before there were fresh runs: no secret is looked up, and nothing is
/// asked of a provider.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_recipe_with_the_replay_alone_needs_nothing_else() {
    let w = World::new((9, 0));
    w.change("axolet.toml", "tools = []", "tools = [\"tool-fs\"]");
    for (n, text) in ["one", "two", "sealed"].iter().enumerate() {
        w.conversation(n as u64 + 1, text, true);
    }
    let id = w.candidate();
    let submitted = harness::submit(&w.source, &id, &|| panic!("a secret"), &mut |words| {
        panic!("{words}")
    });
    assert!(!accepted(submitted));
    assert_eq!(
        w.record(),
        ["opened c1,c2", "query + -", "closed Queries c1,c2"]
    );
}

/// Else a search is paid for candidates that nothing can be said of. There is
/// none here, so what begins one is an error that names it.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn training_begins_once_the_gate_has_what_it_needs() {
    let trains = |port, last: &str| {
        let w = World::compares_on(port, last);
        harness::train(
            &w.source,
            Box::new(NoKey),
            true,
            &mut |_| {},
            Arc::new(|_| {}),
        )
    };
    let (port, _) = agent_model(|_| Reply::Status("401 X"));
    let waits = trains(port, "fails");
    let one = matches!(waits, Ok(Trained::Waits { has: 1, needs: 2 }));
    assert!(one, "{waits:?}");
    let begins = trains(port, "two").unwrap_err().to_string();
    assert!(begins.contains("plugins/none"), "{begins}");
    let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let away = trains(dead.unwrap().port(), "two");
    assert!(matches!(away, Err(Error::Unanswered(_))), "{away:?}");

    // Both had cases once. They have to be made again, and the calls of the
    // model are enough for one of the two.
    let (port, _) = model();
    let w = World::new((port, 1));
    let evidence = "queries = 1\nmax_runs = 5\nevidence = [\"fresh\"]";
    w.change("train.toml", "queries = 1", evidence);
    w.conversation(1, "asks", false);
    w.conversation(2, "asks two", false);
    w.conversation(3, "sealed", true);
    assert_eq!(w.window(FRESH).unwrap(), None);
    assert!(w.window(FRESH).is_err());
    assert_eq!(w.record(), ["c2 2", "c1 1"]);
    w.change("train.toml", "max_runs = 5", "max_runs = 6");
    let waits = harness::train(
        &w.source,
        Box::new(NoKey),
        true,
        &mut |_| {},
        Arc::new(|_| {}),
    );
    let both = matches!(waits, Ok(Trained::Waits { has: 2, needs: 2 }));
    assert!(both, "{waits:?}");
}

/// What `axolet` says without a terminal, which names nothing that is held
/// back.
fn axolet(w: &World, args: &[&str]) -> String {
    let home = w.source.with_file_name("home");
    fs::create_dir_all(&home).unwrap();
    let _ = std::os::unix::fs::symlink(home.parent().unwrap(), home.join(".axolet"));
    let own = PathBuf::from(std::env::var_os("HOME").unwrap());
    let or = |name: &str, dir: &str| std::env::var_os(name).unwrap_or(own.join(dir).into());
    let mut axolet = Command::new(env!("CARGO_BIN_EXE_axolet"));
    axolet
        .args(args)
        .env("HOME", home)
        .env("CARGO_HOME", or("CARGO_HOME", ".cargo"))
        .env("RUSTUP_HOME", or("RUSTUP_HOME", ".rustup"))
        .stdin(Stdio::null());
    let out = axolet.output().unwrap();
    let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
    // Whole words: the id of a candidate can have `c1` in it.
    let mut words = said.split(|c: char| !c.is_ascii_alphanumeric());
    assert!(
        !words.any(|word| ["c1", "c2", "c3"].contains(&word)),
        "{said}"
    );
    for held in ["nothing to check", "s a directory"] {
        assert!(!said.contains(held), "{said}");
    }
    said
}

/// What an agent runs has no terminal unless it makes one, and it could read
/// there what is held back.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn without_a_terminal_nothing_that_is_held_back_is_named() {
    let train = ["train", "--once", "--unconfined"];
    // One gives no case, and the reason quotes it.
    let w = World::compares_on(9, "fails");
    let said = axolet(&w, &train);
    assert!(said.contains("the gate has 1 of the 2"), "{said}");
    // More cases than fit: how many there are is of the window too.
    let w = World::compares(9);
    w.change("train.toml", "cap = 1", "cap = 1\nmax_runs = 5");
    let e = w.submit(&w.candidate()).unwrap_err().to_string();
    assert!(e.contains("3 cases"), "{e}");
    let said = axolet(&w, &train);
    assert!(said.contains("the gate failed. The reason"), "{said}");
    assert!(
        !said.contains("cases,") && !said.contains("6 fresh"),
        "{said}"
    );
    // How the runs go.
    let (port, _) = agent_model(|body| works(body, is_candidate(body)));
    let w = World::compares(port);
    let id = w.candidate().0;
    let said = axolet(&w, &["cand", "submit", &id]);
    assert_eq!(w.record()[16..], ["query +c1,c2 -", "closed Cap c1,c2"]);
    assert!(!said.contains("fixed"), "{said}");
    // And what came of it.
    let said = axolet(&w, &["cand", "gate"]);
    assert!(said.contains("this needs a terminal"), "{said}");
    // An error in the middle of it.
    let w = World::compares(port);
    let id = w.candidate().0;
    assert!(w.window(FRESH).unwrap().is_some());
    let blobs = LocalBlobStore::new(w.store.join(REGISTRY));
    let blob = blobs.path(&line_digest(b"0\n")).unwrap();
    fs::remove_file(&blob).unwrap();
    fs::create_dir(&blob).unwrap();
    for args in [&["cand", "submit", &id][..], &train] {
        let said = axolet(&w, args);
        assert!(said.contains("the gate failed. The reason"), "{said}");
    }
}

/// The gate said no, and axolet was stopped before the ledger had that.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_rejection_that_the_ledger_lacks_is_not_paid_for_again() {
    let (port, _) = agent_model(|body| works(body, !is_candidate(body)));
    let w = World::compares(port);
    let id = w.candidate();
    let stop = |words: &str| {
        if words.starts_with("The candidate fixed") {
            std::panic::resume_unwind(Box::new("stopped"));
        }
    };
    let submit = || w.submit_with(&id, Arc::new(NoKey), &stop);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(submit));
    assert!(stopped.is_err());
    let was = w.record();
    assert_eq!(was.last().unwrap(), "query + -c1,c2");
    assert!(!accepted(w.submit(&id)));
    assert_eq!(w.record(), was);
    assert!(w.last().contains("Nothing runs again"), "{}", w.last());
    // Now it was heard, and to submit it again is another query.
    assert!(!accepted(w.submit(&id)));
    assert_eq!(w.record().len(), 2 * was.len() - 3);
}

/// One that another candidate ended was not compared, and the owner is not told
/// that it was worse.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_comparison_that_another_candidate_ended_is_not_called_a_rejection_of_what_it_does() {
    let (port, _) = agent_model(|body| works(body, !is_candidate(body)));
    let w = World::compares(port);
    let (one, two) = (w.candidate(), w.candidate());
    let stop = |words: &str| {
        if words.starts_with("1 of ") {
            std::panic::resume_unwind(Box::new("stopped"));
        }
    };
    let submit = || w.submit_with(&one, Arc::new(NoKey), &stop);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(submit)).is_err());
    assert!(!accepted(w.submit(&two)));
    let was = w.record();
    assert!(!accepted(w.submit(&one)));
    assert_eq!(w.record(), was);
    let last = w.last();
    assert!(
        last.contains("was not compared: axolet was stopped before"),
        "{last}"
    );
}

/// A search learns whether its candidate landed, and not why it didn't.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_search_gets_the_same_answer_for_every_rejection() {
    let fixture = |name: &str| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        dir.join(name)
    };
    // The runs of the candidate fail, or the provider does in them, or the gate
    // does, since it can't read a case any more.
    let step = |outage: bool, spoils: bool| {
        let spoilt = Arc::new(Mutex::new(PathBuf::new()));
        let blob = spoilt.clone();
        let (tell, told) = std::sync::mpsc::channel();
        let (mut n, mut cand) = (0, String::new());
        let read = move |path: &str| fs::read_to_string(fixture("no-rm").join(path)).unwrap();
        let mut runs = 0;
        let (port, _) = agent_model(move |body| {
            let last = body["messages"][0]["content"].as_str().unwrap();
            let Ok(last) = serde_json::from_str::<Value>(last) else {
                runs += 1;
                // `main` has the first run and the last, in which it passes
                // with two calls of the model. Between them are two of the
                // candidate, which have one each.
                return match (matches!(runs, 3 | 4), outage) {
                    (true, true) => Reply::Status("401 X"),
                    (candidate, _) => works(body, !candidate),
                };
            };
            if n == 1 {
                cand = last.as_str().unwrap().into();
            }
            n += 1;
            let param = "policy.no-rm";
            let write = |path: &str, data: String| {
                let mut op = json!({"do": "write", "cand": cand, "param": param});
                (op["path"], op["data"]) = (path.into(), data.into());
                op
            };
            let op = match n {
                1 => json!({"do": "new", "base": "main"}),
                2 => write("Cargo.toml", read("Cargo.toml")),
                3 => write("Cargo.lock", read("Cargo.lock")),
                4 => write("src/lib.rs", read("src/lib.rs")),
                5 => write(
                    "plugin.toml",
                    "kind = \"policy\"\ntier = \"free\"\nlearned_from = [\"c1\"]\n\
                     signal = \"you denied it\"\n"
                        .into(),
                ),
                6 => {
                    if spoils {
                        let blob = blob.lock().unwrap();
                        fs::remove_file(&*blob).unwrap();
                        fs::create_dir(&*blob).unwrap();
                        // The next search does the same.
                        n = 0;
                    }
                    json!({"do": "submit", "cand": cand, "param": param})
                }
                _ => {
                    tell.send(last).unwrap();
                    json!({"do": "end"})
                }
            };
            Reply::Message(json!({"content": op.to_string()}))
        });
        let w = World::new((port, 20));
        w.change("axolet.toml", "tools = []", "tools = [\"tool-fs\"]");
        w.change("axolet.toml", "[model]\n", "[model]\nstream = false\n");
        let evidence = "queries = 3\nevidence = [\"fresh\"]";
        w.change("train.toml", "queries = 1", evidence);
        w.change("train.toml", "[fresh]\n", "[fresh]\nallow = \"all\"\n");
        let plugins = "attributor = \"plugins/tells\"\nsearch = \"plugins/scripted\"";
        let none = "attributor = \"plugins/none\"\nsearch = \"plugins/none\"";
        w.change("train.toml", none, plugins);
        for name in ["tells", "scripted"] {
            let to = w.source.join("plugins").join(name);
            let copied = Command::new("cp")
                .arg("-R")
                .args([fixture(name), to])
                .status();
            assert!(copied.unwrap().success());
        }
        // What a crate is built with.
        fs::create_dir(w.source.join("wit")).unwrap();
        for (name, bytes) in harness::shipped::WIT {
            fs::write(w.source.join("wit").join(name), bytes).unwrap();
        }
        let toolchain = harness::shipped::TOOLCHAIN;
        fs::write(w.source.join("rust-toolchain.toml"), toolchain).unwrap();
        git(&w.source, &["add", "."]);
        git(&w.source, &["commit", "-qm", "trains"]);
        for (n, text) in ["old", "one", "one more"].iter().enumerate() {
            w.conversation(n as u64 + 1, text, n == 0);
        }
        w.conversation(4, "sealed", true);
        let words = Arc::new(Mutex::new(Vec::new()));
        let said = words.clone();
        let tell = Arc::new(move |line: String| said.lock().unwrap().push(line));
        let blobs = LocalBlobStore::new(w.store.join(REGISTRY));
        *spoilt.lock().unwrap() = blobs.path(&line_digest(b"0\n")).unwrap();
        let trained = harness::train(&w.source, Box::new(NoKey), true, &mut |_| {}, tell);
        let words = match spoils {
            // Once more, as an agent could run it.
            true => {
                let blob = spoilt.lock().unwrap().clone();
                fs::remove_dir(&blob).unwrap();
                fs::write(&blob, "0\n").unwrap();
                axolet(&w, &["train", "--once", "--unconfined"])
            }
            false => words.lock().unwrap().concat(),
        };
        (
            trained,
            told.try_iter().collect::<Vec<_>>(),
            words,
            w.record(),
        )
    };
    let (trained, failed, words, record) = step(false, false);
    assert!(
        matches!(trained, Ok(Trained::Tried(_, None))),
        "{trained:?}"
    );
    assert_eq!(record.last().unwrap(), "query + -c2,c3");
    assert!(words.contains("broke c2, c3"), "{words}");
    let (trained, outage, words, record) = step(true, false);
    assert!(
        matches!(trained, Ok(Trained::Tried(_, None))),
        "{trained:?}"
    );
    assert_eq!(record.last().unwrap(), "query Outage");
    assert!(words.contains("was not compared"), "{words}");
    assert_eq!(failed, outage);
    assert_eq!(failed.len(), 1);
    // The owner gets the error, and the search ends with none of its words.
    let (trained, told, words, record) = step(false, true);
    let Ok(Trained::Tried(_, Some(e))) = trained else {
        panic!("{trained:?}")
    };
    assert!(e.to_string().contains("s a directory"), "{e}");
    assert!(words.contains("Tried policy.no-rm"), "{words}");
    assert!(words.contains("the gate failed. The reason"), "{words}");
    assert!(told.is_empty(), "{told:?}");
    assert!(
        !record.iter().any(|l| l.starts_with("started")),
        "{record:?}"
    );
}
