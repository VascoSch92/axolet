//! A provider that is a program of its own: it opens the workspace of a fresh
//! run somewhere else, as at a service, and axolet talks to it over its stdin
//! and stdout. You install it, and nothing else can (docs/14).
//!
//! # The protocol, version 1
//!
//! A message is a line of JSON, an object with one key: what it is, with its
//! fields, as `{"done": {}}`. One that has a `size` is followed by as many raw
//! bytes. A message or a version that the other side does not know is an error. A
//! field is not: each side passes over those that it does not know, so that one
//! can be added. One program serves one workspace, and answers one message after
//! the other.
//!
//! | axolet says | the program answers |
//! |---|---|
//! | `hello {protocol}` | `hello {protocol, version, platform}`. It needs no secret and no connection for that |
//! | `open {name, dir, image, network: "none", root: false, memory_mb, life_s, secrets}` and entries | `still {}`, at least once a minute until it is done, and then `opened {memory_mb, life_s, cpus, disk_mb}`: what it holds the workspace to. The last two can be left out |
//! | `put {}` and entries | `done {}` |
//! | `exec {argv, cwd, size}` and its stdin | `started {}`, any `out {stream, size}`, `ended {exit_code, left_out}`, and entries |
//! | `stop {}`, while a command runs | the same `ended` and entries, soon |
//! | `remove {name, secrets}` | `removed {}`, also if there is none |
//!
//! Instead of any answer it may give `error {text}`, and is then done.
//!
//! The entries are `dir {path}`, `file {path, mode, mtime_ns, size}` and
//! `gone {path}`, which is a file or a directory with all in it, and then
//! `end {}`. A path is relative to the workspace, and a directory comes before
//! what is in it. A time is since 1970, by the clock of this machine. If the one
//! at the service is another, the program always adds the same difference, so
//! that the files keep their order and `make` can go by it. Those after `ended`
//! are all that is in the workspace, not what changed. There a `same {path}` is a
//! file as both sides last had it, and none is `gone`.
//!
//! What a program that is right does:
//!
//! - A command reaches no network. It is no root, can't become it, and owns the
//!   files. It sees the workspace at the path `dir`, and of what the commands
//!   before it wrote nothing else.
//! - The commands get no more memory than `memory_mb` together, however much the
//!   machine around them has.
//! - No workspace outlives its `life_s`, whatever happens here.
//! - Nothing that a command started runs once it has `ended`. If a signal ended
//!   it, its `exit_code` is 128 and the number of that.
//! - `stop` when no command runs is nothing: that one has just ended.
//! - What is no file and no directory is no entry: a link, a pipe, a socket. Nor
//!   is what has a name that is not UTF-8. `left_out` says how many those are, and
//!   the commands go on seeing them. A hard link is a file.
//! - A link at the path of an entry, or above it, is replaced and never followed.
//! - It says `same` only of a file that nothing wrote to. A command can set the
//!   time of one back, so the size and the time are not enough to tell.
//! - `remove` touches the workspace of that name alone.
//! - When its stdin ends, axolet is gone: it removes its workspace and ends.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, DirBuilder, Permissions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kernel::Capabilities;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use types::Claims;

use crate::container::image;
use crate::provider::{
    Dir, Provider, Reaped, Stuck, Workspace, WorkspaceSpec, all, clean, clear, clear_all, dead,
    inside, open, starts_in,
};
use crate::walk::{COPY_FILES, COPY_LIMIT};
use crate::{
    CUT, Command, ExecReport, File, GatewayError, OUTPUT_LIMIT, Out, POLL, Result, SandboxBackend,
    Secret, Stop, failed, kill_group, mask, mask_output,
};

/// The version of the protocol above.
const PROTOCOL: u32 = 1;

/// How long the program may take for an answer (W1), and how many times as long
/// to set up a workspace, for which a service may have to build an image, to say
/// that it is still at that, and to take or give the files.
const ANSWERS: Duration = Duration::from_secs(60);
const OPENS: u32 = 90;
const STILL: u32 = 2;
const COPIES: u32 = 10;

/// How much longer than its run a workspace may live, in seconds: its files are
/// copied meanwhile.
const LONGER: u32 = 1200;

/// The most bytes of a message of the program, of what it says of an error, and
/// of what is read at once of the bytes that follow a message.
const LINE: usize = 64 << 10;
/// The most characters that are shown of what it says.
const SHOWN: usize = 500;

const TOO_MUCH: &str = "the workspace holds more than 256 MiB or 100,000 files";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Hello {
        protocol: u32,
        version: String,
        platform: String,
    },
    Still {},
    Opened {
        memory_mb: u32,
        life_s: u32,
        cpus: Option<f64>,
        disk_mb: Option<u64>,
    },
    Done {},
    Started {},
    Out {
        stream: u8,
        size: u64,
    },
    Ended {
        exit_code: i32,
        left_out: u64,
    },
    Removed {},
    Error {
        text: String,
    },
    Dir {
        path: String,
    },
    File {
        path: String,
        mode: u32,
        /// A command can set any, so none is an error.
        mtime_ns: serde_json::Number,
        size: u64,
    },
    Same {
        path: String,
    },
    End {},
}

/// What the program gave: a message, some of the bytes that follow one, or why
/// there is no more.
enum Got {
    Said(Said),
    Bytes(Vec<u8>),
    Over(String),
}

/// Opens workspaces through a program that you installed.
#[derive(Clone)]
pub struct External {
    name: String,
    program: PathBuf,
    digest: String,
    secrets: Arc<Vec<(String, Secret)>>,
    /// Where its workspaces are: a link that leads out of here, see [`away`].
    root: PathBuf,
    /// The programs that serve a workspace of this axolet, by its name.
    running: Arc<Mutex<HashMap<String, i32>>>,
    /// How long it may take for an answer.
    pub answers: Duration,
}

/// A program that runs, and its answers.
struct Talk {
    of: External,
    child: Child,
    to: mpsc::Sender<Vec<u8>>,
    from: mpsc::Receiver<Got>,
    /// The start of what it wrote to stderr.
    errors: Arc<Mutex<Vec<u8>>>,
    version: String,
    /// It gave an `error`: it is there, and could not do it.
    refused: bool,
}

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The hash of a program, as `sha256:<hex>`.
pub fn digest(program: &[u8]) -> String {
    let hash = Sha256::digest(program);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

impl External {
    /// The provider that you call `name`: the `program` with the hash `digest`,
    /// as [`digest`] has it, which is told these secrets to open and to remove a
    /// workspace. Its workspaces are where the link `root` leads.
    pub fn new(
        name: &str,
        program: PathBuf,
        digest: String,
        secrets: Vec<(String, Secret)>,
        root: PathBuf,
    ) -> External {
        External {
            name: name.into(),
            program,
            digest,
            secrets: Arc::new(secrets),
            root,
            running: Arc::default(),
            answers: ANSWERS,
        }
    }

    fn no(&self, why: impl std::fmt::Display) -> GatewayError {
        failed(format!("the provider `{}`: {why}", self.name))
    }

    /// Words of the program: with none of its secrets, on one line, cut, and
    /// with nothing that could take over the terminal.
    fn words(&self, text: &[u8], cut: bool) -> String {
        let quoted = |s: &&str| serde_json::Value::from(*s).to_string();
        let values: Vec<_> = self.told().into_values().collect();
        let quoted: Vec<_> = values.iter().map(quoted).collect();
        let inner = quoted.iter().map(|q| &q[1..q.len() - 1]);
        let all: Vec<_> = values.iter().copied().chain(inner).collect();
        let text = mask(text, &all, cut);
        let text = String::from_utf8_lossy(&text);
        let odd = |c: char| {
            let turns = matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}');
            turns || c.is_control()
        };
        let plain = text.replace(odd, " ");
        let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        match plain.char_indices().nth(SHOWN) {
            Some((end, _)) => format!("{}...", &plain[..end]),
            None => plain,
        }
    }

    fn told(&self) -> BTreeMap<&str, &str> {
        let all = self.secrets.iter();
        all.map(|(name, value)| (&**name, value.expose())).collect()
    }

    /// Starts the program, if it is the one that you installed and can enforce
    /// all that a run needs. It gets nothing of your environment.
    fn start(&self) -> Result<Talk> {
        let bytes = fs::read(&self.program).map_err(|e| self.no(e))?;
        if digest(&bytes) != self.digest {
            let why = "its program is not the one that you installed. If you changed it, install \
                       it again";
            return Err(self.no(why));
        }
        let mut c = process::Command::new(&self.program);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/var/empty")
            .current_dir("/")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| self.no(e))?;
        let (to, messages) = mpsc::channel::<Vec<u8>>();
        let mut stdin = child.stdin.take().expect("stdin is piped");
        // It may read slowly, or never. It is waited for with the answer.
        thread::spawn(move || {
            messages
                .iter()
                .try_for_each(|bytes| stdin.write_all(&bytes))
        });
        // Few at once, so that a program can't fill the memory.
        let (says, from) = mpsc::sync_channel(4);
        let stdout = child.stdout.take().expect("stdout is piped");
        thread::spawn(move || read(stdout, &says));
        let errors = Arc::new(Mutex::new(Vec::new()));
        let (mut stderr, kept) = (child.stderr.take().expect("it is piped"), errors.clone());
        thread::spawn(move || {
            let mut some = [0; 8192];
            while let Ok(n @ 1..) = stderr.read(&mut some) {
                let mut kept = locked(&kept);
                let room = LINE - kept.len();
                kept.extend(&some[..n.min(room)]);
            }
        });
        let mut talk = Talk {
            of: self.clone(),
            child,
            to,
            from,
            errors,
            version: String::new(),
            refused: false,
        };
        talk.ask(json!({"hello": {"protocol": PROTOCOL}}));
        let Said::Hello {
            protocol,
            version,
            platform,
        } = talk.answer(1)?
        else {
            return Err(talk.odd("no `hello`"));
        };
        if protocol != PROTOCOL {
            let why = format!("it speaks version {protocol} of the protocol, not {PROTOCOL}");
            return Err(self.no(why));
        }
        // It becomes part of the plan.
        let plain = |text: &String| {
            let plain = |b: u8| b.is_ascii_graphic() || b == b' ';
            (1..=100).contains(&text.len()) && text.bytes().all(plain)
        };
        if ![&version, &platform].into_iter().all(plain) {
            return Err(talk.odd("a version that is no short plain text"));
        }
        talk.version = format!("{} ({version} {platform})", env!("CARGO_PKG_VERSION"));
        Ok(talk)
    }

    /// Ends the program that serves the workspace, and has a new one remove it.
    fn reap(&self, workspace: &str) -> Reaped {
        if let Some(group) = locked(&self.running).get(workspace) {
            // SAFETY: it takes no pointer. The program was not waited for yet,
            // so the group is its own.
            unsafe { libc::killpg(*group, libc::SIGKILL) };
        }
        // The files go in any case.
        let _ = clear_all(&self.root.join(workspace));
        let mut talk = self.start().map_err(Stuck::Engine)?;
        talk.ask(json!({"remove": {"name": workspace, "secrets": self.told()}}));
        match talk.answer(1) {
            Ok(Said::Removed {}) => Ok(()),
            Ok(_) => Err(Stuck::Engine(talk.odd("no `removed`"))),
            Err(e) if talk.refused => Err(Stuck::This(e)),
            Err(e) => Err(Stuck::Engine(e)),
        }
    }
}

/// Reads what a program says and gives it on, until it says what is no message
/// or nobody listens.
fn read(out: impl Read, to: &mpsc::SyncSender<Got>) {
    let mut out = BufReader::new(out);
    let mut next = || -> std::result::Result<(), String> {
        let mut line = Vec::new();
        let most = LINE as u64 + 1;
        let read = (&mut out).take(most).read_until(b'\n', &mut line);
        if read.map_err(|e| e.to_string())? == 0 {
            return Err("it ended".into());
        }
        if line.pop() != Some(b'\n') {
            return Err(match line.len() < LINE {
                true => "it ended within a message".into(),
                false => "it said a line of more than 64 KiB".into(),
            });
        }
        let said = serde_json::from_slice(&line);
        let said = said.map_err(|e| format!("it said what is no message: {e}"))?;
        let mut left = match &said {
            Said::Out { size, .. } | Said::File { size, .. } => *size,
            _ => 0,
        };
        let gone = |_| "nobody listens".to_string();
        to.send(Got::Said(said)).map_err(gone)?;
        while left > 0 {
            let mut some = vec![0; left.min(LINE as u64) as usize];
            let short = |_| "it ended within a message".to_string();
            out.read_exact(&mut some).map_err(short)?;
            left -= some.len() as u64;
            to.send(Got::Bytes(some)).map_err(gone)?;
        }
        Ok(())
    };
    let why = loop {
        if let Err(why) = next() {
            break why;
        }
    };
    let _ = to.send(Got::Over(why));
}

impl Talk {
    fn ask(&self, ask: Value) {
        // If it is gone, there is no answer either.
        let _ = self.to.send(format!("{ask}\n").into_bytes());
    }

    fn odd(&self, what: &str) -> GatewayError {
        self.of.no(format!("it broke the protocol: {what}"))
    }

    /// What it gives next, or nothing by `until`.
    fn got(&mut self, until: Instant) -> Result<Option<Got>> {
        let time = until.saturating_duration_since(Instant::now());
        let why = match self.from.recv_timeout(time) {
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
            Ok(Got::Said(Said::Error { text })) => {
                self.refused = true;
                return Err(self.of.no(self.of.words(text.as_bytes(), false)));
            }
            Ok(Got::Over(why)) => why,
            Err(_) => "it ended".into(),
            Ok(got) => return Ok(Some(got)),
        };
        // What it wrote to stderr comes on another way.
        thread::sleep(POLL * 5);
        let errors = locked(&self.errors).clone();
        let text = [why.as_bytes(), b". ", &errors].concat();
        Err(self.of.no(self.of.words(&text, errors.len() == LINE)))
    }

    fn within(&mut self, until: Instant) -> Result<Got> {
        let got = self.got(until)?;
        got.ok_or_else(|| self.of.no("it does not answer in time"))
    }

    fn message(&mut self, until: Instant) -> Result<Said> {
        match self.within(until)? {
            Got::Said(said) => Ok(said),
            _ => Err(self.odd("bytes that belong to nothing")),
        }
    }

    fn answer(&mut self, times: u32) -> Result<Said> {
        self.message(self.until(times))
    }

    /// When it has to be done with what may take `times` as long as an answer.
    fn until(&self, times: u32) -> Instant {
        Instant::now() + self.of.answers * times
    }

    /// The bytes that follow a message, each part given to `take`.
    fn bytes(
        &mut self,
        mut size: u64,
        until: Instant,
        take: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        while size > 0 {
            let Got::Bytes(some) = self.within(until)? else {
                return Err(self.odd("fewer bytes than it said"));
            };
            size -= some.len() as u64;
            take(&some)?;
        }
        Ok(())
    }

    /// Sends what is in `now` and not in `known`, and what is gone. A file that
    /// was changed since counts as changed now, which is after all that the
    /// commands wrote. Those of the start have their own times.
    fn send(&self, dir: &Path, known: &Known, now: &Known, start: bool) -> Result<()> {
        for (path, was) in known {
            let is = now.get(path).map(Option::is_some);
            // Not what is in one that is gone.
            let above = path.rsplit_once('/').map(|(above, _)| above);
            if is != Some(was.is_some()) && above.is_none_or(|above| now.get(above) == Some(&None))
            {
                self.ask(json!({"gone": {"path": path}}));
            }
        }
        let sent = SystemTime::now();
        for (path, is) in now.iter().filter(|(path, is)| known.get(*path) != Some(is)) {
            let Some(is) = is else {
                self.ask(json!({"dir": {"path": path}}));
                continue;
            };
            let at = |e: io::Error| failed(format!("the file `{path}`: {e}"));
            let data = fs::read(dir.join(path)).map_err(at)?;
            let modified = fs::metadata(dir.join(path)).and_then(|m| m.modified());
            let changed = if start { modified.map_err(at)? } else { sent };
            let (mode, size) = (is.mode, data.len());
            let file =
                json!({"path": path, "mode": mode, "mtime_ns": nanos(changed), "size": size});
            self.ask(json!({"file": file}));
            let _ = self.to.send(data);
        }
        self.ask(json!({"end": {}}));
        Ok(())
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        let group = self.child.id() as i32;
        locked(&self.of.running).retain(|_, running| *running != group);
        kill_group(&self.child);
        let _ = self.child.wait();
    }
}

/// Since 1970. A time before that is none.
fn nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

/// Whether a file with that name can't be here though it can be there: the name
/// is too long or none for this file system, or another differs from it only in
/// what this one does not tell apart, as `a` and `A`.
fn cant_be(e: &io::Error) -> bool {
    use io::ErrorKind::{AlreadyExists, InvalidFilename};
    let name = matches!(e.kind(), AlreadyExists | InvalidFilename);
    name || e.raw_os_error() == Some(libc::EILSEQ)
}

/// What both sides have, by path: a directory is `None`.
type Known = BTreeMap<String, Option<Stamp>>;

/// What changes if a file does.
#[derive(PartialEq, Eq)]
struct Stamp {
    inode: u64,
    changed: (i64, i64),
    size: u64,
    mode: u32,
}

/// All that is in the directory `dir`, but for links.
fn all_in(dir: &Path) -> Result<Known> {
    let mut all = Known::new();
    let mut dirs = vec![String::new()];
    while let Some(rel) = dirs.pop() {
        for entry in fs::read_dir(dir.join(&rel)).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let (path, about) = (format!("{rel}{name}"), entry.metadata().map_err(failed)?);
            if about.is_dir() {
                dirs.push(format!("{path}/"));
                all.insert(path, None);
            } else if about.is_file() {
                let stamp = Stamp {
                    inode: about.ino(),
                    changed: (about.ctime(), about.ctime_nsec()),
                    size: about.size(),
                    mode: about.mode() & 0o777,
                };
                all.insert(path, Some(stamp));
            }
        }
    }
    Ok(all)
}

/// How many workspaces are in `root`: those that are open, in any axolet, and
/// those that one left which was stopped.
pub fn workspaces(root: &Path) -> io::Result<[usize; 2]> {
    if !root.exists() {
        return Ok([0, 0]);
    }
    let entries = fs::read_dir(root)?.collect::<io::Result<Vec<_>>>()?;
    let locks = |e: &&fs::DirEntry| e.path().extension().is_some_and(|x| x == "lock");
    let (all, left) = (entries.iter().filter(locks).count(), dead(root)?.len());
    Ok([all - left.min(all), left])
}

/// Removes the files of the workspaces in `root` that a stopped axolet left. It
/// needs no program. With `over` it also forgets those whose longest life is
/// over, and returns their names: the program should have ended them by then.
pub fn clear_left(root: &Path, over: bool) -> Result<Vec<String>> {
    let mut given_up = Vec::new();
    if !root.exists() {
        return Ok(given_up);
    }
    let _turn = all(root)?;
    for (name, lock) in dead(root).map_err(failed)? {
        clear_all(&root.join(&name)).map_err(failed)?;
        let lives = fs::read_to_string(&lock).ok().and_then(|s| s.parse().ok());
        let made = fs::metadata(&lock).and_then(|is| is.modified());
        let age = made.map_or(Duration::ZERO, |at| at.elapsed().unwrap_or_default());
        if over && lives.is_some_and(|lives| age > Duration::from_secs(lives)) {
            fs::remove_file(&lock).map_err(failed)?;
            given_up.push(name);
        }
    }
    Ok(given_up)
}

/// Makes `link` lead to a directory in `/tmp` that is yours alone. The path of a
/// workspace goes to the service, and that of the store may have your name in
/// it.
fn away(link: &Path) -> Result<()> {
    let at = |e: io::Error| failed(format!("{}: {e}", link.display()));
    if fs::symlink_metadata(link).is_err() {
        fs::create_dir_all(link.parent().unwrap_or(link)).map_err(at)?;
        // Random: two at the same moment must not get the same one.
        let to = format!("/tmp/axolet-{:x}", RandomState::new().hash_one(0));
        match symlink(to, link) {
            // Another axolet was first.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            made => made.map_err(at)?,
        }
    }
    let to = fs::read_link(link).map_err(at)?;
    // The system may have cleaned it up.
    match DirBuilder::new().mode(0o700).create(&to) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        made => made.map_err(at)?,
    }
    let is = fs::symlink_metadata(&to).map_err(at)?;
    // SAFETY: it takes no pointer and can't fail.
    let you = unsafe { libc::geteuid() };
    if !is.is_dir() || is.uid() != you || is.mode() & 0o777 != 0o700 {
        let why = format!("{} is no directory of yours alone", to.display());
        return Err(failed(why));
    }
    Ok(())
}

impl Provider for External {
    fn version(&self) -> Result<String> {
        Ok(self.start()?.version.clone())
    }

    fn installed(&self) -> Option<(&str, &str)> {
        Some((&self.name, &self.digest))
    }

    /// One that can't has no version, so nothing runs with it.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            runs_programs: true,
            network_allowlist: false,
            resource_limits: true,
        }
    }

    fn takes(&self, runtime: &str) -> bool {
        image(runtime).is_some()
    }

    fn open(&self, spec: &WorkspaceSpec) -> Result<Box<dyn Workspace>> {
        let bad = || format!("the runtime `{}`: no digest pins an image", spec.runtime);
        let image = image(spec.runtime).ok_or_else(|| failed(bad()))?;
        // First: without it nothing could be removed again.
        let mut talk = self.start()?;
        away(&self.root)?;
        let of = self.clone();
        let dir = Dir::new(&self.root, spec, Arc::new(move |name, _| of.reap(name)))?;
        let life_s = spec.seconds.saturating_add(LONGER);
        // For whoever finds it if this axolet is stopped.
        let over = u64::from(life_s) + (self.answers * OPENS).as_secs();
        fs::write(format!("{}.lock", dir.path), over.to_string()).map_err(failed)?;
        let now = all_in(Path::new(&dir.path))?;
        {
            // Not once all are removed.
            let _open = open();
            locked(&self.running).insert(dir.name.clone(), talk.child.id() as i32);
            talk.ask(json!({"open": {
                "name": dir.name, "dir": dir.path, "image": image,
                "network": "none", "root": false,
                "memory_mb": spec.memory_mb, "life_s": life_s, "secrets": self.told(),
            }}));
        }
        talk.send(Path::new(&dir.path), &Known::new(), &now, true)?;
        let until = talk.until(OPENS);
        let said = loop {
            match talk.message(until.min(talk.until(STILL)))? {
                Said::Still {} => {}
                said => break said,
            }
        };
        let Said::Opened {
            memory_mb: held,
            life_s: lives,
            cpus,
            disk_mb,
        } = said
        else {
            return Err(talk.odd("no `opened`"));
        };
        let asked = spec.memory_mb;
        if !(1..=asked).contains(&held) || !(spec.seconds..=life_s).contains(&lives) {
            let why = format!(
                "it holds the workspace to {held} MiB and {lives} s, not to {asked} MiB and {} to \
                 {life_s} s",
                spec.seconds
            );
            return Err(self.no(why));
        }
        let mut says = Vec::new();
        if held < asked {
            says.push(format!("{held} MiB of memory, not {asked}"));
        }
        says.extend(cpus.map(|n| format!("{n} CPUs")));
        says.extend(disk_mb.map(|n| format!("{n} MiB of disk")));
        Ok(Box::new(Opened {
            state: Mutex::new(State {
                talk: Ok(talk),
                files: Files {
                    known: now,
                    ..Files::default()
                },
            }),
            says,
            dir,
        }))
    }

    fn clean(&self) -> Result<()> {
        clean(&self.root, &|name, _| self.reap(name))
    }
}

struct Opened {
    /// First, so that its program ends before the workspace is removed.
    state: Mutex<State>,
    dir: Dir,
    /// What it said of the machine, to show.
    says: Vec<String>,
}

struct State {
    talk: std::result::Result<Talk, Over>,
    files: Files,
}

#[derive(Default)]
struct Files {
    /// What both sides have.
    known: Known,
    /// What the program has and can't be here, by its name.
    odd: HashSet<String>,
    /// How many those are, with what the program left out.
    missing: u64,
}

/// Why nothing runs in a workspace any more, so that what is here is not what
/// the command left. `None` is that it left too much.
type Over = Option<GatewayError>;

impl Opened {
    /// Runs `cmd` on the files as they are here, and takes back what it left.
    /// The inner error is that it was stopped, and why.
    fn command(
        &self,
        talk: &mut Talk,
        files: &mut Files,
        cmd: &Command,
        stop: Stop,
    ) -> std::result::Result<Result<ExecReport>, Over> {
        let dir = Path::new(&self.dir.path);
        let now = all_in(dir)?;
        if now != files.known {
            talk.ask(json!({"put": {}}));
            talk.send(dir, &files.known, &now, false)?;
            let Said::Done {} = talk.answer(COPIES)? else {
                return Err(talk.odd("no `done`").into());
            };
            files.known = now;
        }
        let (argv, size) = (&cmd.argv, cmd.stdin.len());
        talk.ask(json!({"exec": {"argv": argv, "cwd": cmd.cwd, "size": size}}));
        let _ = talk.to.send(cmd.stdin.clone());
        let Said::Started {} = talk.answer(1)? else {
            return Err(talk.odd("no `started`").into());
        };
        let mut kept = [Vec::new(), Vec::new()];
        let mut stopped = None;
        let exit_code = loop {
            if stopped.is_none()
                && let Some(why) = stop()
            {
                talk.ask(json!({"stop": {}}));
                stopped = Some((why, talk.until(1)));
            }
            if stopped
                .as_ref()
                .is_some_and(|(_, late)| Instant::now() >= *late)
            {
                return Err(talk.of.no("it does not stop the command").into());
            }
            match talk.got(Instant::now() + POLL)? {
                None => {}
                Some(Got::Said(Said::Out { stream, size })) => {
                    let n = match stream {
                        1 => 0,
                        2 => 1,
                        _ => return Err(talk.odd("an `out` of no stream").into()),
                    };
                    if size > LINE as u64 {
                        return Err(talk.odd("an `out` of more than 64 KiB").into());
                    }
                    talk.bytes(size, talk.until(1), &mut |some| {
                        // There is more once it was cut.
                        let Some(room) = OUTPUT_LIMIT.checked_sub(kept[n].len()) else {
                            return Ok(());
                        };
                        let mut some = some.to_vec();
                        if some.len() > room {
                            some.truncate(room);
                            some.extend(CUT.as_bytes());
                        }
                        kept[n].extend(some);
                        Ok(())
                    })?;
                }
                Some(Got::Said(Said::Ended {
                    exit_code,
                    left_out,
                })) => {
                    files.missing = left_out;
                    break exit_code;
                }
                Some(_) => return Err(talk.odd("no `ended`").into()),
            }
        };
        self.take(talk, files)?;
        let secrets: Vec<_> = talk.of.told().into_values().collect();
        let [stdout, stderr] = kept.map(|kept| mask_output(&kept, &secrets));
        let report = ExecReport {
            exit_code,
            stdout,
            stderr,
        };
        let killed = |(why, _)| Err(failed(format!("{} was killed: {why}", cmd.argv[0])));
        Ok(stopped.map_or(Ok(report), killed))
    }

    /// Puts what the program has in the place of what is here, once all of it is
    /// there and right.
    fn take(&self, talk: &mut Talk, files: &mut Files) -> std::result::Result<(), Over> {
        // Of the last time: the program has them as this side does.
        let before = std::mem::take(&mut files.odd);
        let until = talk.until(COPIES);
        let dir = Path::new(&self.dir.path);
        let [new, old] = [".new", ".old"].map(|half| format!("{}{half}", self.dir.path));
        let [new, old] = [Path::new(&new), Path::new(&old)];
        fs::create_dir(new).map_err(failed)?;
        let (mut entries, mut size) = (0, 0u64);
        loop {
            let said = talk.message(until)?;
            let (path, bytes) = match &said {
                Said::End {} => break,
                Said::Dir { path } => (path, 0),
                Said::File { path, size, .. } => (path, *size),
                Said::Same { path } => match files.known.get(path) {
                    Some(Some(file)) => (path, file.size),
                    _ if before.contains(path) => (path, 0),
                    _ => return Err(talk.odd("a `same` that is no file here").into()),
                },
                _ => return Err(talk.odd("no entry of a workspace").into()),
            };
            entries += 1;
            size = size.saturating_add(bytes);
            if entries > COPY_FILES || size > COPY_LIMIT {
                return Err(None);
            }
            // `a//b` and `a/./b` are `a/b` too.
            let plain = Path::new(path).components().collect::<PathBuf>();
            let to = inside(new, path)
                .ok()
                .filter(|_| plain.as_os_str() == &**path);
            let shown = talk.of.words(path.as_bytes(), false);
            let to = to.ok_or_else(|| talk.odd(&format!("`{shown}` is no path in a workspace")))?;
            let above = path.rsplit_once('/').map(|(above, _)| above);
            let odd = above.is_some_and(|above| files.odd.contains(above))
                || matches!(said, Said::Same { .. }) && before.contains(path);
            let mut file = None;
            let made = match &said {
                _ if odd => Err(io::ErrorKind::AlreadyExists.into()),
                Said::Same { path } => fs::hard_link(dir.join(path), &to),
                Said::Dir { .. } => fs::create_dir(&to),
                _ => fs::File::create_new(&to).map(|new| file = Some(new)),
            };
            match made {
                Ok(()) => {}
                Err(e) if cant_be(&e) => {
                    files.missing = files.missing.saturating_add(1);
                    files.odd.insert(path.clone());
                }
                Err(e) => {
                    let why = format!("`{shown}` can't be made here: {e}");
                    return Err(talk.of.no(why).into());
                }
            }
            let Said::File { mode, mtime_ns, .. } = &said else {
                continue;
            };
            talk.bytes(bytes, until, &mut |some| match &mut file {
                Some(file) => file.write_all(some).map_err(failed),
                None => Ok(()),
            })?;
            if let Some(file) = file {
                let mode = Permissions::from_mode(mode & 0o777 | 0o600);
                file.set_permissions(mode).map_err(failed)?;
                // One before 1970 is 0, and one that is too late the last.
                let far = mtime_ns.as_f64().unwrap_or_default() as u64;
                let ns = mtime_ns.as_u64().unwrap_or(far);
                // This system may not have it.
                let _ = file.set_modified(UNIX_EPOCH + Duration::from_nanos(ns));
            }
        }
        fs::rename(dir, old).map_err(failed)?;
        fs::rename(new, dir).map_err(failed)?;
        clear(old).map_err(failed)?;
        files.known = all_in(dir)?;
        Ok(())
    }
}

impl SandboxBackend for Opened {
    /// The output is there at the end alone: in parts it can't be looked through
    /// for a secret.
    fn exec(
        &self,
        cmd: &Command,
        _claims: &Claims,
        env: &[(String, Secret)],
        stop: Stop,
        _out: Out,
    ) -> Result<ExecReport> {
        if !env.is_empty() {
            let why = "a workspace of a provider gets no secret";
            return Err(GatewayError::SandboxRefused(why.into()));
        }
        if cmd.argv.is_empty() {
            return Err(failed("empty command"));
        }
        let cwd = starts_in(&self.dir.path, &cmd.cwd)?;
        let cmd = Command { cwd, ..cmd.clone() };
        let too_much = || failed(TOO_MUCH);
        let mut state = locked(&self.state);
        let State { talk, files } = &mut *state;
        let ran = match talk {
            Ok(talk) => self.command(talk, files, &cmd, stop),
            Err(over) => return Err(over.clone().unwrap_or_else(too_much)),
        };
        ran.unwrap_or_else(|over| {
            // It can't be known what it is at, so it ends here.
            *talk = Err(over.clone());
            Err(over.unwrap_or_else(too_much))
        })
    }
}

impl Workspace for Opened {
    fn dir(&self) -> &str {
        &self.dir.path
    }

    fn left(&self) -> Result<Option<Vec<File>>> {
        match &locked(&self.state).talk {
            Err(Some(e)) => Err(e.clone()),
            Err(None) => Ok(None),
            Ok(_) => crate::left_in(Path::new(&self.dir.path)),
        }
    }

    fn over(&self) -> Option<String> {
        let state = locked(&self.state);
        let over = state.talk.as_ref().err()?.clone();
        Some(over.map_or(TOO_MUCH.into(), |e| e.to_string()))
    }

    fn says(&self) -> Vec<String> {
        let mut says = self.says.clone();
        let missing = locked(&self.state).files.missing;
        if missing > 0 {
            says.push(format!(
                "{missing} links or odd names that were not brought back, so no test sees them"
            ));
        }
        says
    }

    fn close(self: Box<Self>) -> Result<()> {
        self.dir.remove()
    }
}
