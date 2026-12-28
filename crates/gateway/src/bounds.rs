//! Runs a program that is not trusted for so long and lets it write so
//! much, and ends all that it started.
//!
//! The program gets a process group of its own. A shell of axolet's leads it
//! and does nothing but wait for axolet: when axolet is gone, however it ended,
//! the shell ends the group. So Ctrl-C, which no longer reaches the
//! program itself, still ends it. Not Ctrl-Z: it stops axolet and its looks,
//! and the program goes on. If that comes in the middle of a sum and lasts,
//! the sum took too long, and the program is stopped once axolet goes on.
//! axolet does not wait for the shell before it has ended the group: until
//! then no other group can get its number.
//!
//! On Linux a program that [`crate::confine`] holds can't leave the group.
//! On macOS it can, and then it goes on with no bound, held as before.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// What a program may take.
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    /// It stands still while the machine sleeps.
    pub time: Duration,
    /// How many bytes its directory may take on the disk, all together.
    pub size: u64,
    /// How many bytes stay free on the disk of that directory.
    pub free: u64,
    /// How many bytes are kept of what it says: the last ones.
    pub said: usize,
}

/// Runs `program`, which writes in `dir`, until it ends or takes more than
/// `bounds`. What it left running is ended then, too. If it failed or was
/// stopped, the error says why, with what it said on its standard error.
/// `what` names it there: "the build".
#[cfg(unix)]
pub fn run(program: Command, what: &str, dir: &Path, bounds: &Bounds) -> Result<(), String> {
    unix::run(program, what, dir, bounds)
}

/// As on Unix, but with no bound: axolet has none for this system yet.
#[cfg(not(unix))]
pub fn run(mut program: Command, what: &str, _: &Path, _: &Bounds) -> Result<(), String> {
    let out = program.stdin(std::process::Stdio::null()).output();
    let out = out.map_err(|e| format!("{what}: {e}"))?;
    match out.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&out.stderr).trim().into()),
    }
}

#[cfg(unix)]
mod unix {
    use std::io::{Error, Read, Result as Io};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::thread::{self, sleep, spawn};
    use std::time::{Duration, Instant};

    use super::Bounds;

    /// How long it is between two sums of what is in the directory, and how
    /// long one may take. One runs beside the rest, which goes on.
    const LOOK: Duration = Duration::from_secs(1);
    const LOOKS: Duration = Duration::from_secs(30);

    /// How long it is between two looks at all else: whether the program
    /// ended, what it said, the time, and what is free on the disk.
    const PAUSE: Duration = Duration::from_millis(20);

    pub fn run(
        mut program: Command,
        what: &str,
        dir: &Path,
        bounds: &Bounds,
    ) -> Result<(), String> {
        let failed = |e: Error| format!("{what}: {e}");
        let group = Group::new().map_err(failed)?;
        program.process_group(group.id());
        program.stdin(Stdio::null()).stdout(Stdio::null());
        let size = bounds.size;
        // SAFETY: between fork and exec it makes system calls only.
        unsafe { program.pre_exec(move || no_larger_file(size)) };
        let mut child = program.stderr(Stdio::piped()).spawn().map_err(failed)?;
        let mut stderr = child.stderr.take().expect("it is piped");
        rustix::io::ioctl_fionbio(&stderr, true).map_err(|e| failed(e.into()))?;

        let mut said = Vec::new();
        let start = Instant::now();
        let sum = || {
            let dir = dir.to_owned();
            spawn(move || crate::walk::size(&dir, Instant::now() + LOOKS))
        };
        let (mut adds, mut look) = (sum(), start + LOOK);
        let ended = loop {
            hear(&mut stderr, &mut said, bounds.said);
            if let Some(status) = child.try_wait().map_err(failed)? {
                break Ok(status);
            }
            if start.elapsed() >= bounds.time {
                let most = time(bounds.time);
                break Err(format!("{what} ran longer than {most} and was stopped"));
            }
            match free(dir) {
                Ok(free) if free < bounds.free => {
                    let least = bytes(bounds.free);
                    break Err(format!(
                        "there is less than {least} free on the disk, so {what} was stopped"
                    ));
                }
                Ok(_) => {}
                Err(e) => {
                    break Err(format!(
                        "what is free on the disk can't be told ({e}), so {what} was stopped"
                    ));
                }
            }
            if adds.is_finished() && Instant::now() >= look {
                if let Err(why) = small(adds.join(), what, bounds) {
                    break Err(why);
                }
                (adds, look) = (sum(), Instant::now() + LOOK);
            }
            sleep(PAUSE);
        };
        drop(group);
        let _ = child.wait();
        hear(&mut stderr, &mut said, bounds.said);
        // It may have written a lot since the last sum.
        let ended = ended.and_then(|status| small(sum().join(), what, bounds).map(|()| status));
        let said = String::from_utf8_lossy(&said[said.len().saturating_sub(bounds.said)..]);
        match ended {
            Ok(status) if status.success() => Ok(()),
            // As when a signal ended it.
            Ok(status) if said.trim().is_empty() => Err(format!("{what}: {status}")),
            Ok(_) => Err(said.trim().into()),
            // It starts as an error of cargo does: where one line is shown,
            // it is this one.
            Err(why) => Err(format!("error: {why}\n{said}").trim().into()),
        }
    }

    /// A process group, which ends with this.
    struct Group(Child);

    impl Group {
        fn new() -> Io<Group> {
            // It reads until axolet is gone, for axolet writes nothing.
            let mut leader = Command::new("/bin/sh");
            leader.args(["-c", "read x; kill -9 0"]).env_clear();
            leader.stdin(Stdio::piped()).stdout(Stdio::null());
            leader.stderr(Stdio::null()).current_dir("/");
            leader.process_group(0).spawn().map(Group)
        }

        fn id(&self) -> libc::pid_t {
            self.0.id() as libc::pid_t
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            // The kernel of macOS may miss a program that is being started
            // meanwhile. There a group with none left is an error.
            for _ in 0..if cfg!(target_os = "macos") { 100 } else { 1 } {
                // SAFETY: it takes numbers alone. The leader was not
                // waited for, so the number is still its group's.
                if unsafe { libc::kill(-self.id(), libc::SIGKILL) } != 0 {
                    break;
                }
                if cfg!(target_os = "macos") {
                    sleep(Duration::from_millis(1));
                }
            }
            let _ = self.0.wait();
        }
    }

    /// Bounds each file that this process writes, and those that it starts:
    /// one could fill the disk between two looks. One that comes to `size`
    /// can't go on, and the next look finds it.
    fn no_larger_file(size: u64) -> Io<()> {
        let mut now = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: they read and write `now` alone.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_FSIZE, &mut now) != 0 {
                return Err(Error::last_os_error());
            }
            now.rlim_max = now.rlim_max.min(size);
            now.rlim_cur = now.rlim_cur.min(size);
            match libc::setrlimit(libc::RLIMIT_FSIZE, &now) {
                0 => Ok(()),
                _ => Err(Error::last_os_error()),
            }
        }
    }

    /// Adds to `said` what came from `from` since, and keeps the last
    /// `most` bytes at least. It does not wait for more, nor hear out one
    /// that says more all the time.
    pub fn hear(from: &mut impl Read, said: &mut Vec<u8>, most: usize) {
        let mut piece = [0; 1 << 16];
        for _ in 0..64 {
            let Ok(n @ 1..) = from.read(&mut piece) else {
                return;
            };
            said.extend(&piece[..n]);
            if said.len() > 2 * most {
                said.drain(..said.len() - most);
            }
        }
    }

    /// Whether what a program wrote is less than `bounds` give it. If it
    /// can't be added up it is taken for more: a program can see to that.
    fn small(wrote: thread::Result<Io<u64>>, what: &str, bounds: &Bounds) -> Result<(), String> {
        match wrote {
            Ok(Ok(wrote)) if wrote < bounds.size => Ok(()),
            Ok(Ok(_)) => {
                let most = bytes(bounds.size);
                Err(format!("{what} wrote more than {most} and was stopped"))
            }
            Ok(Err(e)) => Err(format!(
                "what {what} wrote can't be added up ({e}), so it was stopped"
            )),
            Err(_) => Err(format!("what {what} wrote can't be added up")),
        }
    }

    /// How many bytes are free on the disk that `dir` is on.
    fn free(dir: &Path) -> Io<u64> {
        let disk = rustix::fs::statvfs(dir)?;
        Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
    }

    fn time(time: Duration) -> String {
        match time.as_secs() {
            s if s >= 60 && s % 60 == 0 => format!("{} minutes", s / 60),
            s => format!("{s} seconds"),
        }
    }

    fn bytes(n: u64) -> String {
        match n {
            n if n >= 1 << 30 => format!("{} GB", n >> 30),
            n => format!("{} MB", n >> 20),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use super::{Bounds, run, unix::hear};

    const BOUNDS: Bounds = Bounds {
        time: Duration::from_secs(60),
        size: 10 << 20,
        free: 0,
        said: 1000,
    };

    fn sh(script: &str, dir: &Path, bounds: &Bounds) -> Result<(), String> {
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", script]).current_dir(dir);
        run(sh, "the test", dir, bounds)
    }

    // What writes here ends by itself, if late: without the bound that is
    // tested it does not fill your disk.

    /// Whether `script`, which goes on for long, is stopped at once for
    /// `why`, and nothing of it goes on.
    fn stopped(script: &str, bounds: &Bounds, why: &str) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let e = sh(&format!("{BEATS} {script}"), tmp.path(), bounds).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(60), "{script}");
        assert!(e.starts_with(&format!("error: {why} stopped")), "{e}");
        still(tmp.path());
        e
    }

    /// Starts a program that writes on and on, and does not wait for it.
    const BEATS: &str = "(for i in $(seq 1000); do echo >> beats; sleep 0.05; done) & ";

    /// Nothing writes in `dir` any more.
    fn still(dir: &Path) {
        let beats = || std::fs::metadata(dir.join("beats")).map_or(0, |m| m.len());
        let before = beats();
        sleep(Duration::from_millis(500));
        assert_eq!(beats(), before);
    }

    #[test]
    fn what_takes_too_long_is_stopped() {
        let bounds = Bounds {
            time: Duration::from_secs(5),
            ..BOUNDS
        };
        let e = stopped(
            "echo so far >&2; sleep 100",
            &bounds,
            "the test ran longer than 5 seconds and was",
        );
        assert!(e.ends_with("\nso far"), "{e}");
    }

    #[test]
    fn what_writes_too_much_is_stopped() {
        let many = "mkdir d; for i in $(seq 1000); do \
                    dd if=/dev/zero of=d/$i bs=100000 count=1 2>/dev/null; done";
        stopped(many, &BOUNDS, "the test wrote more than 10 MB and was");
        // One file does not get larger than the bound, whenever axolet looks.
        let tmp = tempfile::tempdir().unwrap();
        let one = "dd if=/dev/zero of=one bs=1000000 count=100 2>/dev/null";
        let e = sh(one, tmp.path(), &BOUNDS).unwrap_err();
        assert!(e.contains("wrote more than 10 MB"), "{e}");
        let one = tmp.path().join("one").metadata().unwrap();
        assert_eq!(one.len(), 10 << 20);
    }

    /// A program can hide what it writes. That stops it too, and all of it
    /// can be removed.
    #[test]
    fn what_can_not_be_added_up_is_stopped() {
        let deep = "for i in $(seq 105); do mkdir d; cd d; done; echo x > x";
        for (script, why) in [
            ("mkdir d; echo x > d/x; chmod 300 d", "denied"),
            (deep, "too deep"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("dir");
            std::fs::create_dir(&dir).unwrap();
            // Root reads it all the same.
            // SAFETY: it takes nothing.
            if why == "denied" && unsafe { libc::geteuid() } == 0 {
                continue;
            }
            let e = sh(script, &dir, &BOUNDS).unwrap_err();
            assert!(e.contains("can't be added up") && e.contains(why), "{e}");
            crate::remove(&dir).unwrap();
            assert!(!dir.exists());
        }
    }

    /// Nor can what is no more where it was.
    #[test]
    fn what_takes_its_directory_away_is_stopped() {
        for (away, ends) in [("mv dir gone; sleep 100", false), ("mv dir gone", true)] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("dir");
            std::fs::create_dir(&dir).unwrap();
            let mut sh = Command::new("/bin/sh");
            sh.args(["-c", away]).current_dir(tmp.path());
            let start = Instant::now();
            let e = run(sh, "the test", &dir, &BOUNDS).unwrap_err();
            assert!(start.elapsed() < Duration::from_secs(60));
            // Of one that ended at once, the sum may say it first.
            let free = e.contains("what is free on the disk can't be told");
            assert!(free || ends && e.contains("can't be added up"), "{e}");
        }
    }

    #[test]
    fn a_disk_that_gets_full_stops_it() {
        let bounds = Bounds {
            free: 1 << 60,
            ..BOUNDS
        };
        let why = "there is less than 1073741824 GB free on the disk, so the test was";
        stopped("sleep 100", &bounds, why);
    }

    /// The last of what it says is kept, and no more.
    #[test]
    fn what_talks_on_and_on_is_stopped() {
        let bounds = Bounds {
            time: Duration::from_secs(5),
            ..BOUNDS
        };
        let e = stopped(
            "yes | head -c 2000000000 >&2",
            &bounds,
            "the test ran longer than 5 seconds and was",
        );
        assert!(e.len() > 900 && e.len() < 1100, "{}", e.len());
        let tmp = tempfile::tempdir().unwrap();
        let e = sh(
            "yes | head -c 5000000 >&2; echo end >&2; exit 1",
            tmp.path(),
            &BOUNDS,
        );
        let e = e.unwrap_err();
        assert!(e.ends_with("y\nend") && e.len() <= 1000, "{}", e.len());
    }

    /// It does not hold all of it until the end.
    #[test]
    fn no_more_than_the_last_is_held() {
        let (mut from, mut to) = std::io::pipe().unwrap();
        rustix::io::ioctl_fionbio(&from, true).unwrap();
        let mut said = Vec::new();
        for n in 0..500 {
            to.write_all(&[n as u8; 1000]).unwrap();
            hear(&mut from, &mut said, BOUNDS.said);
            assert!(said.len() <= 2 * BOUNDS.said);
        }
        assert!(said.ends_with(&[243; 1000]));
    }

    /// A lower bound of yours stays.
    #[test]
    fn a_limit_of_yours_is_not_raised() {
        let tmp = tempfile::tempdir().unwrap();
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", "ulimit -Sf > soft; ulimit -Hf > hard"]);
        let yours = libc::rlimit {
            rlim_cur: 5 << 20,
            rlim_max: 100 << 20,
        };
        // SAFETY: it makes one system call, which reads `yours`.
        unsafe {
            sh.pre_exec(move || match libc::setrlimit(libc::RLIMIT_FSIZE, &yours) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            })
        };
        sh.current_dir(&tmp);
        run(sh, "the test", tmp.path(), &BOUNDS).unwrap();
        let of = |name: &str| -> u64 {
            let blocks = std::fs::read_to_string(tmp.path().join(name)).unwrap();
            blocks.trim().parse().unwrap()
        };
        assert_eq!(of("hard"), 2 * of("soft"));
    }

    #[test]
    fn what_fails_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        for (script, why) in [
            ("echo no >&2; exit 1", "no"),
            ("exit 3", "the test: exit status: 3"),
        ] {
            assert_eq!(sh(script, tmp.path(), &BOUNDS), Err(why.into()));
        }
    }

    #[test]
    fn what_is_left_running_is_ended() {
        let tmp = tempfile::tempdir().unwrap();
        let start = Instant::now();
        // One that holds the output too does not keep axolet waiting.
        let script = format!("{BEATS} until test -s beats; do sleep 0.05; done");
        sh(&script, tmp.path(), &BOUNDS).unwrap();
        assert!(start.elapsed() < Duration::from_secs(40));
        assert!(tmp.path().join("beats").exists());
        still(tmp.path());
    }

    /// Held on Linux, no program leaves the group.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_wants_a_group_of_its_own_is_ended() {
        use crate::confine::{Reach, check, confined};
        if check().is_err() && std::env::var_os("CI").is_none() {
            return;
        }
        for alone in ["setsid -f", "set -m;"] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = std::fs::canonicalize(tmp.path()).unwrap();
            let reach = Reach {
                read: &[],
                write: &[&dir],
                network: false,
            };
            let mut held = confined(&reach, "/bin/bash".as_ref()).unwrap().unwrap();
            let script = format!("{alone} bash -c 'echo > started; {BEATS} wait' & sleep 0.5");
            held.args(["-c", &script]).current_dir(&dir);
            run(held, "the test", &dir, &BOUNDS).unwrap();
            // `setsid` is refused, and starts nothing.
            assert_eq!(dir.join("started").exists(), alone == "set -m;", "{alone}");
            still(&dir);
        }
    }

    /// However axolet ends, what it runs ends too.
    #[test]
    fn nothing_runs_on_without_axolet() {
        const NAME: &str = "bounds::tests::nothing_runs_on_without_axolet";
        if let Some(dir) = std::env::var_os("RUNS_IN") {
            let _ = sh(&format!("{BEATS} wait"), dir.as_ref(), &BOUNDS);
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut axolet = Command::new(std::env::current_exe().unwrap());
        axolet.args(["--exact", NAME]).env("RUNS_IN", tmp.path());
        let mut axolet = axolet.stdout(std::process::Stdio::null()).spawn().unwrap();
        let start = Instant::now();
        while !tmp.path().join("beats").exists() {
            assert!(start.elapsed() < Duration::from_secs(60));
            sleep(Duration::from_millis(20));
        }
        axolet.kill().unwrap();
        axolet.wait().unwrap();
        sleep(Duration::from_millis(300));
        still(tmp.path());
    }

    /// A link is not followed, a file with two names counts once, and what
    /// goes while it is counted is no error. The directory itself is one.
    #[test]
    fn the_size_is_of_what_is_there() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, other) = (tmp.path().join("dir"), tmp.path().join("other"));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::create_dir(&other).unwrap();
        let soon = || Instant::now() + Duration::from_secs(10);
        let empty = crate::walk::size(&dir, soon()).unwrap();
        std::fs::write(other.join("large"), vec![1; 5_000_000]).unwrap();
        std::os::unix::fs::symlink(&other, dir.join("a/link")).unwrap();
        std::os::unix::fs::symlink(other.join("large"), dir.join("file")).unwrap();
        assert!(crate::walk::size(&dir, soon()).unwrap() < empty + 100_000);
        std::fs::write(dir.join("a/b/one"), vec![1; 1_000_000]).unwrap();
        std::fs::hard_link(dir.join("a/b/one"), dir.join("two")).unwrap();
        let size = crate::walk::size(&dir, soon()).unwrap() - empty;
        assert!((900_000..1_200_000).contains(&size), "{size}");
        assert!(crate::walk::size(&dir.join("gone"), soon()).is_err());
        std::thread::scope(|s| {
            let changes = s.spawn(|| {
                for _ in 0..300 {
                    std::fs::create_dir_all(dir.join("c/d")).unwrap();
                    std::fs::write(dir.join("c/d/e"), "e").unwrap();
                    std::fs::remove_dir_all(dir.join("c")).unwrap();
                }
            });
            while !changes.is_finished() {
                assert!(crate::walk::size(&dir, soon()).unwrap() >= 900_000);
            }
        });
    }
}
