//! Holds a program to a few directories, by the sandbox of the system.
//!
//! On macOS that is Seatbelt, through `sandbox-exec`. On Linux it is
//! Landlock for the files, and a seccomp filter for the rest. The program
//! and everything it starts can do nothing but what is allowed here:
//!
//! - read the system's own programs and libraries, the developer tools,
//!   and the directories it is given;
//! - write in the directories it is given for that;
//! - open connections, if it is given the network.
//!
//! So it reads no file of your home, lists none of its directories, and
//! does not open the terminal. It does not learn which other programs run
//! or how they were started. The rules can't be put off from inside. It
//! gets none of your environment either.
//!
//! On macOS the developer tools are the Command Line Tools: `cc` of
//! `/usr/bin` runs theirs, whichever you chose. An Xcode asks a service of
//! the system whether you agreed to its licence, which the rules don't
//! allow.
//!
//! On Linux a kernel with no Landlock, or with one that can't keep a
//! program from emptying your files, starts nothing: [`confined`] says why.
//! Landlock has no rule for some calls. The filter refuses those that
//! reach beyond the program, but for these, see `linux::filter`:
//!
//! - whether a file is there, its size, times and mode, and where a link
//!   leads, for a path that the program knows;
//! - the times of a file of yours at such a path, and its mode, which can
//!   be taken from you and never given to others;
//! - which process numbers are in use, how each is scheduled, and how much
//!   it ran;
//! - signals to your other programs, before Linux 6.12.
//!
//! No other system has a sandbox here yet: there [`confined`] gives
//! nothing, and the caller decides what that means.

use std::path::Path;
use std::process::Command;

/// Whether axolet has a sandbox for this system. On Linux the kernel must
/// have its part too: see [`check`].
pub const AVAILABLE: bool = cfg!(any(target_os = "macos", target_os = "linux"));

/// Why the sandbox that axolet has for this system can't hold a program here.
pub fn check() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    linux::abi()?;
    Ok(())
}

/// What a confined program may reach, besides the system's own files.
/// Each path is a real one: the system knows a file by where it is, not by
/// a link to it.
pub struct Reach<'a> {
    /// The directories it may read, and run the programs of.
    pub read: &'a [&'a Path],
    /// The directories it may write in as well.
    pub write: &'a [&'a Path],
    /// Whether it may open connections.
    pub network: bool,
}

/// A command that runs `program`, held to `reach`: its arguments come
/// after. It has none of your environment, where a variable may hold a
/// secret: give it what it needs. `None` on a system with no sandbox here
/// yet, and an error where there is one that can't hold it.
pub fn confined(reach: &Reach<'_>, program: &Path) -> Result<Option<Command>, String> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        let mut held = Command::new("/usr/bin/sandbox-exec");
        held.arg("-p").arg(seatbelt::profile(reach)).arg(program);
        held.env_clear().env("DEVELOPER_DIR", seatbelt::TOOLS);
        // SAFETY: between fork and exec it makes system calls only: it
        // allocates nothing and takes no lock.
        unsafe { held.pre_exec(seatbelt::close_files) };
        Ok(Some(held))
    }
    #[cfg(target_os = "linux")]
    {
        linux::held(reach, program, linux::abi()?, linux::NEWEST).map(Some)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (reach, program);
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
mod seatbelt {
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use super::Reach;

    /// The Command Line Tools: the developer tools that a confined
    /// program gets.
    pub const TOOLS: &str = "/Library/Developer/CommandLineTools";

    /// The system's own files: its programs and libraries, what they are
    /// set up with, the links that say which program a name stands for,
    /// and the developer tools. Not `/usr/local`, which is yours.
    const SYSTEM: [&str; 9] = [
        "/usr/bin",
        "/usr/lib",
        "/usr/libexec",
        "/usr/share",
        "/bin",
        "/System",
        "/private/etc",
        "/private/var/select",
        TOOLS,
    ];

    /// What "deny default" leaves open, shut: which other programs run,
    /// with their command lines and directories, the machine's serial
    /// number, and the firmware's variables. A program may ask about
    /// itself and those it started.
    const OTHERS: &str = "(deny process-info* iokit-get-properties nvram*)\n\
        (allow process-info* (target same-sandbox))\n";

    /// What a program may ask the system about: the machine and the
    /// system's version. Not the list of the programs that run.
    const ABOUT: &str = "(allow sysctl-read (sysctl-name-prefix \"hw.\") \
        (sysctl-name-prefix \"machdep.cpu.\") (sysctl-name-prefix \"kern.os\") \
        (sysctl-name \"kern.version\") (sysctl-name \"kern.hostname\") \
        (sysctl-name \"kern.argmax\") (sysctl-name \"kern.maxfilesperproc\") \
        (sysctl-name \"kern.usrstack64\") (sysctl-name \"sysctl.proc_cputype\"))\n";

    /// The devices a program reads. The terminal is none of them.
    const DEVICES: [&str; 4] = ["/dev/null", "/dev/urandom", "/dev/random", "/dev/zero"];

    /// The links of `/` that a path may start with.
    const LINKS: [&str; 3] = ["/etc", "/var", "/tmp"];

    /// Where the system answers a lookup of a host's name.
    const NAMES: &str = "/private/var/run/mDNSResponder";

    /// Has each file that is open but the first three closed when this
    /// process starts another program. One that axolet was started with may
    /// be a file of yours, and no rule holds for a file that is open.
    ///
    /// A file may have a number above the limit, if that was lowered after
    /// it was opened. So it goes at least as far as macOS lets a program
    /// open files on a common machine. That takes about 10 ms.
    pub fn close_files() -> std::io::Result<()> {
        // SAFETY: they take numbers alone. One with no file is an error
        // that says nothing.
        unsafe {
            for file in 3..libc::getdtablesize().max(92_160) {
                libc::fcntl(file, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        Ok(())
    }

    /// The rules of `reach`, as Seatbelt reads them.
    pub fn profile(reach: &Reach<'_>) -> OsString {
        let mut read: Vec<PathBuf> = SYSTEM.iter().map(PathBuf::from).collect();
        read.extend(
            reach
                .read
                .iter()
                .chain(reach.write)
                .map(|p| p.to_path_buf()),
        );

        // A path is walked from `/`, so each directory above is seen, and
        // no more than seen: not what else is in it.
        let mut seen: BTreeSet<&Path> = LINKS.iter().map(Path::new).collect();
        for dir in &read {
            seen.extend(dir.ancestors().skip(1));
        }
        if reach.network {
            seen.extend(Path::new(NAMES).ancestors().take(2));
        }
        let seen = Vec::from_iter(seen);

        let mut rules = b"(version 1)\n(deny default)\n(allow process-fork)\n\
                          (allow signal (target same-sandbox))\n"
            .to_vec();
        rules.extend(OTHERS.bytes().chain(ABOUT.bytes()));
        let rules = &mut rules;
        allow(rules, "process-exec", "subpath", &read);
        allow(rules, "file-read-metadata", "literal", &seen);
        allow(rules, "file-read*", "subpath", &read);
        allow(rules, "file-read*", "literal", &["/"]);
        allow(rules, "file-read*", "literal", &DEVICES);
        allow(rules, "file-write*", "subpath", reach.write);
        allow(rules, "file-write*", "literal", &["/dev/null"]);
        if reach.network {
            // A connection to a host, and the lookup of its name.
            allow(rules, "network-outbound", "literal", &[NAMES]);
            rules.extend(b"(allow network-outbound (remote tcp \"*:*\"))\n");
        }
        // axolet adds up what is in these directories: they stay where they
        // are.
        rule(rules, "deny file-write-unlink", "literal", reach.write);
        // A file could be marked as one that can't be removed. One that is
        // made with an access list, as `mkfifox_np` does, is not refused.
        rules.extend(b"(deny file-write-flags file-write-acl)\n");
        OsString::from_vec(std::mem::take(rules))
    }

    /// Adds one rule: `what` is allowed on each of `paths`, taken as `how`.
    fn allow<P: AsRef<Path>>(rules: &mut Vec<u8>, what: &str, how: &str, paths: &[P]) {
        rule(rules, &format!("allow {what}"), how, paths);
    }

    /// Adds one rule: `what`, on each of `paths`, taken as `how`.
    fn rule<P: AsRef<Path>>(rules: &mut Vec<u8>, what: &str, how: &str, paths: &[P]) {
        // A rule that names no path would be one for every path.
        if paths.is_empty() {
            return;
        }
        rules.extend(format!("({what}").bytes());
        for path in paths {
            rules.extend(format!(" ({how} \"").bytes());
            // A path may hold what would end it.
            for byte in path.as_ref().as_os_str().as_bytes() {
                if matches!(byte, b'"' | b'\\') {
                    rules.push(b'\\');
                }
                rules.push(*byte);
            }
            rules.extend(b"\")");
        }
        rules.extend(b")\n");
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{File, OpenOptions};
    use std::io::{Error, ErrorKind};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::{ptr, thread};

    use libc::{c_long, sock_filter};

    use super::Reach;

    /// The system's own files, where it has them: its programs and
    /// libraries, the headers, and what they are set up with. Not
    /// `/usr/local`, which is yours, and not `/proc`, which tells of the
    /// other programs.
    const SYSTEM: [&str; 10] = [
        "/usr/bin",
        "/usr/lib",
        "/usr/lib64",
        "/usr/libexec",
        "/usr/include",
        "/usr/share",
        "/bin",
        "/lib",
        "/lib64",
        "/etc",
    ];

    /// The devices a program reads. The terminal is none of them.
    const DEVICES: [&str; 3] = ["/dev/urandom", "/dev/random", "/dev/zero"];

    /// Names the servers that know the hosts. Often a link to a file that
    /// is not in `/etc`.
    const NAMES: &str = "/etc/resolv.conf";

    // `linux/landlock.h`: what a rule allows on files, and what a program
    // may do to others.
    const EXECUTE: u64 = 1 << 0;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const MAKE_CHAR: u64 = 1 << 6;
    const MAKE_BLOCK: u64 = 1 << 11;
    const TRUNCATE: u64 = 1 << 14;
    const IOCTL_DEV: u64 = 1 << 15;
    const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    const SCOPE_SIGNAL: u64 = 1 << 1;
    const CREATE_RULESET_VERSION: u32 = 1 << 0;
    const RULE_PATH_BENEATH: u32 = 1;

    /// The first version of Landlock that refuses to empty a file: Linux
    /// 6.2. With one before it, a program could empty any file of yours.
    pub(super) const OLDEST: c_long = 3;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// The version of Landlock in this kernel, if it can hold a program.
    pub fn abi() -> Result<c_long, String> {
        let none = ptr::null::<RulesetAttr>();
        let flags = CREATE_RULESET_VERSION;
        // SAFETY: asked for its version, it reads no memory.
        let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, none, 0usize, flags) };
        enough(abi, Error::last_os_error())
    }

    /// `abi`, if it is new enough. Below zero there is none, for `e`.
    pub(super) fn enough(abi: c_long, e: Error) -> Result<c_long, String> {
        let lacks = match abi {
            ..0 => format!("the kernel has no Landlock ({e})"),
            abi => format!("the kernel has version {abi} of Landlock"),
        };
        match abi {
            OLDEST.. => Ok(abi),
            _ => Err(format!(
                "{lacks}, and the sandbox needs version {OLDEST}: Linux 6.2 or later, \
                 with Landlock turned on"
            )),
        }
    }

    /// A command that runs `program`, held to `reach` by version `abi` of
    /// Landlock and by a filter that knows the calls up to `newest`.
    pub fn held(
        reach: &Reach<'_>,
        program: &Path,
        abi: c_long,
        newest: u32,
    ) -> Result<Command, String> {
        let rules = rules(reach, abi)?;
        let filter = filter(reach.network, newest)?;
        // Tried on a thread first, which alone is held by it and then
        // ends: the child below can say no more than a number.
        let tried = thread::scope(|s| s.spawn(|| hold(&rules, &filter)).join());
        match tried {
            Ok(Ok(())) => {}
            Ok(Err((what, e))) => return Err(format!("the sandbox: {what}: {e}")),
            Err(_) => return Err("the sandbox could not be tried".into()),
        }
        Ok(start(program, rules, filter))
    }

    /// A command that runs `program`, held to `rules` and `filter`. If it
    /// can't be held it does not start.
    pub(super) fn start(program: &Path, rules: OwnedFd, filter: Vec<sock_filter>) -> Command {
        let mut held = Command::new(program);
        held.env_clear();
        // SAFETY: between fork and exec it makes system calls only: it
        // allocates nothing and takes no lock.
        unsafe {
            held.pre_exec(move || {
                // One that axolet was started with may be a file of yours,
                // and no rule holds for a file that is open.
                let cloexec = libc::CLOSE_RANGE_CLOEXEC;
                if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, cloexec) != 0 {
                    return Err(Error::last_os_error());
                }
                hold(&rules, &filter).map_err(|(_, e)| e)?;
                // What it makes is yours alone: see `filter`.
                libc::umask(0o077);
                Ok(())
            });
        }
        held
    }

    /// Holds this thread, and all that it starts, to `rules` and `filter`.
    /// It makes system calls only. An error comes with the name of the call.
    pub(super) fn hold(
        rules: &OwnedFd,
        filter: &[sock_filter],
    ) -> Result<(), (&'static str, Error)> {
        let ok = |what, done: c_long| match done {
            0 => Ok(()),
            _ => Err((what, Error::last_os_error())),
        };
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_ptr().cast_mut(),
        };
        let (yes, no): (libc::c_ulong, libc::c_ulong) = (1, 0);
        // `linux/capability.h`: a version and a process, then three sets
        // of capabilities in two halves. No capability at all, for itself.
        let (whose, none) = ([0x2008_0522u32, 0], [0u32; 6]);
        // SAFETY: `program`, the filter it points to, and what `capset` reads
        // in the sizes of its version outlive the calls,
        // and the kernel only reads them.
        unsafe {
            let done = libc::prctl(libc::PR_SET_NO_NEW_PRIVS, yes, no, no, no);
            ok("no_new_privs", done.into())?;
            // Root could stop the machine, and Landlock has no rule for it.
            let done = libc::syscall(libc::SYS_capset, whose.as_ptr(), none.as_ptr());
            ok("capset", done)?;
            let done = libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0u32);
            ok("landlock_restrict_self", done)?;
            let mode = libc::c_ulong::from(libc::SECCOMP_MODE_FILTER);
            let done = libc::prctl(libc::PR_SET_SECCOMP, mode, &raw const program);
            ok("seccomp", done.into())
        }
    }

    /// The rules of `reach`, as Landlock takes them.
    pub(super) fn rules(reach: &Reach<'_>, abi: c_long) -> Result<OwnedFd, String> {
        // All that this version can refuse is refused, but for the rules.
        let handled = match abi {
            ..5 => (TRUNCATE << 1) - 1,
            _ => (IOCTL_DEV << 1) - 1,
        };
        let attr = RulesetAttr {
            handled_access_fs: handled,
            // The filter refuses every socket, not TCP alone.
            handled_access_net: 0,
            scoped: match abi {
                ..6 => 0,
                _ => SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL,
            },
        };
        // SAFETY: `attr` is what the call reads, in its size. A kernel
        // that knows less of it takes the rest if it is zero.
        let made = unsafe {
            let size = size_of::<RulesetAttr>();
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const attr,
                size,
                0u32,
            )
        };
        if made < 0 {
            let e = Error::last_os_error();
            return Err(format!("the sandbox: landlock_create_ruleset: {e}"));
        }
        // SAFETY: the call made it, and nothing else has it.
        let rules = unsafe { OwnedFd::from_raw_fd(made as i32) };

        let allow = |path: &Path, access: u64| -> Result<(), Error> {
            let path = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH)
                .open(path)?;
            add(&rules, &path, access & handled)
        };
        let named = |path: &Path, e: Error| format!("the sandbox: {}: {e}", path.display());
        let read = EXECUTE | READ_FILE | READ_DIR;
        for dir in SYSTEM.map(Path::new) {
            match allow(dir, read) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                done => done.map_err(|e| named(dir, e))?,
            }
        }
        for device in DEVICES.map(Path::new) {
            allow(device, READ_FILE).map_err(|e| named(device, e))?;
        }
        let null = Path::new("/dev/null");
        allow(null, READ_FILE | WRITE_FILE).map_err(|e| named(null, e))?;
        if reach.network {
            // With none, a lookup asks this machine.
            match allow(Path::new(NAMES), READ_FILE) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                done => done.map_err(|e| named(Path::new(NAMES), e))?,
            }
        }
        for dir in reach.read {
            allow(dir, read).map_err(|e| named(dir, e))?;
        }
        // All but devices.
        let write = !(MAKE_CHAR | MAKE_BLOCK | IOCTL_DEV);
        for dir in reach.write {
            allow(dir, write).map_err(|e| named(dir, e))?;
        }
        Ok(rules)
    }

    /// Adds one rule: `access` is allowed on `path` and what is below it.
    fn add(rules: &OwnedFd, path: &File, access: u64) -> Result<(), Error> {
        let attr = PathBeneathAttr {
            allowed_access: access,
            parent_fd: path.as_raw_fd(),
        };
        // SAFETY: `attr` is what a rule of this kind is read from.
        let added = unsafe {
            let (rules, kind) = (rules.as_raw_fd(), RULE_PATH_BENEATH);
            libc::syscall(
                libc::SYS_landlock_add_rule,
                rules,
                kind,
                &raw const attr,
                0u32,
            )
        };
        match added {
            0 => Ok(()),
            _ => Err(Error::last_os_error()),
        }
    }

    /// The newest call that the filter knows, `rseq_slice_yield` of Linux
    /// 7.0. Raise it once those after it were looked at: does one reach
    /// another program, or a file that is not open, with no rule of
    /// Landlock for it?
    pub const NEWEST: u32 = 471;

    // Calls that `libc` does not have for each C library. New calls have
    // one number on every machine.
    const FCHMODAT2: c_long = 452;
    const STATMOUNT: c_long = 457;
    const LISTMOUNT: c_long = 458;
    const SETXATTRAT: c_long = 463;
    const GETXATTRAT: c_long = 464;
    const LISTXATTRAT: c_long = 465;
    const REMOVEXATTRAT: c_long = 466;
    const OPEN_TREE_ATTR: c_long = 467;
    const FILE_SETATTR: c_long = 469;
    const LISTNS: c_long = 470;

    /// The kind of machine, as a filter sees it: `linux/audit.h`.
    #[cfg(target_arch = "x86_64")]
    const MACHINE: Option<u32> = Some(0xc000_003e);
    #[cfg(target_arch = "aarch64")]
    const MACHINE: Option<u32> = Some(0xc000_00b7);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const MACHINE: Option<u32> = None;

    // Where a filter finds the call, the machine and the first half of
    // each argument: `struct seccomp_data` of `linux/seccomp.h`. Both
    // machines keep the low half first.
    const CALL: u32 = 0;
    const ARCH: u32 = 4;
    const fn arg(n: u32) -> u32 {
        16 + 8 * n
    }

    /// One instruction of a filter, which skips `yes` or `no` others.
    const fn op(code: u32, k: u32, yes: u8, no: u8) -> sock_filter {
        sock_filter {
            code: code as u16,
            jt: yes,
            jf: no,
            k,
        }
    }
    const fn load(at: u32) -> sock_filter {
        op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, at, 0, 0)
    }
    const fn is(k: u32, yes: u8, no: u8) -> sock_filter {
        op(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, k, yes, no)
    }
    const fn end(k: u32) -> sock_filter {
        op(libc::BPF_RET | libc::BPF_K, k, 0, 0)
    }
    const fn fails(errno: i32) -> sock_filter {
        end(libc::SECCOMP_RET_ERRNO | errno as u32)
    }
    const ALLOW: sock_filter = end(libc::SECCOMP_RET_ALLOW);
    const REFUSE: sock_filter = fails(libc::EPERM);

    /// What Landlock has no rule for, as a program for the kernel to run
    /// at each call:
    ///
    /// - Without the network no socket is made, of any kind. A pair of
    ///   them is: cargo starts programs with one. Not a pair for
    ///   datagrams, which can send to another socket by its path.
    /// - `io_uring` does what other calls do, past this filter.
    /// - Your other programs are left alone: their shared memory, their
    ///   queues, their limits, and when they run.
    /// - A program stays in the process group that it was started in, so
    ///   that one signal ends it and all that it started.
    /// - What tells of the machine is refused: the kernel's log and its
    ///   keyring, which may hold keys of yours, the file systems it has,
    ///   and which files are opened in a directory.
    /// - No file system is made. One can lie over a directory of yours,
    ///   and a user namespace gives leave to make it.
    /// - No file gets another owner or attribute. Its mode may be set by
    ///   its path, as a linker does, but only to one that gives nothing to
    ///   others: with the umask of [`held`] that is what a program asks
    ///   for. An open file is one that Landlock let it open, such as one
    ///   of the compiler, and gets no mode that lets others write. So
    ///   `chmod +x` and `install -m 700` work, and `install` and
    ///   `chmod 644` fail.
    /// - A call that is newer than this list is one that the kernel does
    ///   not have, and a program does what it does on an older kernel.
    pub(super) fn filter(network: bool, newest: u32) -> Result<Vec<sock_filter>, String> {
        let machine = MACHINE.ok_or("axolet has no sandbox for this kind of processor yet")?;
        let newer = libc::BPF_JMP | libc::BPF_JGT | libc::BPF_K;
        let mut all = vec![
            // Another kind of call has other numbers.
            load(ARCH),
            is(machine, 1, 0),
            end(libc::SECCOMP_RET_KILL_PROCESS),
            load(CALL),
            op(newer, newest, 0, 1),
            fails(libc::ENOSYS),
        ];
        // What is done at `call`. Each `body` ends the filter.
        let mut on = |call: c_long, body: &[sock_filter]| {
            all.push(is(call as u32, 0, body.len() as u8));
            all.extend(body);
        };
        if !network {
            on(libc::SYS_socket, &[REFUSE]);
        }
        let pair = [
            load(arg(0)),
            is(libc::AF_UNIX as u32, 0, 4),
            // The rest of it is flags.
            load(arg(1)),
            op(libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, 0xf, 0, 0),
            is(libc::SOCK_STREAM as u32, 2, 0),
            is(libc::SOCK_SEQPACKET as u32, 1, 0),
            REFUSE,
            ALLOW,
        ];
        on(libc::SYS_socketpair, &pair);
        for call in [
            libc::SYS_io_uring_setup,
            libc::SYS_shmget,
            libc::SYS_shmat,
            libc::SYS_shmctl,
            libc::SYS_semget,
            libc::SYS_semop,
            libc::SYS_semtimedop,
            libc::SYS_semctl,
            libc::SYS_msgget,
            libc::SYS_msgsnd,
            libc::SYS_msgrcv,
            libc::SYS_msgctl,
            libc::SYS_mq_open,
            libc::SYS_mq_unlink,
            libc::SYS_setpriority,
            libc::SYS_ioprio_set,
            libc::SYS_setsid,
            libc::SYS_setpgid,
            libc::SYS_perf_event_open,
            libc::SYS_bpf,
            libc::SYS_syslog,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_keyctl,
            libc::SYS_inotify_add_watch,
            libc::SYS_fanotify_init,
            libc::SYS_fsopen,
            libc::SYS_fspick,
            libc::SYS_open_tree,
            OPEN_TREE_ATTR,
            libc::SYS_mount_setattr,
            libc::SYS_fchown,
            libc::SYS_fchownat,
            FILE_SETATTR,
        ] {
            on(call, &[REFUSE]);
        }
        // As on a kernel that does not have them.
        for call in [STATMOUNT, LISTMOUNT, LISTNS] {
            on(call, &[fails(libc::ENOSYS)]);
        }
        // For the program that calls, which is process 0, and no other.
        for call in [
            libc::SYS_prlimit64,
            libc::SYS_sched_setparam,
            libc::SYS_sched_setscheduler,
            libc::SYS_sched_setaffinity,
            libc::SYS_sched_setattr,
        ] {
            on(call, &[load(arg(0)), is(0, 1, 0), REFUSE, ALLOW]);
        }
        // As on a file system that has no attributes.
        for call in [
            libc::SYS_setxattr,
            libc::SYS_lsetxattr,
            libc::SYS_fsetxattr,
            SETXATTRAT,
            libc::SYS_getxattr,
            libc::SYS_lgetxattr,
            GETXATTRAT,
            libc::SYS_listxattr,
            libc::SYS_llistxattr,
            LISTXATTRAT,
            libc::SYS_removexattr,
            libc::SYS_lremovexattr,
            libc::SYS_fremovexattr,
            REMOVEXATTRAT,
        ] {
            on(call, &[fails(libc::EOPNOTSUPP)]);
        }
        // Refuses a mode, the argument `n`, with one of the bits `not`.
        let mode = |n: u32, not: u32| {
            let has = libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K;
            [load(arg(n)), op(has, not, 0, 1), REFUSE, ALLOW]
        };
        on(libc::SYS_fchmod, &mode(1, 0o7022));
        on(libc::SYS_fchmodat, &mode(2, 0o7077));
        on(FCHMODAT2, &mode(2, 0o7077));
        // The calls of old that newer machines do not have.
        #[cfg(target_arch = "x86_64")]
        {
            on(libc::SYS_chmod, &mode(1, 0o7077));
            on(libc::SYS_chown, &[REFUSE]);
            on(libc::SYS_lchown, &[REFUSE]);
        }
        all.push(ALLOW);
        Ok(all)
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use std::fs;
    use std::net::TcpListener;
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;
    use std::process::{Command, Output};

    use super::{Reach, confined};

    /// How a program is held here: as [`confined`] does it and, on Linux,
    /// also as the oldest kernel that is taken would.
    type Way = fn(&Reach<'_>, &str) -> Command;
    const WAYS: &[Way] = &[
        |reach, program| confined(reach, program.as_ref()).unwrap().unwrap(),
        #[cfg(target_os = "linux")]
        |reach, program| {
            use super::linux::{NEWEST, OLDEST, held};
            held(reach, program.as_ref(), OLDEST, NEWEST).unwrap()
        },
    ];

    /// Tests each way, if this system can hold a program. On CI it must.
    fn each(test: fn(Way)) {
        match super::check() {
            Ok(()) => WAYS.iter().for_each(|way| test(*way)),
            Err(why) if std::env::var_os("CI").is_none() => eprintln!("not tested: {why}"),
            Err(why) => panic!("{why}"),
        }
    }

    /// Runs `script` by `/bin/sh`, held to `reach`, in the directory it
    /// may write in.
    fn sh(way: Way, reach: &Reach<'_>, script: &str) -> Output {
        let mut held = way(reach, "/bin/sh");
        held.args(["-c", script]).current_dir(reach.write[0]);
        held.output().unwrap()
    }

    /// A directory for a test, by its real path, with `own/` to write in,
    /// `given/file` to read and `kept/file`, which is nobody's.
    fn dirs() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        for (name, file) in [
            ("own", None),
            ("given", Some("file")),
            ("kept", Some("file")),
        ] {
            fs::create_dir(dir.join(name)).unwrap();
            if let Some(file) = file {
                fs::write(dir.join(name).join(file), name).unwrap();
            }
        }
        (tmp, dir)
    }

    fn said(out: &Output) -> String {
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    }

    #[test]
    fn it_reads_and_writes_what_it_is_given_and_nothing_else() {
        each(reads_and_writes);
    }

    fn reads_and_writes(way: Way) {
        let (_tmp, dir) = dirs();
        let (own, given, kept) = (dir.join("own"), dir.join("given"), dir.join("kept"));
        let reach = Reach {
            read: &[&given],
            write: &[&own],
            network: false,
        };
        let at = |p: &Path| p.display().to_string();

        // What it is given.
        let out = sh(
            way,
            &reach,
            &format!(
                "cat {0}/file && echo new > {1}/new && cat {1}/new && ls /usr/bin/true",
                at(&given),
                at(&own)
            ),
        );
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(said(&out), "givennew\n/usr/bin/true\n");
        assert_eq!(fs::read_to_string(own.join("new")).unwrap(), "new\n");

        // And nothing else: each of these is refused.
        let home = std::env::var("HOME").unwrap();
        for script in [
            format!("cat {}/file", at(&kept)),
            format!("ls {}", at(&kept)),
            format!("ls {}", at(&dir)),
            format!("echo x > {}/file", at(&kept)),
            format!("echo x > {}/new", at(&kept)),
            format!("echo x > {}/file", at(&given)),
            format!("rm {}/file", at(&given)),
            format!("ls {home}"),
            "ls /usr/local".to_string(),
            // A new terminal, which anyone may open.
            ": < /dev/ptmx".to_string(),
            // Not by a link either.
            format!(
                "ln -s {0}/file {1}/link && cat {1}/link",
                at(&kept),
                at(&own)
            ),
        ] {
            let out = sh(way, &reach, &script);
            assert!(!out.status.success(), "{script}: {}", said(&out));
        }
        // Linux tells whether a file is there.
        #[cfg(target_os = "macos")]
        for script in [
            format!("test -e {}/file", at(&kept)),
            format!("test -e {home}"),
        ] {
            assert!(!sh(way, &reach, &script).status.success(), "{script}");
        }
        assert_eq!(fs::read_to_string(kept.join("file")).unwrap(), "kept");
        assert_eq!(fs::read_to_string(given.join("file")).unwrap(), "given");
        assert!(!kept.join("new").exists());

        // Given no directory to write in, it writes in none.
        let reach = Reach {
            read: &[&own],
            write: &[],
            network: false,
        };
        let mut held = way(&reach, "/bin/sh");
        held.args(["-c", "cat new && echo x > more"]);
        let out = held.current_dir(&own).output().unwrap();
        assert!(!out.status.success(), "{}", said(&out));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "new\n");
        assert!(!own.join("more").exists());
    }

    #[test]
    fn it_opens_a_connection_only_with_the_network() {
        each(opens_a_connection);
    }

    fn opens_a_connection(way: Way) {
        let (_tmp, dir) = dirs();
        let own = dir.join("own");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let script = format!("exec 3<>/dev/tcp/127.0.0.1/{port}");
        let run = |network| {
            let reach = Reach {
                read: &[],
                write: &[&own],
                network,
            };
            let mut held = way(&reach, "/bin/bash");
            held.args(["-c", &script]).current_dir(&own);
            held.output().unwrap()
        };

        let out = run(false);
        assert!(!out.status.success(), "{}", said(&out));
        assert!(listener.accept().is_err());

        let out = run(true);
        assert!(out.status.success(), "{}", said(&out));
        assert!(listener.accept().is_ok());

        // Linux keeps the servers that know the hosts in a file, which
        // may be a link to one elsewhere.
        #[cfg(target_os = "linux")]
        if fs::exists("/etc/resolv.conf").unwrap() {
            let reach = Reach {
                read: &[],
                write: &[&own],
                network: true,
            };
            let out = sh(way, &reach, "cat /etc/resolv.conf");
            assert!(out.status.success(), "{}", said(&out));
        }
    }

    /// axolet may be started with a file open that is not its own.
    #[test]
    fn a_file_that_axolet_was_started_with_is_closed() {
        each(closes_files);
    }

    fn closes_files(way: Way) {
        let (_tmp, dir) = dirs();
        let own = dir.join("own");
        let path = std::ffi::CString::new(dir.join("kept/file").into_os_string().into_vec());
        // SAFETY: the path ends with a NUL.
        let open = unsafe { libc::open(path.unwrap().as_ptr(), libc::O_RDONLY) };
        assert!(open > 2);
        let script = format!("cat <&{open}");
        let args = ["-c", &script];
        // Any other program gets it.
        let out = Command::new("/bin/bash").args(args).output().unwrap();
        assert_eq!(said(&out), "kept");
        let reach = Reach {
            read: &[],
            write: &[&own],
            network: false,
        };
        let mut held = way(&reach, "/bin/bash");
        let out = held.args(args).current_dir(&own).output().unwrap();
        // SAFETY: it was opened above.
        unsafe { libc::close(open) };
        assert!(!out.status.success(), "{}", said(&out));
        assert!(said(&out).contains("Bad file descriptor"), "{}", said(&out));
    }

    /// Also one whose number is above the limit, which was lowered since.
    #[test]
    fn a_file_above_the_limit_is_closed() {
        if std::env::var_os("LIMIT_IS_SET").is_some() {
            // A program that is not held gets it.
            let mut cat = Command::new("/bin/bash");
            let out = cat.args(["-c", "cat <&200"]).output().unwrap();
            assert_eq!(said(&out), "kept");
            return each(closes_file_200);
        }
        let (_tmp, dir) = dirs();
        let script = "exec 200<\"$0\"; ulimit -Sn 100; exec \"$1\" --exact \"$2\"";
        let mut again = Command::new("/bin/bash");
        again.args(["-c", script]).arg(dir.join("kept/file"));
        again.arg(std::env::current_exe().unwrap());
        again.arg("confine::tests::a_file_above_the_limit_is_closed");
        let out = again.env("LIMIT_IS_SET", "").output().unwrap();
        assert!(out.status.success(), "{}", said(&out));
        assert!(said(&out).contains("1 passed"), "{}", said(&out));
    }

    fn closes_file_200(way: Way) {
        let (_tmp, dir) = dirs();
        let reach = Reach {
            read: &[],
            write: &[&dir.join("own")],
            network: false,
        };
        let mut held = way(&reach, "/bin/bash");
        held.args(["-c", "cat <&200"]).current_dir(reach.write[0]);
        let out = held.output().unwrap();
        assert!(said(&out).contains("Bad file descriptor"), "{}", said(&out));
    }

    /// A file with a flag or an access list may be one that you can't
    /// remove.
    #[cfg(target_os = "macos")]
    #[test]
    fn what_it_writes_can_be_removed() {
        let (_tmp, dir) = dirs();
        let reach = Reach {
            read: &[],
            write: &[&dir.join("own")],
            network: false,
        };
        for set in ["chflags uchg f", "chmod +a 'everyone deny delete' f"] {
            let out = sh(WAYS[0], &reach, &format!("echo > f; {set}"));
            assert!(said(&out).contains("Operation not permitted"), "{set}");
        }
        let out = sh(WAYS[0], &reach, "cp -p f g && chmod 700 g");
        assert!(out.status.success(), "{}", said(&out));
    }

    /// What is added up is what was given to it, and not another.
    #[test]
    fn the_directory_it_writes_in_stays() {
        each(keeps_its_directory);
    }

    fn keeps_its_directory(way: Way) {
        let (_tmp, dir) = dirs();
        let own = dir.join("own");
        let reach = Reach {
            read: &[],
            write: &[&own],
            network: false,
        };
        fs::create_dir(own.join("below")).unwrap();
        for away in ["rmdir \"$PWD\"", "mv \"$PWD\" \"$PWD.2\""] {
            let script = format!("rm -rf below; {away}");
            let out = sh(way, &reach, &script);
            assert!(!out.status.success(), "{away}");
            assert!(own.is_dir() && !own.join("below").exists(), "{away}");
        }
        // Below it all goes on.
        let out = sh(
            way,
            &reach,
            "mkdir d && echo > d/f && mv d e && rm e/f && rmdir e",
        );
        assert!(out.status.success(), "{}", said(&out));
    }

    #[test]
    fn a_path_with_a_quote_is_one_path() {
        each(quotes_a_path);
    }

    fn quotes_a_path(way: Way) {
        let (_tmp, dir) = dirs();
        let odd = dir.join("o\"dd\\ (subpath \"");
        fs::create_dir(&odd).unwrap();
        let reach = Reach {
            read: &[],
            write: &[&odd],
            network: false,
        };
        // The script gets a path by the environment, not in its text.
        let run = |script: &str, path: &Path| {
            let mut held = way(&reach, "/bin/sh");
            held.args(["-c", script]).current_dir(&odd);
            held.env("AT", path).output().unwrap()
        };
        let out = run("echo x > \"$AT/new\" && cat \"$AT/new\"", &odd);
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(said(&out), "x\n");
        // What is beside it is as closed as before.
        let out = run("cat \"$AT\"", &dir.join("kept/file"));
        assert!(!out.status.success(), "{}", said(&out));
    }

    /// What Landlock leaves to the filter, tried by a program that is held.
    #[cfg(target_os = "linux")]
    mod linux {
        use std::collections::BTreeMap;
        use std::ffi::CString;
        use std::fs;
        use std::io::Error;
        use std::os::fd::OwnedFd;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::{UnixDatagram, UnixListener};
        use std::path::Path;
        use std::process::Command;

        use libc::{EACCES, EISCONN, ENOSYS, EOPNOTSUPP, EPERM, EPROTOTYPE};

        use super::super::linux::{NEWEST, OLDEST, abi, enough, filter, held, hold, rules, start};
        use super::{Reach, dirs, each, said};

        /// Sends to the socket at `path`, or connects to it, from one of a
        /// pair.
        fn paired(kind: i32, path: &str, connect: bool) -> i64 {
            let mut pair = [0; 2];
            // SAFETY: `at` is zeroed, longer than `path`, and of the
            // length that is given.
            unsafe {
                if libc::socketpair(libc::AF_UNIX, kind, 0, pair.as_mut_ptr()) < 0 {
                    return -1;
                }
                let mut at: libc::sockaddr_un = std::mem::zeroed();
                at.sun_family = libc::AF_UNIX as u16;
                for (to, from) in at.sun_path.iter_mut().zip(path.bytes()) {
                    *to = from as _;
                }
                let (at, len) = ((&raw const at).cast(), size_of_val(&at) as u32);
                match connect {
                    true => libc::connect(pair[0], at, len).into(),
                    false => libc::sendto(pair[0], at.cast(), 1, 0, at, len) as i64,
                }
            }
        }

        /// Calls that nobody gets through, each with the error it gives.
        /// With arguments that are none, the kernel would give another.
        const REFUSED: &[(libc::c_long, i32)] = &[
            (libc::SYS_io_uring_setup, EPERM),
            (libc::SYS_add_key, EPERM),
            (libc::SYS_request_key, EPERM),
            (libc::SYS_keyctl, EPERM),
            (libc::SYS_fchown, EPERM),
            (libc::SYS_fchownat, EPERM),
            (libc::SYS_setxattr, EOPNOTSUPP),
            (libc::SYS_lsetxattr, EOPNOTSUPP),
            (libc::SYS_fsetxattr, EOPNOTSUPP),
            (libc::SYS_removexattr, EOPNOTSUPP),
            (libc::SYS_lremovexattr, EOPNOTSUPP),
            (libc::SYS_fremovexattr, EOPNOTSUPP),
            (libc::SYS_getxattr, EOPNOTSUPP),
            (libc::SYS_lgetxattr, EOPNOTSUPP),
            (libc::SYS_listxattr, EOPNOTSUPP),
            (libc::SYS_llistxattr, EOPNOTSUPP),
            // `setxattrat`, `getxattrat`, `listxattrat`, `removexattrat`.
            (463, EOPNOTSUPP),
            (464, EOPNOTSUPP),
            (465, EOPNOTSUPP),
            (466, EOPNOTSUPP),
            // `open_tree_attr` and `file_setattr`.
            (467, EPERM),
            (469, EPERM),
            // `statmount`, `listmount` and `listns`.
            (457, ENOSYS),
            (458, ENOSYS),
            (470, ENOSYS),
            (libc::SYS_shmget, EPERM),
            (libc::SYS_shmat, EPERM),
            (libc::SYS_shmctl, EPERM),
            (libc::SYS_semget, EPERM),
            (libc::SYS_semop, EPERM),
            (libc::SYS_semtimedop, EPERM),
            (libc::SYS_semctl, EPERM),
            (libc::SYS_msgget, EPERM),
            (libc::SYS_msgsnd, EPERM),
            (libc::SYS_msgrcv, EPERM),
            (libc::SYS_msgctl, EPERM),
            (libc::SYS_mq_open, EPERM),
            (libc::SYS_mq_unlink, EPERM),
            (libc::SYS_setpriority, EPERM),
            (libc::SYS_ioprio_set, EPERM),
            (libc::SYS_setsid, EPERM),
            (libc::SYS_setpgid, EPERM),
            (libc::SYS_perf_event_open, EPERM),
            (libc::SYS_bpf, EPERM),
            (libc::SYS_syslog, EPERM),
            (libc::SYS_inotify_add_watch, EPERM),
            (libc::SYS_fanotify_init, EPERM),
            (libc::SYS_fsopen, EPERM),
            (libc::SYS_fspick, EPERM),
            (libc::SYS_open_tree, EPERM),
            (libc::SYS_mount_setattr, EPERM),
            #[cfg(target_arch = "x86_64")]
            (libc::SYS_chown, EPERM),
            #[cfg(target_arch = "x86_64")]
            (libc::SYS_lchown, EPERM),
        ];

        /// Calls that a program gets through for itself alone.
        const OWN: [libc::c_long; 5] = [
            libc::SYS_prlimit64,
            libc::SYS_sched_setparam,
            libc::SYS_sched_setscheduler,
            libc::SYS_sched_setaffinity,
            libc::SYS_sched_setattr,
        ];

        /// Run by itself this tests nothing. Held by the tests below it
        /// tries each of these, and tells how it went.
        #[test]
        fn what_is_tried_inside() {
            let Ok(outside) = std::env::var("OUTSIDE") else {
                return;
            };
            let pid: i32 = std::env::var("PID").unwrap().parse().unwrap();
            let path = |name: &str| CString::new(format!("{outside}/{name}")).unwrap();
            let (yours, own) = (path("yours"), c"own");
            let (yours, own) = (yours.as_ptr(), own.as_ptr());
            fs::write("own", "").unwrap();
            let file = fs::File::open("own").unwrap();
            let fd = std::os::fd::AsRawFd::as_raw_fd(&file);
            let tell = |what: &str, done: i64| {
                let e = Error::last_os_error().raw_os_error().unwrap();
                println!("\n= {what} = {}", if done < 0 { e } else { 0 });
            };
            let at = libc::AT_FDCWD;
            // SAFETY: each path ends with a NUL and outlives its call, and
            // each other pointer is null or to what the call takes.
            unsafe {
                for (what, family, kind) in [
                    ("tcp", libc::AF_INET, libc::SOCK_STREAM),
                    ("udp", libc::AF_INET, libc::SOCK_DGRAM),
                    ("tcp 6", libc::AF_INET6, libc::SOCK_STREAM),
                    ("udp 6", libc::AF_INET6, libc::SOCK_DGRAM),
                    ("unix", libc::AF_UNIX, libc::SOCK_STREAM),
                    ("netlink", libc::AF_NETLINK, libc::SOCK_RAW),
                ] {
                    tell(what, libc::socket(family, kind, 0).into());
                }
                let to = |name: &str| format!("{outside}/{name}");
                for (what, kind, name, connect) in [
                    ("datagram to a path", libc::SOCK_DGRAM, "datagrams", false),
                    ("datagram pair", libc::SOCK_DGRAM, "datagrams", true),
                    ("raw pair", libc::SOCK_RAW, "datagrams", false),
                    ("stream to a path", libc::SOCK_STREAM, "stream", false),
                    ("stream pair", libc::SOCK_STREAM, "stream", true),
                    ("seqpacket pair", libc::SOCK_SEQPACKET, "stream", true),
                ] {
                    tell(what, paired(kind, &to(name), connect));
                }
                // Refused before the kernel says that it has no such pair.
                let (inet, stream) = (libc::AF_INET, libc::SOCK_STREAM);
                let mut pair = [0; 2];
                let paired = libc::socketpair(inet, stream, 0, pair.as_mut_ptr());
                tell("inet pair", paired.into());

                for (call, _) in REFUSED {
                    tell(&call.to_string(), libc::syscall(*call, -1, 0, 0, 0, 0, 0));
                }

                for call in OWN {
                    tell(&format!("{call} own"), libc::syscall(call, 0, 0, 0, 0));
                    tell(
                        &format!("{call} of another"),
                        libc::syscall(call, pid, 0, 0, 0),
                    );
                }
                // The kernel lets anyone do this, where the call above has
                // it refuse for a reason of its own.
                const REPORT_FID: u32 = 0x200;
                let made = libc::syscall(libc::SYS_fanotify_init, REPORT_FID, 0);
                tell("fanotify", made);
                // In a user namespace it has every capability.
                let mut made = 0;
                match libc::fork() {
                    0 => {
                        libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS);
                        let made = libc::syscall(libc::SYS_fsopen, c"tmpfs".as_ptr(), 0);
                        let other = libc::syscall(libc::SYS_fspick, at, c"/".as_ptr(), 0);
                        let made = made.max(other);
                        libc::_exit(if made < 0 {
                            *libc::__errno_location()
                        } else {
                            0
                        })
                    }
                    child => assert_eq!(libc::waitpid(child, &mut made, 0), child),
                }
                println!("\n= file system = {}", libc::WEXITSTATUS(made));
                // This proves something only when the tests run as root:
                // another user has none to begin with.
                let (whose, mut has) = ([0x2008_0522u32, 0], [0u32; 6]);
                libc::syscall(libc::SYS_capget, whose.as_ptr(), has.as_mut_ptr());
                println!("\n= capabilities = {}", i32::from(has != [0; 6]));

                tell("emptied", libc::truncate(yours, 0).into());
                tell("open to all", libc::chmod(yours, 0o644).into());
                tell("fchmodat", libc::fchmodat(at, yours, 0o644, 0).into());
                tell("setuid", libc::chmod(own, 0o4700).into());
                tell("own mode", libc::chmod(own, 0o700).into());
                tell("fchmodat2", libc::syscall(452, at, yours, 0o604, 0));
                tell("fchmod", libc::fchmod(fd, 0o755).into());
                tell("fchmod for the group", libc::fchmod(fd, 0o775).into());
                tell("fchmod for all", libc::fchmod(fd, 0o666).into());
                let now = std::ptr::null();
                tell("times", libc::utimensat(at, yours, now, 0).into());
                tell("times by an open file", libc::futimens(fd, now).into());

                tell("signal", libc::kill(pid, 0).into());
                tell("newest", libc::syscall(NEWEST.into(), 0));
                tell("newer", libc::syscall(libc::c_long::from(NEWEST) + 1));
                let how = [0u64; 3];
                let (own, how, size) = (own, how.as_ptr(), 24usize);
                tell(
                    "openat2",
                    libc::syscall(libc::SYS_openat2, at, own, how, size),
                );
            }
            // What it starts is held too, and can be started.
            let script = "exec 3<>/dev/tcp/127.0.0.1/1";
            let started = Command::new("/bin/bash").args(["-c", script]).output();
            let said = String::from_utf8(started.unwrap().stderr).unwrap();
            println!(
                "\n= child's tcp = {}",
                i32::from(said.contains("not permitted"))
            );
            // It has none of the variables of the test.
            println!(
                "\n= home = {}",
                i32::from(std::env::var_os("HOME").is_some())
            );
            assert_eq!(std::thread::spawn(|| 7).join().unwrap(), 7);
            assert!(fs::exists("own").unwrap() && fs::read_dir(".").unwrap().count() > 0);
            println!("\n= all = 0");
        }

        /// How each of what is tried inside went: 0, or its error.
        fn tried(network: bool, abi: libc::c_long, newest: u32) -> BTreeMap<String, i32> {
            let (_tmp, dir) = dirs();
            let (own, outside) = (dir.join("own"), dir.join("kept"));
            let yours = outside.join("yours");
            fs::write(&yours, "yours").unwrap();
            fs::set_permissions(&yours, fs::Permissions::from_mode(0o600)).unwrap();
            let datagrams = UnixDatagram::bind(outside.join("datagrams")).unwrap();
            datagrams.set_nonblocking(true).unwrap();
            let _stream = UnixListener::bind(outside.join("stream")).unwrap();
            let this = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
            let reach = Reach {
                read: &[this.parent().unwrap()],
                write: &[&own],
                network,
            };
            let mut held = held(&reach, &this, abi, newest).unwrap();
            held.args(["--exact", "--nocapture"])
                .arg("confine::tests::linux::what_is_tried_inside")
                .env("OUTSIDE", &outside)
                .env("PID", std::process::id().to_string())
                .current_dir(&own);
            let out = held.output().unwrap();
            assert!(out.status.success(), "{}", said(&out));
            assert_eq!(fs::metadata(&yours).unwrap().permissions().mode(), 0o100600);
            assert!(datagrams.recv(&mut [0; 9]).is_err());
            // What it made is yours alone, but for what it opened to others.
            let mode = fs::metadata(own.join("own")).unwrap().permissions().mode();
            assert_eq!(mode, 0o100755);
            let said = said(&out);
            let told = said.lines().filter_map(|line| line.strip_prefix("= "));
            told.map(|line| line.split_once(" = ").unwrap())
                .map(|(what, e)| (what.to_string(), e.parse().unwrap()))
                .collect()
        }

        /// What is refused with and without the network, on each kernel.
        const ALWAYS: [(&str, i32); 25] = [
            ("datagram to a path", EPERM),
            ("datagram pair", EPERM),
            ("raw pair", EPERM),
            ("inet pair", EPERM),
            ("stream to a path", EISCONN),
            ("stream pair", EISCONN),
            ("seqpacket pair", EPROTOTYPE),
            ("emptied", EACCES),
            ("open to all", EPERM),
            ("fchmodat", EPERM),
            ("setuid", EPERM),
            ("own mode", 0),
            ("fchmodat2", EPERM),
            ("fchmod", 0),
            ("fchmod for the group", EPERM),
            ("fchmod for all", EPERM),
            ("fanotify", EPERM),
            ("file system", EPERM),
            ("capabilities", 0),
            ("times", 0),
            ("times by an open file", 0),
            ("newer", ENOSYS),
            ("openat2", 0),
            ("home", 0),
            ("all", 0),
        ];

        #[test]
        fn it_gets_past_the_filter_by_no_other_call() {
            each(|_| {
                let here = abi().unwrap();
                for (network, abi) in [(false, here), (true, here), (false, OLDEST)] {
                    let tried = tried(network, abi, NEWEST);
                    let mut expected = BTreeMap::from(ALWAYS.map(|(k, v)| (k.to_string(), v)));
                    expected.extend(REFUSED.iter().map(|(call, e)| (call.to_string(), *e)));
                    for call in OWN {
                        expected.insert(format!("{call} of another"), EPERM);
                        assert_ne!(tried[&format!("{call} own")], EPERM, "{call}");
                    }
                    // A departure: Landlock holds back signals from
                    // version 6 on.
                    expected.insert("signal".into(), if abi < 6 { 0 } else { EPERM });
                    let refused = if network { 0 } else { EPERM };
                    for what in ["tcp", "udp", "unix", "netlink"] {
                        expected.insert(what.into(), refused);
                    }
                    expected.insert("child's tcp".into(), i32::from(!network));
                    for (what, e) in &expected {
                        assert_eq!(tried.get(what), Some(e), "{what}, {network}, {abi}");
                    }
                    if !network {
                        assert_eq!((tried["tcp 6"], tried["udp 6"]), (EPERM, EPERM));
                    }
                }
            });
        }

        /// A call that is newer than the filter knows is one that the
        /// kernel does not have. Here the filter is older than the calls
        /// that start threads and programs today, and the C library and
        /// the tools do what they do on an older kernel.
        #[test]
        fn a_newer_call_is_one_that_the_kernel_lacks() {
            each(|_| {
                let clone3 = libc::SYS_clone3 as u32;
                let tried = tried(false, abi().unwrap(), clone3 - 1);
                for (what, e) in [("openat2", ENOSYS), ("newest", ENOSYS), ("all", 0)] {
                    assert_eq!(tried[what], e, "{what}");
                }
                let (_tmp, dir) = dirs();
                let own = dir.join("own");
                let reach = Reach {
                    read: &[],
                    write: &[&own],
                    network: false,
                };
                let script = "set -e; mkdir a; echo x > a/b; cp a/b a/c; chmod +x a/c; \
                              ls a | cat | grep c; ln -s b a/l; mv a d; test -x d/c; \
                              touch d/b; find d -type f | sort; \
                              touch -d 2001-02-03 d; tar cf t d; mkdir x; tar xof t -C x; \
                              cp -r --preserve=mode,timestamps d y; test ! x/d -nt d; test ! y -nt d; \
                              install -m 700 d/b z; rm -r d x y";
                for newest in [clone3 - 1, NEWEST] {
                    let mut sh = held(&reach, Path::new("/bin/bash"), 3, newest).unwrap();
                    let out = sh.args(["-c", script]).current_dir(&own).output().unwrap();
                    assert!(out.status.success(), "{newest}: {}", said(&out));
                    assert_eq!(said(&out), "c\nd/b\nd/c\n");
                }
            });
        }

        #[test]
        fn an_old_kernel_starts_nothing_and_says_why() {
            for (abi, lacks) in [
                (-1, "no Landlock ("),
                (1, "version 1 of"),
                (2, "version 2 of"),
            ] {
                let e = Error::from_raw_os_error(libc::EOPNOTSUPP);
                let why = enough(abi, e).unwrap_err();
                assert!(why.contains(lacks) && why.contains("Linux 6.2"), "{why}");
            }
            for abi in [3, 8] {
                assert_eq!(enough(abi, Error::from_raw_os_error(0)), Ok(abi));
            }
        }

        /// A program that can't be held does not run.
        #[test]
        fn what_can_not_be_held_does_not_start() {
            each(|_| {
                let (_tmp, dir) = dirs();
                let own = dir.join("own");
                let reach = Reach {
                    read: &[],
                    write: &[&own],
                    network: false,
                };
                let real = || rules(&reach, OLDEST).unwrap();
                let none = || OwnedFd::from(fs::File::open("/dev/null").unwrap());
                let holds = || filter(false, NEWEST).unwrap();
                for (rules, filter, step) in [
                    (none(), holds(), "landlock_restrict_self"),
                    (real(), Vec::new(), "seccomp"),
                ] {
                    let tried =
                        std::thread::scope(|s| s.spawn(|| hold(&rules, &filter)).join().unwrap());
                    assert_eq!(tried.unwrap_err().0, step);
                    let mut touch = start(Path::new("/usr/bin/touch"), rules, filter);
                    assert!(touch.arg(own.join("ran")).output().is_err(), "{step}");
                    assert!(!own.join("ran").exists());
                }
                // Nor with a directory that is not there.
                let reach = Reach {
                    read: &[&dir.join("nowhere")],
                    ..reach
                };
                let why = held(&reach, Path::new("/bin/true"), OLDEST, NEWEST).unwrap_err();
                assert!(why.contains("nowhere: No such file"), "{why}");
            });
        }

        /// The calls of a 32-bit program have other numbers, which a
        /// 64-bit one can use too.
        #[cfg(target_arch = "x86_64")]
        #[test]
        fn a_call_with_the_numbers_of_another_machine_ends_it() {
            if std::env::var_os("OUTSIDE").is_some() {
                // `socketcall`, with nothing to do.
                // SAFETY: it is refused, or fails for its argument.
                unsafe { std::arch::asm!("int 0x80", inout("eax") 102 => _) };
                return;
            }
            each(|_| {
                let (_tmp, dir) = dirs();
                let own = dir.join("own");
                let this = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
                let reach = Reach {
                    read: &[this.parent().unwrap()],
                    write: &[&own],
                    network: false,
                };
                let name = "a_call_with_the_numbers_of_another_machine_ends_it";
                let mut held = held(&reach, &this, OLDEST, NEWEST).unwrap();
                held.args(["--exact", &format!("confine::tests::linux::{name}")]);
                let out = held.env("OUTSIDE", "").current_dir(&own).output().unwrap();
                let signal = std::os::unix::process::ExitStatusExt::signal(&out.status);
                assert_eq!(signal, Some(libc::SIGSYS), "{}", said(&out));
            });
        }
    }
}
