//! What axolet does with a provider that is a program and does not do what it
//! should: every answer is bounded and looked at, the error says what is
//! wrong, and nothing is left on this machine. `tests/providers.rs` has the
//! tests of one that does.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, Instant, SystemTime};

use gateway::{
    CUT, Command, ExecReport, External, File, GatewayError, Provider, Secret, Workspace,
    WorkspaceSpec, clear_left, digest,
};
use serde_json::{Value, json};

const IMAGE: &str = "oci:a@sha256:0123456789012345678901234567890123456789012345678901234567890123";
const HELLO: &str = r#"{"hello": {"protocol": 1, "version": "v 1", "platform": "linux/amd64"}}"#;
const OPENED: &str = r#"{"opened": {"memory_mb": 64, "life_s": 100}}"#;
const STILL: &str = r#"{"still": {}}"#;
const STARTED: &str = r#"{"started": {}}"#;
const ENDED: &str = r#"{"ended": {"exit_code": 0, "left_out": 0}}"#;
const END: &str = r#"{"end": {}}"#;
const KEY: &str = "k3y-\"of the service\"";

/// A program that says `says`, and where all of it is.
struct Played {
    _tmp: tempfile::TempDir,
    at: PathBuf,
    provider: External,
}

/// Lines, but for `hang`, `die` and `wait`.
fn lines(all: &[&str]) -> Value {
    let line = |s: &&str| match *s {
        "hang" | "die" | "wait" => s.to_string(),
        s => format!("{s}\n"),
    };
    all.iter().map(line).collect()
}

impl Played {
    /// With these in the place of the answers that are right.
    fn new(says: &[(&str, Value)]) -> Played {
        let tmp = tempfile::tempdir().unwrap();
        let at = fs::canonicalize(tmp.path()).unwrap();
        let mut all = json!({
            "hello": lines(&[HELLO]), "open": lines(&[OPENED]),
            "put": lines(&[r#"{"done": {}}"#]), "exec": lines(&[STARTED, ENDED, END]),
            "remove": lines(&[r#"{"removed": {}}"#]),
        });
        for (what, says) in says {
            all[what] = says.clone();
        }
        let mut python = process::Command::new("sh");
        let python = python.args(["-c", "command -v python3"]).output();
        let python = python.unwrap().stdout;
        let text = include_str!("played.py")
            .replace(
                "/usr/bin/env python3",
                String::from_utf8(python).unwrap().trim(),
            )
            .replace("@LOG@", at.join("log").to_str().unwrap())
            .replace("@SAYS@", &all.to_string());
        fs::write(at.join("text"), &text).unwrap();
        // By another process, as in `tests/providers.rs`.
        let mut install = process::Command::new("install");
        install
            .args(["-m", "755"])
            .args([at.join("text"), at.join("program")]);
        assert!(install.status().unwrap().success());
        let secrets = vec![("service".into(), Secret::new(KEY))];
        let (program, hash) = (at.join("program"), digest(text.as_bytes()));
        let mut provider = External::new("p", program, hash, secrets, at.join("workspaces"));
        provider.answers = Duration::from_secs(3);
        Played {
            _tmp: tmp,
            at,
            provider,
        }
    }

    fn open(&self, files: &[File]) -> Result<Box<dyn Workspace>, GatewayError> {
        self.provider.open(&WorkspaceSpec {
            files,
            under: &[],
            runtime: IMAGE,
            memory_mb: 64,
            seconds: 60,
        })
    }

    /// Where the workspaces are.
    fn away(&self) -> PathBuf {
        fs::read_link(self.at.join("workspaces")).unwrap()
    }

    /// What is left there but for the lock of all.
    fn left(&self) -> Vec<String> {
        let all = fs::read_dir(self.away()).unwrap();
        let all = all.map(|e| e.unwrap().file_name().into_string().unwrap());
        all.filter(|name| name != "lock").collect()
    }

    /// What the program was told.
    fn told(&self) -> Vec<Value> {
        let log = fs::read_to_string(self.at.join("log")).unwrap();
        log.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

impl Drop for Played {
    fn drop(&mut self) {
        if let Ok(away) = fs::read_link(self.at.join("workspaces")) {
            fs::remove_dir_all(away).unwrap();
        }
    }
}

fn file(path: &str, text: &str) -> File {
    File {
        path: path.into(),
        data: text.into(),
        executable: false,
        modified: None,
    }
}

fn exec(ws: &dyn Workspace, time: Duration) -> Result<ExecReport, GatewayError> {
    let cmd = Command {
        argv: vec!["cmd".into()],
        cwd: ws.dir().into(),
        stdin: b"in".to_vec(),
        secrets: Vec::new(),
    };
    let until = Instant::now() + time;
    let stop = || (Instant::now() >= until).then(|| "its time is up".to_string());
    ws.exec(&cmd, &kernel::undeclared(), &[], &stop, &|_, _| {})
}

const LONG: Duration = Duration::from_secs(60);

/// When what a program gives back was changed.
const CHANGED: u64 = 1_700_000_000_123_456_789;

fn entry(path: &str, data: &str) -> String {
    let size = data.len();
    let file = json!({"path": path, "mode": 0o4755, "mtime_ns": CHANGED, "size": size});
    format!("{}\n{data}", json!({ "file": file }))
}

/// Each step can go wrong, and axolet says how. No workspace is left, also if
/// the one who should remove it is the one that failed.
#[test]
#[ignore = "needs Python"]
fn what_does_not_answer_or_talks_rubbish_opens_nothing() {
    let long = format!("{}\n", "x".repeat(100_000));
    let cases = [
        ("hello", lines(&["hang"]), "does not answer in time"),
        ("hello", lines(&["die"]), "it ended. it died"),
        ("hello", lines(&["hello"]), "no message"),
        ("hello", json!(["{\"hello\""]), "in time"),
        ("hello", json!([long]), "more than 64 KiB"),
        (
            "hello",
            lines(&[&HELLO.replace("\"protocol\": 1", "\"protocol\": 2")]),
            "version 2 of the protocol",
        ),
        (
            "hello",
            lines(&[&HELLO.replace("v 1", "\\u001b[2J")]),
            "plain text",
        ),
        ("hello", lines(&[OPENED]), "no `hello`"),
        ("open", lines(&["hang"]), "in time"),
        ("open", lines(&["die"]), "it died"),
        (
            "open",
            lines(&[r#"{"error": {"text": "no room"}}"#]),
            "no room",
        ),
        (
            "open",
            lines(&[&OPENED.replace("64", "65")]),
            "65 MiB and 100 s, not to 64 MiB and 60 to 1260 s",
        ),
        // It would end before the run does.
        ("open", lines(&[&OPENED.replace("100", "59")]), "and 59 s"),
        ("open", lines(&[STILL, "hang"]), "in time"),
        ("open", lines(&[&OPENED.replace("100", "9999")]), "9999 s"),
        ("open", lines(&[STARTED]), "no `opened`"),
    ];
    for (step, says, why) in cases {
        let mut played = Played::new(&[(step, says.clone())]);
        played.provider.answers =
            Duration::from_millis(match why.contains("time") && step == "open" {
                // It has twice as long for that.
                true => 700,
                false => 3000,
            });
        let asked = Instant::now();
        let e = played.open(&[file("a", "1")]).err().unwrap().to_string();
        // Long before all the time that it may take if it goes on saying so.
        assert!(asked.elapsed() < Duration::from_secs(30), "{step} {says}");
        assert!(
            e.contains("the provider `p`: ") && e.contains(why),
            "{step} {says}: {e}"
        );
        assert!(e.len() < 700 && !e.contains(char::is_control), "{e:?}");
        match step {
            // It was told nothing, not even the key.
            "hello" => {
                assert!(played.told().iter().all(|t| t.get("open").is_none()));
                assert!(!played.at.join("workspaces").exists());
                assert!(played.provider.version().is_err());
            }
            _ => {
                assert_eq!(played.left(), [""; 0], "{step} {says}");
                assert!(played.told().last().unwrap().get("remove").is_some());
            }
        }
    }

    // It can't be removed: no file stays, and the lock says so to the next.
    let played = Played::new(&[("remove", lines(&["die"]))]);
    let ws = played.open(&[file("a", "1")]).unwrap();
    let e = ws.close().unwrap_err().to_string();
    assert!(e.contains("it died"), "{e}");
    let left = played.left();
    assert!(left.len() == 1 && left[0].ends_with(".lock"), "{left:?}");
}

/// What comes back is taken as a whole or not at all, and after an answer that
/// is wrong nothing runs there.
#[test]
#[ignore = "needs Python"]
fn what_a_program_gives_back_stays_in_the_workspace() {
    let ended = |entries: &str| json!([format!("{STARTED}\n{ENDED}\n"), entries]);
    let one = |path: &str| ended(&format!("{}{END}\n", entry(path, "x")));
    let huge = json!({"file": {"path": "b", "mode": 0, "mtime_ns": 0, "size": 300 << 20}});
    let same = |path: &str| ended(&format!("{}\n{END}\n", json!({"same": {"path": path}})));
    let deep = format!("{}\n", json!({"dir": {"path": "x/y"}}));
    let cases = [
        (one("../b"), "`../b` is no path in a workspace"),
        (one("/tmp/b"), "no path"),
        (one("b/../../c"), "no path"),
        (one("./b"), "no path"),
        (one("b//c"), "no path"),
        (one(""), "no path"),
        (one("no/b"), "`no/b` can't be made here"),
        (ended(&deep), "`x/y` can't be made here"),
        (same("b"), "a `same` that is no file here"),
        (same("d"), "a `same`"),
        (same("../a"), "a `same`"),
        (
            ended("{\"link\": {\"path\": \"b\", \"to\": \"/\"}}\n"),
            "no message",
        ),
        (ended("{\"gone\": {\"path\": \"a\"}}\n"), "no message"),
        (ended(&format!("{ENDED}\n")), "no entry of a workspace"),
        (
            ended(&format!("{huge}\n")),
            "more than 256 MiB or 100,000 files",
        ),
        (
            ended(&json!({"file": {"path": "b", "mode": 0, "mtime_ns": 0, "size": 9}}).to_string()),
            "in time",
        ),
        (lines(&[STARTED, ENDED, "die"]), "it died"),
        (lines(&[STARTED, "die"]), "it died"),
        (lines(&[STARTED, END]), "no `ended`"),
        (lines(&[ENDED]), "no `started`"),
        (lines(&["hang"]), "in time"),
        (
            lines(&[STARTED, r#"{"out": {"stream": 3, "size": 1}}"#]),
            "no stream",
        ),
        (
            lines(&[STARTED, r#"{"out": {"stream": 1, "size": 99999999}}"#]),
            "more than 64 KiB",
        ),
    ];
    for (says, why) in cases {
        let mut played = Played::new(&[("exec", says.clone())]);
        if why == "in time" {
            played.provider.answers = Duration::from_millis(700);
        }
        let ws = played.open(&[file("a", "1"), file("d/e", "2")]).unwrap();
        let e = exec(&*ws, LONG).unwrap_err().to_string();
        assert!(e.contains(why), "{says}: {e}");
        // Not even a part of it is there.
        let mut here: Vec<_> = fs::read_dir(ws.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        here.sort();
        assert_eq!(here, ["a", "d"], "{says}");
        assert_eq!(fs::read(Path::new(ws.dir()).join("a")).unwrap(), b"1");
        // What is here is not what the command left, so nobody grades it.
        match ws.left() {
            Ok(None) => assert!(why.contains("256 MiB"), "{says}"),
            Ok(Some(_)) => panic!("{says}"),
            Err(left) => assert_eq!(left.to_string(), e),
        }
        let asked = played.told().len();
        assert_eq!(exec(&*ws, LONG).unwrap_err().to_string(), e);
        assert_eq!(played.told().len(), asked);
        ws.close().unwrap();
        assert_eq!(played.left(), [""; 0], "{says}");
    }
    // Many small ones.
    let dirs: String = (0..100_001)
        .map(|n| format!("{{\"dir\": {{\"path\": \"{n}\"}}}}\n"))
        .collect();
    let played = Played::new(&[("exec", ended(&dirs))]);
    let ws = played.open(&[]).unwrap();
    let e = exec(&*ws, LONG).unwrap_err().to_string();
    assert!(e.contains("100,000 files"), "{e}");
    assert!(matches!(ws.left(), Ok(None)));
    // One that is still the same counts too, though its bytes don't come.
    let rest = json!({"file": {"path": "b", "mode": 0, "mtime_ns": 0, "size": 256 << 20}});
    let both = format!("{}\n{rest}\n", json!({"same": {"path": "a"}}));
    let mut played = Played::new(&[("exec", ended(&both))]);
    played.provider.answers = Duration::from_millis(700);
    let ws = played.open(&[file("a", "1")]).unwrap();
    let e = exec(&*ws, LONG).unwrap_err().to_string();
    assert!(e.contains("more than 256 MiB"), "{e}");
}

/// A file that comes back has its own bytes, mode and age. A `same` one is the
/// one that is here.
#[test]
#[ignore = "needs Python"]
fn what_is_right_is_taken() {
    let same = json!({"same": {"path": "a"}});
    let entries = format!(
        "{same}\n{{\"dir\": {{\"path\": \"d\"}}}}\n{}{END}\n",
        entry("d/b", "x\ny")
    );
    let says = json!([
        format!("{STARTED}\n"),
        "{\"out\": {\"stream\": 2, \"size\": 3}}\nerr",
        "{\"ended\": {\"exit_code\": 7, \"left_out\": 2}}\n",
        entries
    ]);
    let played = Played::new(&[("exec", says)]);
    let a = File {
        modified: Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(CHANGED - 1)),
        ..file("a", "1")
    };
    let ws = played.open(&[a, file("c", "2")]).unwrap();
    let ran = exec(&*ws, LONG).unwrap();
    assert_eq!(
        (ran.exit_code, &ran.stdout[..], &ran.stderr[..]),
        (7, &b""[..], &b"err"[..])
    );
    let mut left = ws.left().unwrap().unwrap();
    left.sort_by(|a, b| a.path.cmp(&b.path));
    // Each side has the time that the other said, however long it took.
    let at = |ns| Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(ns));
    assert_eq!(left[1].modified, at(CHANGED));
    let told = played.told();
    let of = |what: &str| told.iter().find_map(|t| t.get(what)).unwrap().clone();
    let sent = of("file")["mtime_ns"].as_u64();
    assert_eq!(left[0].modified, at(sent.unwrap()));
    assert_eq!(sent, Some(CHANGED - 1));
    left.iter_mut().for_each(|f| f.modified = None);
    let b = File {
        executable: true,
        ..file("d/b", "x\ny")
    };
    assert_eq!((left, ws.says()), (vec![file("a", "1"), b], odd(2)));
    // Not one that runs as another user.
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(Path::new(ws.dir()).join("d/b"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7777, 0o755);

    // The next command gets what changed here since, and that alone.
    fs::write(Path::new(ws.dir()).join("a"), "new").unwrap();
    fs::remove_dir_all(Path::new(ws.dir()).join("d")).unwrap();
    let before = played.told().len();
    let _ = exec(&*ws, LONG);
    let told = &played.told()[before..];
    assert_eq!(told[0], json!({"put": {"data": ""}}));
    assert_eq!(told[1], json!({"gone": {"path": "d", "data": ""}}));
    let a = &told[2]["file"];
    assert_eq!((&a["path"], &a["data"]), (&json!("a"), &json!("new")));
    assert!(a["mtime_ns"].as_u64() > Some(CHANGED));
    assert!(told[3].get("end").is_some() && told[4].get("exec").is_some());
}

fn odd(n: u64) -> Vec<String> {
    let what = "links or odd names that were not brought back, so no test sees them";
    vec![format!("{n} {what}")]
}

/// A command can make files that can't be here, and give one any time. That
/// ends no run: it could hide so that it failed.
#[test]
#[ignore = "needs Python"]
fn what_can_not_be_here_is_left_out_and_counted() {
    let at = |path: &str, ns: Value| {
        let file = json!({"path": path, "mode": 0o644, "mtime_ns": ns, "size": 1});
        format!("{}\nx", json!({ "file": file }))
    };
    let (long, dir) = ("n".repeat(300), |path: &str| json!({"dir": {"path": path}}));
    // As two names that this file system does not tell apart: the first stays.
    let all = [
        at("b", json!(-5)),
        at("b", json!(1)),
        at("late", json!(1e30)),
        at("start", json!(0)),
        at(&long, json!(1)),
        format!("{}\n", dir("b")),
        at("b/in", json!(1)),
        format!("{}\n", dir(&format!("{long}d"))),
        at(&format!("{long}d/in"), json!(1)),
        at("last", json!(7)),
    ];
    let says = |entries: &str| json!([format!("{STARTED}\n{ENDED}\n{entries}{END}\n")]);
    let played = Played::new(&[("exec", says(&all.concat()))]);
    let ws = played.open(&[]).unwrap();
    assert_eq!(exec(&*ws, LONG).unwrap().exit_code, 0);
    let left = ws.left().unwrap().unwrap();
    let mut names: Vec<_> = left.iter().map(|f| &*f.path).collect();
    names.sort();
    assert_eq!(names, ["b", "last", "late", "start"]);
    let b = left.iter().find(|f| f.path == "b").unwrap();
    assert_eq!(b.modified, Some(SystemTime::UNIX_EPOCH));
    assert_eq!((ws.says(), ws.over()), (odd(6), None));

    // The program has it, and may call it the same, as any other.
    let same = format!("{}\n", json!({"same": {"path": long}}));
    let played = Played::new(&[("exec", says(&at(&long, json!(1)))), ("exec2", says(&same))]);
    let ws = played.open(&[]).unwrap();
    for _ in 0..3 {
        exec(&*ws, LONG).unwrap();
        assert_eq!(ws.says(), odd(1));
    }
}

/// It may take long to open one if it says so. What the machine there has is
/// said, but for what is as asked. A field that is not known is none's error.
#[test]
#[ignore = "needs Python"]
fn what_opens_slowly_says_so_and_what_it_got() {
    let opened = r#"{"opened": {"memory_mb": 32, "life_s": 60, "cpus": 0.5, "disk_mb": 9, "more": {"a": 1}}}"#;
    let hello = HELLO.replace("{\"protocol", "{\"more\": [1], \"protocol");
    let mut played = Played::new(&[
        ("hello", lines(&[&hello])),
        (
            "open",
            lines(&["wait", "wait", "wait", "wait", "wait", opened]),
        ),
    ]);
    // The five take longer than it may be silent.
    played.provider.answers = Duration::from_millis(1000);
    let ws = played.open(&[]).unwrap();
    let has = ["32 MiB of memory, not 64", "0.5 CPUs", "9 MiB of disk"];
    assert_eq!(ws.says(), has);
    let told = played.told();
    let open = told.iter().find_map(|t| t.get("open")).unwrap();
    assert_eq!(
        (&open["root"], &open["network"]),
        (&json!(false), &json!("none"))
    );
    ws.close().unwrap();
    let played = Played::new(&[]);
    assert_eq!(played.open(&[]).unwrap().says(), [""; 0]);
}

/// The files here go without the program. What is at the service is given up
/// once it can't live any more, and not before.
#[test]
#[ignore = "needs Python"]
fn what_was_left_goes_without_the_program() {
    let played = Played::new(&[("remove", lines(&["die"]))]);
    played.open(&[]).unwrap().close().unwrap_err();
    let (root, lock) = (played.at.join("workspaces"), played.left().concat());
    let halves = || {
        for name in ["run-1", "run-2"] {
            fs::write(root.join(format!("{name}.lock")), "9000").unwrap();
            for half in ["", ".new", ".old"] {
                fs::create_dir(root.join(format!("{name}{half}"))).unwrap();
            }
        }
    };
    let locks = || {
        let mut left = played.left();
        left.sort();
        left
    };
    let mut all = vec!["run-1.lock".into(), lock.clone(), "run-2.lock".into()];
    all.sort();
    halves();
    clear_left(&root, false).unwrap();
    assert_eq!(locks(), all);
    // Nor do they stay if the program is asked and is gone.
    fs::remove_file(played.at.join("program")).unwrap();
    halves();
    assert!(played.provider.clean().is_err());
    assert_eq!(locks(), all);

    let since = |name: &str, s| {
        let lock = fs::File::options()
            .write(true)
            .open(root.join(name))
            .unwrap();
        lock.set_modified(SystemTime::now() - Duration::from_secs(s))
            .unwrap();
    };
    // Its run, what it may live longer, and what it may take to open.
    let lives = 60 + 1200 + 90 * 3;
    since(&lock, lives - 30);
    since("run-1.lock", 9100);
    clear_left(&root, false).unwrap();
    assert_eq!(locks(), all);
    assert_eq!(clear_left(&root, true).unwrap(), ["run-1"]);
    all.retain(|name| name != "run-1.lock");
    assert_eq!(locks(), all);
    since(&lock, lives + 30);
    assert_eq!(clear_left(&root, true).unwrap().len(), 1);
    assert_eq!(locks(), ["run-2.lock"]);
}

/// Output is cut as that of any command, and one that can't be stopped is
/// given up.
#[test]
#[ignore = "needs Python"]
fn what_never_ends_is_stopped() {
    let some = format!(
        "{{\"out\": {{\"stream\": 1, \"size\": 65536}}}}\n{}",
        "x".repeat(65536)
    );
    let mut says = vec![format!("{STARTED}\n")];
    says.extend(vec![some; 130]);
    says.push(format!("{ENDED}\n{END}\n"));
    let played = Played::new(&[("exec", json!(says))]);
    let ran = exec(&*played.open(&[]).unwrap(), LONG).unwrap();
    assert_eq!(ran.stdout.len(), (8 << 20) + CUT.len());
    assert!(ran.stdout.ends_with(CUT.as_bytes()));

    let stops = lines(&[ENDED, END]);
    let played = Played::new(&[("exec", lines(&[STARTED])), ("stop", stops)]);
    let ws = played.open(&[]).unwrap();
    let e = exec(&*ws, Duration::from_millis(300))
        .unwrap_err()
        .to_string();
    assert_eq!(e, "failed: cmd was killed: its time is up");
    assert!(ws.left().is_ok());

    let played = Played::new(&[("exec", lines(&[STARTED, "hang"]))]);
    let ws = played.open(&[]).unwrap();
    let began = Instant::now();
    let e = exec(&*ws, Duration::from_millis(300))
        .unwrap_err()
        .to_string();
    assert!(e.contains("does not stop the command"), "{e}");
    assert!(began.elapsed() < Duration::from_secs(10));
    drop(ws);
    assert_eq!(played.left(), [""; 0]);
}

/// The key goes over the pipe alone, to open and to remove, and no text that
/// comes back has it, or anything that a terminal would act on.
#[test]
#[ignore = "needs Python"]
fn the_key_stays_between_axolet_and_the_program() {
    let error = json!({"error": {"text": format!("401: {KEY}\n\u{1b}]0;x\u{7}\u{202e}{}", "y".repeat(5000))}});
    let played = Played::new(&[(
        "open",
        lines(&[&error.to_string().replace('\u{202e}', "\\u202e")]),
    )]);
    let e = played.open(&[file("a", "1")]).err().unwrap().to_string();
    let words = e.strip_prefix("failed: the provider `p`: ").unwrap();
    assert!(words.starts_with("401: *** ]0;x yyy"), "{e:?}");
    assert_eq!(words.chars().count(), 503);
    // Nor what a command prints, which goes to the model.
    let size = KEY.len() + 1;
    let out = format!("{}\n{KEY}!", json!({"out": {"stream": 1, "size": size}}));
    let says = json!([format!("{STARTED}\n{out}{ENDED}\n{END}\n")]);
    let prints = Played::new(&[("exec", says)]);
    let ran = exec(&*prints.open(&[]).unwrap(), LONG).unwrap();
    assert_eq!(ran.stdout, b"***!");
    // As its last words too.
    let played = Played::new(&[("open", lines(&["die"])), ("why", json!(KEY))]);
    let e = played.open(&[]).err().unwrap().to_string();
    assert!(e.contains("it died: \"***\""), "{e}");

    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    for told in played.told() {
        let has = told.to_string().contains("k3y-");
        let asks = told.get("open").or(told.get("remove"));
        assert_eq!(has, asks.is_some(), "{told}");
        if let Some(asks) = asks {
            assert_eq!(asks["secrets"], json!({"service": KEY}));
        }
        if let Some(env) = told.get("env") {
            assert_eq!(told["argv"].as_array().unwrap().len(), 1);
            let names: Vec<_> = env.as_object().unwrap().keys().collect();
            let own = |name: &&&String| {
                !matches!(
                    name.as_str(),
                    "PATH"
                        | "HOME"
                        | "PWD"
                        | "LC_CTYPE"
                        | "__CF_USER_TEXT_ENCODING"
                        | "_"
                        | "SHLVL"
                )
            };
            assert_eq!(names.iter().filter(own).count(), 0, "{names:?}");
        }
    }
}

/// A program that changed is not started, and no more is a directory used that
/// is not yours alone.
#[test]
#[ignore = "needs Python"]
fn only_what_you_installed_is_started() {
    use std::os::unix::fs::PermissionsExt;
    let played = Played::new(&[]);
    assert_eq!(
        played.provider.version().unwrap(),
        format!("{} (v 1 linux/amd64)", env!("CARGO_PKG_VERSION"))
    );
    played.open(&[]).unwrap().close().unwrap();
    let away = played.away();
    fs::set_permissions(&away, fs::Permissions::from_mode(0o755)).unwrap();
    let e = played.open(&[]).err().unwrap().to_string();
    assert!(e.contains("no directory of yours alone"), "{e}");
    // The system may clean it up.
    fs::remove_dir_all(&away).unwrap();
    played.provider.clean().unwrap();
    played.open(&[]).unwrap().close().unwrap();
    assert_eq!(played.away(), away);

    let program = played.at.join("program");
    let mut text = fs::read_to_string(&program).unwrap();
    text.push('#');
    fs::write(&program, text).unwrap();
    let told = played.told().len();
    for e in [
        played.provider.version().unwrap_err(),
        played.open(&[]).err().unwrap(),
    ] {
        assert!(
            e.to_string().contains("not the one that you installed"),
            "{e}"
        );
    }
    assert_eq!(played.told().len(), told);
}
