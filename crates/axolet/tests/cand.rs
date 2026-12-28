//! `axolet cand` and `axolet rollback`, with the real binary and a home of its
//! own: a candidate that passes the gate becomes the agent, one that does
//! not is refused and says why, and a rollback runs an earlier commit.
//!
//! The candidate that passes is a plugin of its own, a copy of the default
//! policy, so the gate builds it with this machine's cargo.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use event_log::{BlobStore, EventDraft, JsonlStore, LocalBlobStore, LogStore, line_digest};
use types::{
    Body, By, CallDeclared, CallId, CallState, CallStateChange, CandId, CandStateChange, Claims,
    Commit, ConversationId, ConversationStarted, Decision, GateOpened, Risk, Timestamp,
};

/// Runs axolet with `home` as its home, and this machine's compiler.
fn axolet(home: &Path, args: &[&str]) -> Output {
    axolet_in(home, home, args)
}

/// Runs axolet in the directory `dir`.
fn axolet_in(dir: &Path, home: &Path, args: &[&str]) -> Output {
    command(dir, home, args).output().unwrap()
}

fn command(dir: &Path, home: &Path, args: &[&str]) -> Command {
    let own = PathBuf::from(std::env::var_os("HOME").unwrap());
    let or = |name: &str, dir: &str| std::env::var_os(name).unwrap_or(own.join(dir).into());
    let mut axolet = Command::new(env!("CARGO_BIN_EXE_axolet"));
    axolet
        .args(args)
        .env("HOME", home)
        .env("CARGO_HOME", or("CARGO_HOME", ".cargo"))
        .env("RUSTUP_HOME", or("RUSTUP_HOME", ".rustup"))
        .current_dir(dir)
        .stdin(Stdio::null());
    axolet
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What axolet prints when it succeeds.
fn says(home: &Path, args: &[&str]) -> String {
    let out = axolet(home, args);
    assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    text(&out.stdout)
}

/// What axolet says when it fails, with exit code 1.
fn fails(home: &Path, args: &[&str]) -> String {
    let out = axolet(home, args);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{args:?}: {}",
        text(&out.stdout)
    );
    text(&out.stderr)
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
    text(&out.stdout).trim().to_string()
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// Makes a candidate. Returns its id and its directory.
fn new(home: &Path) -> (String, PathBuf) {
    let said = says(home, &["cand", "new"]);
    let id = said.strip_prefix("Made candidate ").unwrap();
    let id = id.split_once('.').unwrap().0.to_string();
    let dir = home.join(".axolet/candidates").join(&id);
    assert!(
        said.contains(&format!("  axolet cand submit {id}\n")),
        "{said}"
    );
    assert!(said.contains(&format!("{}\n", dir.display())), "{said}");
    (id, dir)
}

/// What a candidate changes: its files, and the `axolet.toml` it returns.
type Change<'a> = &'a dyn Fn(&Path, String) -> String;

/// Makes a candidate, changes `axolet.toml` in it with `change` and commits.
/// Returns its id and its directory.
fn candidate(home: &Path, change: impl Fn(&Path, String) -> String) -> (String, PathBuf) {
    let (id, dir) = new(home);
    let manifest = fs::read_to_string(dir.join("axolet.toml")).unwrap();
    let changed = change(&dir, manifest.clone());
    fs::write(dir.join("axolet.toml"), changed).unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "change"]);
    (id, dir)
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_candidate_that_passes_is_the_agent_and_one_that_does_not_says_why() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    // A git of yours may name a first branch anything. The agent's is main.
    fs::write(home.join(".gitconfig"), "[init]\n\tdefaultBranch = other\n").unwrap();
    says(home, &["init"]);
    let source = home.join(".axolet/source");
    let first = git(&source, &["rev-parse", "HEAD"]);
    assert_eq!(git(&source, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(says(home, &["cand", "list"]), "");

    // A policy of its own next to the default one: a crate, built here.
    // It was learned, and says from what.
    const LEARNED: &str = "kind = \"policy\"\ntier = \"free\"\n\
        learned_from = [\"conv_1\", \"conv_2\"]\nsignal = \"you denied the same call twice\"\n";
    const BOTH: &str = "policies = [\"policy-base\", \"my-policy\"]";
    let (id, dir) = candidate(home, |dir, manifest| {
        copy(
            &dir.join("plugins/policy-base"),
            &dir.join("plugins/my-policy"),
        );
        fs::write(dir.join("plugins/my-policy/plugin.toml"), LEARNED).unwrap();
        let bound = manifest.replace("policies = [\"policy-base\"]", BOTH);
        assert_ne!(bound, manifest);
        bound
    });
    let tip = git(&dir, &["rev-parse", "HEAD"]);
    let listed = says(home, &["cand", "list"]);
    assert!(
        listed.starts_with(&format!("{id}  {}  draft  ", &tip[..12])),
        "{listed}"
    );
    // Nothing moved yet.
    assert_eq!(git(&source, &["rev-parse", "main"]), first);

    // Submitted from its own directory, which is gone once it has landed.
    let out = axolet_in(&dir, home, &["cand", "submit", &id]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stdout);
    let (passed, gone) = said.split_once('\n').unwrap();
    let tag = passed.split_once(", as ").unwrap().1.trim_end_matches('.');
    assert!(passed.starts_with(&format!("Candidate {id} passed.")) && tag.starts_with("h/"));
    assert_eq!(
        gone,
        "You are in its directory, which is gone now: `cd` out of it.\n"
    );
    assert_eq!(
        git(&source, &["rev-parse", "main", "HEAD", tag]),
        [&tip[..]; 3].join("\n")
    );
    assert_eq!(git(&source, &["status", "--porcelain"]), "");
    assert!(
        fs::read_to_string(source.join("axolet.toml"))
            .unwrap()
            .contains(BOTH)
    );
    assert!(source.join("plugins/my-policy/src/lib.rs").is_file());
    // What landed names the conversations that it came from.
    let versions = versions::Versions::open(&source).unwrap();
    let main = versions.resolve("main").unwrap();
    let learned = versions.plugin_file(&main, "my-policy").unwrap().unwrap();
    let from: Vec<&str> = learned.learned_from.iter().map(|id| &id.0[..]).collect();
    assert_eq!(from, ["conv_1", "conv_2"]);
    let signal = learned.signal.as_deref();
    assert_eq!(signal, Some("you denied the same call twice"));
    let base = versions.plugin_file(&main, "policy-base").unwrap().unwrap();
    assert!(base.learned_from.is_empty() && base.signal.is_none());
    assert_eq!(says(home, &["cand", "list"]), "");
    assert!(!dir.exists());
    // The ledger still has what happened to it: each state it came to,
    // and the commit that landed. It is in the store, and no conversation.
    let states = |id: &str| {
        let shown = says(home, &["cand", "show", id]);
        let state = |line: &str| line.split_whitespace().nth(1).unwrap().to_string();
        (shown.lines().map(state).collect::<Vec<_>>(), shown)
    };
    let (run, shown) = states(&id);
    let passes = "draft submitted building mechanical validating gating accepted";
    assert_eq!(run.join(" "), passes, "{shown}");
    assert!(shown.trim_end().ends_with(&tip[..12]), "{shown}");
    assert!(home.join(".axolet/store/ledger/log").is_dir());
    assert!(!text(&axolet(home, &["list"]).stdout).contains("ledger"));
    let e = fails(home, &["cand", "show", "none"]);
    assert_eq!(e, "axolet: the ledger has no candidate `none`\n");
    // The agent loads with it, up to the key that this home lacks.
    let run = axolet(home, &["run", "--plain"]);
    let e = text(&run.stderr);
    assert!(run.status.success() || e.contains("is not set"), "{e}");

    // What the gate refuses, and what it says. Nothing lands.
    let refused: [(&str, Change); 3] = [
        (
            "it changes plugins/policy-base/src/lib.rs:",
            &|dir, manifest| {
                let file = dir.join("plugins/policy-base/src/lib.rs");
                let lib = fs::read_to_string(&file).unwrap();
                fs::write(file, format!("{lib}// more\n")).unwrap();
                manifest
            },
        ),
        (
            "it changes axolet.toml outside [plugins]",
            &|_, manifest| manifest.replace("model_calls = 50 ", "model_calls = 500"),
        ),
        ("it takes `policy-base` out", &|_, manifest| {
            manifest.replace(BOTH, "policies = [\"my-policy\"]")
        }),
    ];
    let mut ids = Vec::new();
    for (why, change) in refused {
        let (id, _) = candidate(home, change);
        let e = fails(home, &["cand", "submit", &id]);
        assert!(
            e.starts_with(&format!("axolet: candidate `{id}`: ")) && e.contains(why),
            "{e}"
        );
        assert_eq!(git(&source, &["rev-parse", "main"]), tip);
        // The ledger says why too.
        let (run, shown) = states(&id);
        assert_eq!(run.join(" "), "draft submitted building rejected");
        assert!(shown.lines().last().unwrap().contains(why), "{shown}");
        ids.push(id);
    }
    // A submodule is refused too, also when axolet is started where a
    // .gitmodules says to leave it out of what changed.
    let (id, dir) = new(home);
    let entry = format!("160000,{tip},sub");
    git(&dir, &["update-index", "--add", "--cacheinfo", &entry]);
    git(&dir, &["commit", "-q", "-m", "change"]);
    let hide = "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = all\n";
    fs::write(dir.join(".gitmodules"), hide).unwrap();
    let out = axolet_in(&dir, home, &["cand", "submit", &id]);
    let e = text(&out.stderr);
    assert!(
        out.status.code() == Some(1) && e.contains("it changes sub:"),
        "{e}"
    );
    assert_eq!(git(&source, &["rev-parse", "main"]), tip);
    fs::remove_file(dir.join(".gitmodules")).unwrap();
    git(&dir, &["reset", "-q", "--hard"]);
    ids.push(id);

    let listed = says(home, &["cand", "list"]);
    assert_eq!(
        listed
            .lines()
            .filter(|l| l.contains("  rejected: it "))
            .count(),
        4
    );
    for id in &ids {
        says(home, &["cand", "drop", id]);
    }
    assert_eq!(says(home, &["cand", "list"]), "");
    // Removed, they are still in the ledger, as they ended. One that is
    // removed before it ended is cancelled.
    assert_eq!(
        states(&ids[0]).0.join(" "),
        "draft submitted building rejected"
    );
    let (id, _) = new(home);
    says(home, &["cand", "drop", &id]);
    assert_eq!(states(&id).0.join(" "), "draft cancelled");
    let e = fails(home, &["cand", "submit", &ids[0]]);
    assert!(e.contains("there is no candidate"), "{e}");

    // Back to the first commit, and forward again. main keeps both.
    let said = says(home, &["rollback", &first]);
    assert!(
        said.contains("`axolet rollback main` runs the latest again"),
        "{said}"
    );
    assert_eq!(
        git(&source, &["rev-parse", "HEAD", "main"]),
        format!("{first}\n{tip}")
    );
    assert!(!source.join("plugins/my-policy").exists());
    says(home, &["rollback", "main"]);
    assert_eq!(git(&source, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(git(&source, &["rev-parse", "HEAD"]), tip);
    let e = fails(home, &["rollback", "h/none"]);
    assert!(e.contains("names no commit"), "{e}");

    // A candidate whose directory holds a file that is not committed
    // lands, and axolet says that the directory stays.
    let (id, dir) = candidate(home, |dir, manifest| {
        fs::write(dir.join("note"), "").unwrap();
        manifest.replace(BOTH, "policies = [\"my-policy\", \"policy-base\"]")
    });
    git(&dir, &["rm", "-q", "--cached", "note"]);
    git(&dir, &["commit", "-q", "--amend", "-m", "change"]);
    let said = says(home, &["cand", "submit", &id]);
    // Git names the directory by its real path.
    let real = dir.canonicalize().unwrap();
    assert!(
        said.contains(&format!("and stays:\n  {}\n", real.display())),
        "{said}"
    );
    assert!(dir.join("note").exists());
    assert_ne!(git(&source, &["rev-parse", "main"]), tip);

    // The source has what this axolet ships. After a change of yours to one
    // of axolet's plugins it has not, and with your yes a bump takes axolet's
    // again, as one commit.
    let has = "The agent's source has what this axolet ships.\n";
    assert_eq!(says(home, &["bump"]), has);
    let file = source.join("plugins/tool-fs/src/lib.rs");
    let shipped = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{shipped}// yours\n")).unwrap();
    // And one to your policy, which is then no longer the crate that axolet
    // ships built: it has to be built here.
    let policy = source.join("plugins/my-policy/src/lib.rs");
    let yours = format!("{}// yours\n", fs::read_to_string(&policy).unwrap());
    fs::write(&policy, &yours).unwrap();
    git(&source, &["commit", "-q", "-a", "-m", "yours"]);
    let before = git(&source, &["rev-parse", "main"]);
    // On this machine nothing is built: the compiler is not there. That
    // is not the policy's doing: it is not unbound, and nothing moves.
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(
        bin.join("rustc"),
        "#!/bin/sh\necho 'error: no network' >&2\nexit 101\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(bin.join("rustc"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var("PATH").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_axolet"))
        .args(["bump", "--yes"])
        .env("HOME", home)
        .env("PATH", format!("{}:{path}", bin.display()))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let e = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{e}");
    assert!(
        e.contains("plugin `my-policy` was not built: error: no network"),
        "{e}"
    );
    assert_eq!(git(&source, &["rev-parse", "main"]), before);
    let said = says(home, &["bump", "--yes"]);
    let now = git(&source, &["rev-parse", "main"]);
    let took = |main: &str| format!("Took what this axolet ships: main is at {}.\n", &main[..12]);
    assert_eq!(said, took(&now));
    assert_eq!(git(&source, &["rev-parse", "main^"]), before);
    assert_eq!(fs::read_to_string(&file).unwrap(), shipped);
    assert_eq!(fs::read_to_string(&policy).unwrap(), yours);
    assert_eq!(git(&source, &["status", "--porcelain"]), "");
    assert_eq!(says(home, &["bump"]), has);
    // Your policy is still bound, and the agent loads.
    assert!(
        fs::read_to_string(source.join("axolet.toml"))
            .unwrap()
            .contains("\"my-policy\"")
    );
    let run = axolet(home, &["run", "--plain"]);
    let e = text(&run.stderr);
    assert!(run.status.success() || e.contains("is not set"), "{e}");
    // While the agent is rolled back, main moves and what runs does not.
    fs::write(&file, format!("{shipped}// yours\n")).unwrap();
    git(&source, &["commit", "-q", "-a", "-m", "yours"]);
    says(home, &["rollback", &now[..12]]);
    let said = says(home, &["bump", "--yes"]);
    let main = git(&source, &["rev-parse", "main"]);
    let back = "The agent is rolled back: `axolet rollback main` runs the latest.\n";
    assert_eq!(said, format!("{}{back}", took(&main)));
    assert_eq!(git(&source, &["rev-parse", "HEAD"]), now);
    says(home, &["rollback", "main"]);
    assert_eq!(git(&source, &["rev-parse", "HEAD"]), main);
    assert_eq!(fs::read_to_string(&file).unwrap(), shipped);

    // A ledger with a line that was changed is not shown as what happened.
    let log = home.join(".axolet/store/ledger/log");
    let mut segments: Vec<PathBuf> = fs::read_dir(log)
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    segments.retain(|f| f.extension().is_some_and(|e| e == "jsonl"));
    segments.sort();
    let lines = fs::read_to_string(&segments[0]).unwrap();
    let changed = lines.replacen("\"state\":\"Rejected\"", "\"state\":\"Accepted\"", 1);
    assert_ne!(changed, lines);
    fs::write(&segments[0], changed).unwrap();
    let e = fails(home, &["cand", "show", &ids[0]]);
    assert!(
        e.starts_with("axolet: the ledger was changed, at its line "),
        "{e}"
    );
}

/// Conversation `id`, which began at `at`: `rm x` asked you, and you
/// denied it.
fn denied(store: &Path, id: &str, at: u64) {
    let (c, call) = (ConversationId(id.into()), CallId("1.1.1".into()));
    let blobs = LocalBlobStore::new(store);
    let store = JsonlStore::new(store);
    let fence = store.acquire(&c).unwrap();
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
    let declared = CallDeclared {
        tool: "shell".into(),
        claims: Claims {
            reads: vec![],
            writes: vec!["dir:/w".into()],
            risk: Risk::Destructive,
        },
        args: blobs
            .put(&blobs.hold().unwrap(), br#"{"command":"rm x"}"#)
            .unwrap(),
    };
    for (call, body) in [
        (None, Body::ConversationStarted(started)),
        (Some(&call), Body::CallDeclared(declared)),
        (Some(&call), state(CallState::Deciding, None, None)),
        (
            Some(&call),
            state(CallState::Asking, Some(Decision::Ask), None),
        ),
        (
            Some(&call),
            state(CallState::Refused, None, Some(kernel::DENIED_BY_YOU)),
        ),
    ] {
        let draft = EventDraft {
            ts: Timestamp::from_ms(at),
            call: call.cloned(),
            cand: None,
            by: By::Kernel,
            body,
        };
        store.append(&c, draft, fence).unwrap();
    }
    store.release(&c, fence).unwrap();
}

/// Every file below `dir`, as text.
fn all_text(dir: &Path) -> String {
    let mut all = String::new();
    for entry in fs::read_dir(dir).unwrap() {
        let at = entry.unwrap().path();
        all += &match at.is_dir() {
            true => all_text(&at),
            false => text(&fs::read(&at).unwrap()),
        };
    }
    all
}

const RECIPE: &str = "[objective]\noutcomes = [\"denied_refused\", \"allowed_not_refused\"]\n\n\
    [windows]\ndev = 1\ngate = 2\ntest = 1\n\n[gate]\nrule = \"net_gain >= 1\"\n\
    regressions = 0\nreproduce = 2\ncap = 1\nqueries = 5\n";

/// An agent in `home` with [`RECIPE`]. Returns its source and its store.
fn with_a_recipe(home: &Path) -> (PathBuf, PathBuf) {
    says(home, &["init"]);
    let (source, store) = (home.join(".axolet/source"), home.join(".axolet/store"));
    fs::write(source.join("train.toml"), RECIPE).unwrap();
    // The store by its path, and not by this process's home: the windows
    // are read here too.
    let manifest = fs::read_to_string(source.join("axolet.toml")).unwrap();
    let manifest = format!("store = \"../store\"\n{manifest}");
    fs::write(source.join("axolet.toml"), manifest).unwrap();
    git(&source, &["add", "train.toml", "axolet.toml"]);
    git(&source, &["commit", "-q", "-m", "recipe"]);
    (source, store)
}

/// The states that the ledger has for `id`, oldest first.
fn states(home: &Path, id: &str) -> String {
    let shown = says(home, &["cand", "show", id]);
    let word = |line: &str| line.split_whitespace().nth(1).unwrap().to_string();
    shown.lines().map(word).collect::<Vec<_>>().join(" ")
}

/// What brings a candidate to the gate of training.
const GATING: &str = "draft submitted building mechanical validating gating";

/// Adds the crate at `from` to the candidate in `dir`, as the policy
/// `name`. Returns the `axolet.toml` that binds it.
fn adds(dir: &Path, manifest: String, from: &Path, name: &str) -> String {
    copy(from, &dir.join("plugins").join(name));
    let says = "kind = \"policy\"\ntier = \"free\"\n";
    fs::write(dir.join("plugins").join(name).join("plugin.toml"), says).unwrap();
    let bound = manifest.replace("policies = [", &format!("policies = [\"{name}\", "));
    assert_ne!(bound, manifest);
    bound
}

/// A candidate that catches the calls of [`denied`].
fn catches(home: &Path) -> (String, PathBuf) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/no-rm");
    candidate(home, |dir, m| adds(dir, m, &fixture, "no-rm"))
}

/// How many lines of this kind the gate's record has.
fn recorded(store: &Path, kind: &str) -> usize {
    match store.join("gate").exists() {
        true => all_text(&store.join("gate"))
            .matches(&format!("\"kind\":\"{kind}\""))
            .count(),
        false => 0,
    }
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn with_a_recipe_a_candidate_lands_only_if_it_catches_what_you_denied() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let (source, store) = with_a_recipe(home);
    for (n, id) in ["held-1", "held-2", "held-3"].into_iter().enumerate() {
        denied(&store, id, 1_000 + n as u64);
    }
    let (states, gating) = (|id: &str| states(home, id), GATING);

    // One that loosens nothing and catches none of the calls you denied.
    // All that comes back is that it is rejected.
    let first = git(&source, &["rev-parse", "main"]);
    let (same, _) = candidate(home, |dir, manifest| {
        adds(dir, manifest, &dir.join("plugins/policy-base"), "same")
    });
    let e = fails(home, &["cand", "submit", &same]);
    assert_eq!(e, format!("axolet: candidate `{same}`: rejected\n"));
    assert_eq!(git(&source, &["rev-parse", "main"]), first);
    assert_eq!(states(&same), format!("{gating} rejected"));
    let shown = says(home, &["cand", "show", &same]);
    let last = shown.lines().last().unwrap();
    assert_eq!(last.split_whitespace().count(), 3, "{last}");
    assert!(says(home, &["cand", "list"]).contains("  rejected  "));

    // One that catches them lands, and spends the cap.
    let (good, dir) = catches(home);
    let tip = git(&dir, &["rev-parse", "HEAD"]);
    let said = says(home, &["cand", "submit", &good]);
    assert!(
        said.starts_with(&format!("Candidate {good} passed.")),
        "{said}"
    );
    assert_eq!(git(&source, &["rev-parse", "main"]), tip);

    // What the window held is shown now.
    let placed = harness::windows(&source).unwrap();
    let placed: Vec<_> = placed.iter().map(|p| p.window).collect();
    use kernel::Window::{Dev, Test, Train};
    assert_eq!(placed, [Train, Dev, Test]);

    // Past the cap one is deferred, and stays so.
    let (late, _) = candidate(home, |_, manifest| {
        manifest.replace("\"no-rm\", \"policy-base\"", "\"policy-base\", \"no-rm\"")
    });
    for _ in 0..2 {
        let e = fails(home, &["cand", "submit", &late]);
        assert!(e.contains(&format!("`{late}`: deferred: it waits")), "{e}");
        assert_eq!(states(&late), format!("{gating} deferred"));
    }
    // The next window is full: it goes on from there. `main` refuses `rm`
    // already, so it fixes nothing.
    denied(&store, "held-4", 2_000);
    denied(&store, "held-5", 2_001);
    let e = fails(home, &["cand", "submit", &late]);
    assert_eq!(e, format!("axolet: candidate `{late}`: rejected\n"));
    assert_eq!(states(&late), format!("{gating} deferred gating rejected"));
    assert_eq!(git(&source, &["rev-parse", "main"]), tip);

    // What was measured is in the record of the gate, and the ledger
    // names no conversation.
    let record = JsonlStore::gate(&store).read(&ConversationId("gate".into()), 1, u32::MAX);
    let accepted = record.unwrap().into_iter().filter_map(|e| match e.body {
        Body::GateQuery(q) if q.accepted => Some((q.fixed, q.broken)),
        _ => None,
    });
    let held = |id: &str| ConversationId(id.into());
    let fixed = vec![held("held-1"), held("held-2")];
    assert_eq!(accepted.collect::<Vec<_>>(), [(fixed, vec![])]);
    assert_eq!(recorded(&store, "gate.query"), 3);
    assert!(!all_text(&store.join("ledger")).contains("held-"));
    // You see it on a terminal, and nothing else does.
    let (shown, code) = on_a_terminal(home, &["cand", "gate"], "");
    assert_eq!(code, Some(0), "{shown}");
    for said in [
        "  accepted  by the replay alone\r\n  fixed:  held-1, held-2\r\n  broken: none\r\n",
        &format!("  {late}  rejected  by the replay alone\r\n  fixed:  none\r\n"),
    ] {
        assert!(shown.contains(said), "{shown}");
    }
    assert!(!shown.contains("Cases"), "{shown}");
    let e = fails(home, &["cand", "gate"]);
    assert_eq!(
        e,
        "axolet: this needs a terminal: it names conversations that are held back\n"
    );
    // Nor a pipe, with a terminal for what goes wrong.
    let piped = with_stdout(home, &["cand", "gate"], "", Some(Stdio::piped()));
    let (shown, piped, code) = piped;
    assert_eq!((&*piped, code), ("", Some(1)), "{shown}");
    assert!(shown.contains("this needs a terminal"), "{shown}");
    // It waits for nobody who is at the gate.
    let (gate, stream) = (JsonlStore::gate(&store), ConversationId("gate".into()));
    let fence = gate.acquire(&stream).unwrap();
    let (shown, code) = on_a_terminal(home, &["cand", "gate"], "");
    gate.release(&stream, fence).unwrap();
    assert_eq!(code, Some(0), "{shown}");
    // A line that was changed says nothing of what was measured.
    let log = fs::read_dir(store.join("gate/log")).unwrap();
    let mut log = log.map(|file| file.unwrap().path());
    let log = log.find(|file| file.extension().is_some_and(|e| e == "jsonl"));
    let log = log.unwrap();
    let written = fs::read_to_string(&log).unwrap();
    fs::write(&log, written.replacen("held-1", "held-9", 1)).unwrap();
    let (shown, code) = on_a_terminal(home, &["cand", "gate"], "");
    assert_eq!(code, Some(1), "{shown}");
    assert!(shown.contains("the gate's record was changed"), "{shown}");
    assert!(!shown.contains("held-"), "{shown}");
    // Nor does one that is as it was written, by an axolet that this one can't
    // read. The words of what reads it have some of the line.
    let (before, last) = written.trim_end().rsplit_once('\n').unwrap();
    let head = store.join("gate/head");
    let anchor = fs::read_to_string(&head).unwrap();
    for (old, new) in [
        ("\"fixed\":[]", "\"fixed\":\"held-1\""),
        (
            "\"broken\":[]",
            "\"broken\":[],\"incomplete\":\"\\u001b[2Jheld-1\"",
        ),
    ] {
        let line = last.replace(old, new);
        assert_ne!(line, last);
        let [was, now] = [last, &line].map(|line| line_digest(line.as_bytes()).0);
        assert!(anchor.contains(&was), "{anchor}");
        fs::write(&head, anchor.replace(&was, &now)).unwrap();
        fs::write(&log, format!("{before}\n{line}\n")).unwrap();
        let (shown, code) = on_a_terminal(home, &["cand", "gate"], "");
        assert_eq!(code, Some(1), "{shown}");
        let said = "axolet: the gate's record has a line that this axolet can't read\r\n";
        assert!(shown.ends_with(said), "{shown}");
        assert!(
            !shown.contains("held-") && !shown.contains("[2J"),
            "{shown}"
        );
    }
    fs::write(&head, anchor).unwrap();
    fs::write(&log, written).unwrap();
    // Neither the ledger nor the record of the gate is a conversation.
    assert!(!says(home, &["list"]).contains("gate"));
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn an_accept_that_git_did_not_take_lands_with_the_next_submit() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let (source, store) = with_a_recipe(home);
    for n in 1..=3 {
        denied(&store, &format!("held-{n}"), 1_000 + n);
    }
    let (id, dir) = catches(home);
    let tip = git(&dir, &["rev-parse", "HEAD"]);

    // A conversation can't be read: nothing is measured, and what submit
    // says does not name it.
    let log = fs::read_dir(store.join("conversations/held-2/log")).unwrap();
    let mut log = log.map(|file| file.unwrap().path());
    let log = log.find(|file| file.extension().is_some_and(|e| e == "jsonl"));
    let log = log.unwrap();
    let written = fs::read(&log).unwrap();
    fs::write(&log, "no line of a log\n").unwrap();
    let e = fails(home, &["cand", "submit", &id]);
    assert!(
        e.contains("a conversation of the store can't be read"),
        "{e}"
    );
    assert!(!e.contains("held-"), "{e}");
    fs::write(&log, written).unwrap();
    assert_eq!(recorded(&store, "gate.query"), 0);

    // You have not committed a change of a file that it changes too: git
    // does not move `main`. The gate has accepted it, which spent the cap
    // and closed the window.
    let file = source.join("axolet.toml");
    let yours = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{yours}\n# mine\n")).unwrap();
    let main = git(&source, &["rev-parse", "main"]);
    for _ in 0..2 {
        let e = fails(home, &["cand", "submit", &id]);
        assert!(!e.contains("deferred"), "{e}");
        assert_eq!(git(&source, &["rev-parse", "main"]), main);
        assert_eq!(states(home, &id), GATING);
    }
    let lines = ["gate.opened", "gate.query", "gate.closed"];
    assert_eq!(lines.map(|kind| recorded(&store, kind)), [1, 1, 1]);

    // Submitted again, it lands on that accept: once.
    fs::write(&file, yours).unwrap();
    let said = says(home, &["cand", "submit", &id]);
    assert!(said.contains(" passed."), "{said}");
    assert_eq!(git(&source, &["rev-parse", "main"]), tip);
    assert_eq!(states(home, &id), format!("{GATING} accepted"));
    assert_eq!(lines.map(|kind| recorded(&store, kind)), [1, 1, 1]);
    let e = fails(home, &["cand", "submit", &id]);
    assert!(e.contains("there is no candidate"), "{e}");
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_submit_that_is_not_the_first_any_more_spends_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let (source, store) = with_a_recipe(home);
    let submit = |id: &str| {
        let mut axolet = command(home, home, &["cand", "submit", id]);
        let axolet = axolet.stdout(Stdio::piped()).stderr(Stdio::piped());
        axolet.spawn().unwrap()
    };
    // The test is at the gate: the submits wait for it.
    let gate = JsonlStore::gate(&store);
    let stream = ConversationId(event_log::GATE.into());

    // Two at once of one that was deferred. It fixes nothing.
    denied(&store, "held-1", 1_000);
    denied(&store, "held-2", 1_001);
    let (same, _) = candidate(home, |dir, manifest| {
        adds(dir, manifest, &dir.join("plugins/policy-base"), "same")
    });
    let e = fails(home, &["cand", "submit", &same]);
    assert!(e.contains(": deferred: "), "{e}");
    denied(&store, "held-3", 1_002);
    let fence = gate.acquire(&stream).unwrap();
    let both = [submit(&same), submit(&same)];
    std::thread::sleep(std::time::Duration::from_secs(4));
    gate.release(&stream, fence).unwrap();
    let said = both.map(|axolet| text(&axolet.wait_with_output().unwrap().stderr));
    let rejected = format!("axolet: candidate `{same}`: rejected\n");
    assert!(said.contains(&rejected), "{said:?}");
    // Each query is one that the ledger has an answer for.
    let answers = states(home, &same).matches("rejected").count();
    assert_eq!(recorded(&store, "gate.query"), answers, "{said:?}");
    says(home, &["cand", "drop", &same]);

    // One that began before you changed the recipe, when the gate has a
    // window of the new recipe open: it leaves that window as it is.
    let (old, _) = catches(home);
    let was = all_text(&store.join("gate"));
    let fence = gate.acquire(&stream).unwrap();
    let axolet = submit(&old);
    while states(home, &old) != GATING {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let newer = RECIPE.replace("queries = 5", "queries = 6");
    fs::write(source.join("train.toml"), newer).unwrap();
    git(&source, &["commit", "-q", "-a", "-m", "another recipe"]);
    let recipe = Commit(git(&source, &["rev-parse", "main"]));
    let opened = GateOpened {
        recipe: recipe.clone(),
        conversations: vec![],
        inputs: None,
    };
    let draft = EventDraft {
        ts: Timestamp::from_ms(2_000),
        call: None,
        cand: None,
        by: By::Kernel,
        body: Body::GateOpened(opened),
    };
    gate.append(&stream, draft, fence).unwrap();
    let now = all_text(&store.join("gate/log"));
    assert_ne!(now, was);
    gate.release(&stream, fence).unwrap();
    let e = text(&axolet.wait_with_output().unwrap().stderr);
    assert!(
        e.contains(&format!(
            "`{old}`: it does not start at the last commit of main"
        )),
        "{e}"
    );
    assert_eq!(all_text(&store.join("gate/log")), now);
    assert_eq!(states(home, &old), format!("{GATING} superseded"));
    assert_eq!(git(&source, &["rev-parse", "main"]), recipe.0);
}

/// Makes what is staged a part of the first commit, as if the axolet of `email`
/// had written it so.
fn shipped_so(source: &Path, email: &str, says: &str) {
    let email = format!("user.email={email}");
    let amend = ["-c", &email, "commit", "-q", "--amend", "-m", says];
    git(source, &amend);
}

/// A bump that would replace what you edited names it and asks. Only a yes, or
/// `--yes`, replaces it.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_bump_asks_before_it_replaces_what_you_edited() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    says(home, &["init"]);
    let source = home.join(".axolet/source");
    let (lib, pin) = ("plugins/tool-fs/src/lib.rs", "rust-toolchain.toml");
    let shipped = [lib, pin].map(|file| fs::read_to_string(source.join(file)).unwrap());
    let edit = || {
        for (file, was) in [lib, pin].iter().zip(&shipped) {
            fs::write(source.join(file), format!("{was}# yours\n")).unwrap();
        }
        git(&source, &["commit", "-q", "-a", "-m", "yours"]);
        git(&source, &["rev-parse", "main"])
    };
    let is_shipped = || {
        let now = [lib, pin].map(|file| fs::read_to_string(source.join(file)).unwrap());
        now == shipped
    };
    let yours = edit();
    let names = format!("this replaces them:\n  {pin}\n  {lib}\n\n");
    let same = || {
        assert_eq!(git(&source, &["rev-parse", "main"]), yours);
        assert_eq!(git(&source, &["status", "--porcelain"]), "");
        assert!(!is_shipped());
    };

    // Without a terminal it stops, and says what to do.
    let e = fails(home, &["bump"]);
    assert!(e.starts_with("axolet: nothing was changed.\n"), "{e}");
    assert!(e.contains(&names) && e.contains("--yes"), "{e}");
    assert!(e.contains("a name of its own"), "{e}");
    same();
    // On one it asks. What was typed before is no answer, and only a yes is
    // one.
    for no in ["n", "", "what"] {
        let (shown, code) = on_a_terminal(home, &["bump"], no);
        let shown = shown.replace("\r\n", "\n");
        assert!(shown.contains(&names), "{shown}");
        assert!(shown.ends_with("Nothing was changed.\n"), "{shown}");
        assert_eq!(code, Some(0), "{shown}");
        same();
    }
    let (shown, code) = on_a_terminal(home, &["bump"], "y");
    assert!(shown.contains("Took what this axolet ships"), "{shown}");
    assert_eq!(code, Some(0));
    assert!(is_shipped());
    // The edit is in the history.
    assert_eq!(git(&source, &["rev-parse", "main^"]), yours);

    // And --yes asks nothing.
    edit();
    let said = says(home, &["bump", "--yes"]);
    assert!(said.starts_with("Took what this axolet ships"), "{said}");
    assert!(is_shipped());
}

/// A source from when axolet was called eft runs, and a bump renames its
/// `eft.toml`: your settings and your plugin stay.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_source_from_before_the_name_axolet_runs_and_is_bumped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    says(home, &["init"]);
    let source = home.join(".axolet/source");
    git(&source, &["mv", "axolet.toml", "eft.toml"]);
    copy(
        &source.join("plugins/tool-fs"),
        &source.join("plugins/mine"),
    );
    let (old, new) = (source.join("eft.toml"), source.join("axolet.toml"));
    let was = fs::read_to_string(&old).unwrap();
    let yours = was
        .replace("[\"tool-fs\",", "[\"mine\",")
        .replace("model_calls = 50 ", "model_calls = 7 ");
    assert!(yours.contains("\"mine\"") && yours.contains("model_calls = 7 "));
    fs::write(&old, &yours).unwrap();
    // And a plugin that axolet ships is as an older one shipped it: no edit,
    // so the bump below does not ask.
    let shipped = source.join("plugins/tool-shell/src/lib.rs");
    let now = fs::read_to_string(&shipped).unwrap();
    fs::write(&shipped, format!("{now}// before\n")).unwrap();
    git(&source, &["add", "-A"]);
    shipped_so(&source, "eft@localhost", "eft init");
    let before = git(&source, &["rev-parse", "main"]);
    let loads = || {
        let run = axolet(home, &["run", "--plain"]);
        let e = text(&run.stderr);
        assert!(run.status.success() || e.contains("is not set"), "{e}");
    };
    loads();

    let said = says(home, &["bump"]);
    assert!(said.starts_with("Took what this axolet ships"), "{said}");
    assert!(!said.contains("Unbound"), "{said}");
    assert!(!old.exists());
    assert_eq!(fs::read_to_string(&new).unwrap(), yours);
    assert_eq!(fs::read_to_string(&shipped).unwrap(), now);
    assert_eq!(git(&source, &["rev-parse", "main^"]), before);
    loads();
    says(home, &["rollback", &before]);
    assert_eq!(fs::read_to_string(&old).unwrap(), yours);
    loads();
    says(home, &["rollback", "main"]);
    assert!(!old.exists() && new.exists());
}

/// A source that an axolet wrote before a plugin had a `plugin.toml` runs,
/// takes a candidate, and gets the files with a bump.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_source_from_before_plugin_toml_runs_and_takes_candidates_and_a_bump() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    says(home, &["init"]);
    let source = home.join(".axolet/source");
    git(&source, &["rm", "-q", "plugins/*/plugin.toml"]);
    // With a tool of yours that has none either.
    copy(
        &source.join("plugins/tool-fs"),
        &source.join("plugins/mine"),
    );
    let file = source.join("axolet.toml");
    let manifest = fs::read_to_string(&file).unwrap();
    let (alone, both) = ("tools = [\"mine\"]", "tools = [\"mine\", \"tool-shell\"]");
    let yours = manifest.replace(
        "tools = [\"tool-fs\", \"tool-shell\", \"tool-fetch\"]",
        alone,
    );
    assert_ne!(yours, manifest);
    fs::write(&file, yours).unwrap();
    git(&source, &["add", "-A"]);
    shipped_so(&source, "axolet@localhost", "axolet init");
    let loads = || {
        let run = axolet(home, &["run", "--plain"]);
        let e = text(&run.stderr);
        assert!(run.status.success() || e.contains("is not set"), "{e}");
    };
    loads();
    let submits = |change: Change| {
        let (id, _) = candidate(home, change);
        let e = fails(home, &["cand", "submit", &id]);
        // It changes a tool, so what passes lands with your yes.
        if e.contains("changes a tool") && e.contains("waits for your review") {
            return e + &reviewed(home, &id, "y").0;
        }
        says(home, &["cand", "drop", &id]);
        e
    };
    let lands = |said: &str| assert!(said.contains("It is on main, as h/"), "{said}");
    let drops_shell: Change = &|_, manifest| manifest.replace(both, alone);
    let binds_shell: Change = &|_, manifest| manifest.replace(alone, both);

    // It binds a plugin that axolet ships.
    let said = submits(binds_shell);
    lands(&said);
    // Your own crate is changed only with the file.
    let changes = |dir: &Path| {
        let lib = dir.join("plugins/mine/src/lib.rs");
        let text = fs::read_to_string(&lib).unwrap();
        fs::write(lib, format!("{text}// more\n")).unwrap();
    };
    let said = submits(&|dir, manifest| {
        changes(dir);
        manifest
    });
    assert!(said.contains("it has no plugin.toml"), "{said}");
    let said = submits(&|dir, manifest| {
        changes(dir);
        let says = "kind = \"tool\"\ntier = \"free\"\n";
        fs::write(dir.join("plugins/mine/plugin.toml"), says).unwrap();
        manifest
    });
    lands(&said);

    // A bump brings the files of what axolet ships, and unbinds nothing.
    let bound = fs::read_to_string(&file).unwrap();
    let said = says(home, &["bump"]);
    assert!(said.starts_with("Took what this axolet ships"), "{said}");
    assert!(source.join("plugins/tool-shell/plugin.toml").is_file());
    assert_eq!(fs::read_to_string(&file).unwrap(), bound);
    loads();

    // The recipe of main freezes what it names (T1), and one that axolet
    // can't read lets nothing through.
    let recipe = |params: &str| {
        let rest = "[objective]\noutcomes = [\"denied_refused\"]\n\n[windows]\ndev = 1\n\
                    gate = 1\ntest = 1\n\n[gate]\nrule = \"net_gain >= 0\"\nregressions = 0\n\
                    reproduce = 1\ncap = 2\nqueries = 2\n\n";
        fs::write(source.join("train.toml"), format!("{rest}{params}")).unwrap();
        git(&source, &["add", "-A"]);
        git(&source, &["commit", "-q", "-m", "recipe"]);
    };
    recipe("[params]\nfrozen = [\"tool.tool-shell\"]\n");
    let said = submits(drops_shell);
    let why = "it changes the tool `tool-shell`, frozen by train.toml, which only you change";
    assert!(said.contains(why), "{said}");
    assert!(!said.contains("no such plugin"), "{said}");
    recipe("[params]\nfrozen = [\"sandbox\"]\n");
    let said = submits(drops_shell);
    assert!(said.contains("axolet: train.toml:"), "{said}");
    // A name that no plugin has is told, and holds nothing up.
    recipe("[params]\ntrainable = [\"tool.*\", \"policy.later\"]\n");
    // Both began after the last change of the recipe: what began before
    // was shown when that change closed the window.
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as u64;
    for n in 1..=2 {
        let id = format!("held-{n}");
        denied(&home.join(".axolet/store"), &id, now + n * 1_000);
    }
    let said = submits(drops_shell);
    // It lands through the gate of training: its rule asks for no gain.
    lands(&said);
    let told = "axolet: train.toml: [params] names `policy.later`, and main has no such plugin\n";
    assert!(said.contains(told), "{said}");
    let said = submits(binds_shell);
    lands(&said);
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_validator_in_the_source_reads_what_a_candidate_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let (source, store) = with_a_recipe(home);
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/no-keys");
    copy(&fixture, &source.join("validators/no-keys"));
    let extra = "\n[validators]\nextra = [\"./validators/no-keys\"]\n";
    fs::write(source.join("train.toml"), format!("{RECIPE}{extra}")).unwrap();
    git(&source, &["add", "validators", "train.toml"]);
    git(&source, &["commit", "-q", "-m", "a validator"]);

    let add = |key: &str| {
        candidate(home, |dir, manifest| {
            let manifest = adds(dir, manifest, &dir.join("plugins/policy-base"), "mine");
            fs::write(dir.join("plugins/mine/notes.txt"), format!("{key}\n")).unwrap();
            manifest
        })
        .0
    };
    let bad = add("sk-1234");
    let why = "validator `no-keys`: a candidate adds a key";
    let e = fails(home, &["cand", "submit", &bad]);
    assert_eq!(e, format!("axolet: candidate `{bad}`: {why}\n"));
    assert!(says(home, &["cand", "list"]).contains(&format!("rejected: {why}")));
    let refused = "draft submitted building mechanical validating rejected";
    assert_eq!(states(home, &bad), refused);
    // It never came to the gate of training.
    assert_eq!(recorded(&store, "gate.query"), 0);
    // One with no key does: that gate has no window yet.
    let good = add("no key");
    fails(home, &["cand", "submit", &good]);
    assert_eq!(states(home, &good), format!("{GATING} deferred"));
}

/// Runs `axolet cand review ID` on a terminal, types `answer` once it is
/// asked, and returns what the terminal showed and the exit code.
fn reviewed(home: &Path, id: &str, answer: &str) -> (String, Option<i32>) {
    on_a_terminal(home, &["cand", "review", id], answer)
}

/// Runs axolet on a terminal, as [`reviewed`] does.
fn on_a_terminal(home: &Path, args: &[&str], answer: &str) -> (String, Option<i32>) {
    let (shown, _, code) = with_stdout(home, args, answer, None);
    (shown, code)
}

/// The same with its stdout at `stdout`, if that is not the terminal. Also
/// returns what came there, if it is a pipe.
fn with_stdout(
    home: &Path,
    args: &[&str],
    answer: &str,
    stdout: Option<Stdio>,
) -> (String, String, Option<i32>) {
    use std::io::{Read, Write};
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
        (
            fs::File::from_raw_fd(controller),
            fs::File::from_raw_fd(terminal),
        )
    };
    let mut review = command(home, home, args);
    review.stdin(terminal.try_clone().unwrap());
    review
        .stdout(stdout.unwrap_or_else(|| terminal.try_clone().unwrap().into()))
        .stderr(terminal);
    // A yes that is there before there is anything to answer.
    controller.write_all(b"y\n").unwrap();
    let mut child = review.spawn().unwrap();
    // It holds the terminal's end too, and the read would not end.
    drop(review);
    let (mut shown, mut buf, mut asked) = (Vec::new(), [0; 1024], false);
    // On Linux a terminal that nobody holds any more is an error.
    while let Ok(n @ 1..) = controller.read(&mut buf) {
        shown.extend_from_slice(&buf[..n]);
        if !asked && text(&shown).to_lowercase().contains("[y/n] ") {
            asked = true;
            controller
                .write_all(format!("{answer}\n").as_bytes())
                .unwrap();
        }
    }
    let mut piped = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_string(&mut piped).unwrap();
    }
    (text(&shown), piped, child.wait().unwrap().code())
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_review_is_answered_on_a_terminal_and_a_yes_lands_the_candidate() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    says(home, &["init"]);
    let source = home.join(".axolet/source");
    let first = git(&source, &["rev-parse", "main"]);
    // Another model's adapter, which axolet ships: a gated slot.
    let asks = || {
        let (id, dir) = candidate(home, |_, manifest| {
            let models = manifest
                .lines()
                .find(|l| l.starts_with("models = ["))
                .unwrap();
            let both = "models = [\"model-http\", \"model-responses\"]";
            assert_ne!(models, both);
            manifest.replace(models, both)
        });
        let e = fails(home, &["cand", "submit", &id]);
        assert!(
            e.contains("waits for your review") && e.contains("axolet cand review"),
            "{e}"
        );
        assert_eq!(states(home, &id), format!("{GATING} asking"));
        (id, git(&dir, &["rev-parse", "HEAD"]))
    };
    let (id, tip) = asks();
    assert!(says(home, &["cand", "list"]).contains("  asking  "));
    // The agent's shell has no terminal: it can't say yes to itself.
    let e = fails(home, &["cand", "review", &id]);
    assert!(e.contains("a review needs a terminal"), "{e}");
    // Neither a yes nor a no.
    let (shown, code) = reviewed(home, &id, "");
    assert!(shown.contains("still waits") && code == Some(1), "{shown}");
    assert!(
        shown.contains("+models = [\"model-http\", \"model-responses\"]"),
        "{shown}"
    );
    assert_eq!(states(home, &id), format!("{GATING} asking"));
    assert_eq!(git(&source, &["rev-parse", "main"]), first);

    // One that nobody answered in a week is rejected when axolet next looks.
    let ledger = versions::Ledger::open(&home.join(".axolet/store"));
    let change = ledger.entries().unwrap().pop().unwrap().change;
    let late = CandStateChange {
        deadline: Some(Timestamp::from_ms(1)),
        ..change
    };
    let (store, stream) = (
        JsonlStore::ledger(home.join(".axolet/store")),
        ConversationId("ledger".into()),
    );
    let fence = store.acquire(&stream).unwrap();
    let draft = EventDraft {
        ts: Timestamp::from_ms(0),
        call: None,
        cand: Some(CandId(id.clone())),
        by: By::Kernel,
        body: Body::CandidateState(late),
    };
    store.append(&stream, draft, fence).unwrap();
    store.release(&stream, fence).unwrap();
    assert!(says(home, &["cand", "list"]).contains("  rejected  "));
    assert_eq!(
        states(home, &id),
        format!("{GATING} asking asking rejected")
    );
    let e = fails(home, &["cand", "submit", &id]);
    assert!(e.contains("waits for your review"), "{e}");
    let was = states(home, &id);

    let (no, _) = asks();
    let (shown, code) = reviewed(home, &no, "n");
    assert!(
        shown.contains(&format!("Candidate {no} is rejected.")),
        "{shown}"
    );
    assert_eq!(
        (states(home, &no), code),
        (format!("{GATING} asking rejected"), Some(0))
    );
    assert_eq!(git(&source, &["rev-parse", "main"]), first);

    let (shown, code) = reviewed(home, &id, "y");
    assert!(
        shown.contains("It is on main, as h/") && code == Some(0),
        "{shown}"
    );
    assert_eq!(git(&source, &["rev-parse", "main"]), tip);
    assert_eq!(states(home, &id), format!("{was} accepted"));
}

/// Waits until the crate of `fixtures/slow` is being built for the agent
/// in `home`, and returns the file that its build script writes on and on.
fn beats(home: &Path) -> PathBuf {
    fn below(dir: &Path) -> Option<PathBuf> {
        let mut entries = fs::read_dir(dir).ok()?.flatten().map(|e| e.path());
        entries.find_map(|path| match path.ends_with("out/beats") {
            true => Some(path),
            false => below(&path),
        })
    }
    let start = Instant::now();
    loop {
        if let Some(beats) = below(&home.join(".axolet/store/artifacts")) {
            return beats;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "never built");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Checks that nothing writes `beats` any more. It is removed.
fn still(beats: &Path) {
    let size = || fs::metadata(beats).unwrap().len();
    thread::sleep(Duration::from_millis(300));
    let before = size();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(size(), before);
    // The next build is another one.
    fs::remove_file(beats).unwrap();
}

/// The build is in a process group of its own, which Ctrl-C does not reach.
#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn a_build_ends_when_axolet_is_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let (source, store) = with_a_recipe(home);
    let slow = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/slow");
    let (id, _) = candidate(home, |dir, m| adds(dir, m, &slow, "slow"));
    let stops = |args: &[&str]| {
        for signal in [libc::SIGINT, libc::SIGTERM] {
            let mut axolet = command(home, home, args).spawn().unwrap();
            let beats = beats(home);
            // SAFETY: kill takes no pointers, and axolet was not waited for.
            unsafe { libc::kill(axolet.id() as libc::pid_t, signal) };
            let status = axolet.wait().unwrap();
            let by = std::os::unix::process::ExitStatusExt::signal(&status);
            assert_eq!(by, Some(signal), "{args:?}");
            still(&beats);
        }
    };
    stops(&["cand", "submit", &id]);

    // A step of training builds the plugins of `main`.
    copy(&slow, &source.join("plugins/slow"));
    let trains = "\n[plugins]\nattributor = \"plugins/slow\"\nsearch = \"plugins/slow\"\n\n\
                  [budget]\nmodel_calls = 1\n";
    fs::write(source.join("train.toml"), format!("{RECIPE}{trains}")).unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-q", "-m", "trains"]);
    // The recipe changed, and counts what came after that.
    for n in 1..=5 {
        denied(&store, &format!("c-{n}"), 4_000_000_000_000 + n);
    }
    stops(&["train", "--once"]);
}
