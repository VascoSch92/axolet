//! A listing and a search, walked by file descriptor.
//!
//! Between the moment a name is listed and the moment it is opened, what
//! it names can be replaced: a directory or a file by a link that leads
//! out, a file by a FIFO that never answers. So only the directory asked
//! for is opened by its path. Everything below it is opened from its
//! parent's descriptor, without following a link and without waiting, and
//! the open handle says what it is. A directory that is moved while it is
//! read is still read where it is.
//!
//! One gap stays, the one `read_file` has. The directory asked for is
//! opened by its path after the check that the path is canonical. A link
//! at its end is not followed, but a directory above it that is replaced
//! by a link between the check and the open is.

use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use kernel::Grant;
use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;

use crate::ignore::Ignore;
use crate::secret_names::may_hold_secret;
use crate::{
    DirEntry, EntryKind, LINE_LIMIT, Listing, Live, Match, Matches, Result, alive, failed,
};

/// How many bytes of one line a search holds at a time. A longer line is
/// searched in pieces of this size. It is also how much a search reads
/// between two checks of its grant.
const LINE_PIECE: u64 = 1 << 20;

/// How many bytes of a `.gitignore` a search reads.
const IGNORE_LIMIT: u64 = 1 << 20;

/// How many directories below the one searched a search goes down. Each
/// level holds a descriptor and a frame of the stack, and nothing else
/// bounds how deep a tree is when no path is used.
const DEPTH_LIMIT: usize = 100;

/// How a directory is opened, and a file: not through a link, and without
/// waiting, as the open of a FIFO would for a writer.
const DIR: OFlags = FILE.union(OFlags::DIRECTORY);
const FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

/// The entries of the directory at `path`: the first `limit` by name.
pub(crate) fn list(path: &str, limit: usize) -> Result<Listing> {
    let dir = rustix::fs::open(path, DIR, Mode::empty()).map_err(failed)?;
    let mut found = Listing::default();
    for (name, kind) in entries(&dir).map_err(failed)? {
        let name = name.to_string_lossy().into_owned();
        if may_hold_secret(&name) {
            found.hidden += 1;
        } else if found.entries.len() < limit {
            found.entries.push(DirEntry { name, kind });
        } else {
            found.more += 1;
        }
    }
    Ok(found)
}

/// The lines that contain `text` in the files below the directory at
/// `path`: the first `limit`.
pub(crate) fn search(
    live: &dyn Live,
    g: &Grant,
    path: &str,
    text: &[u8],
    limit: usize,
) -> Result<Matches> {
    let dir = rustix::fs::open(path, DIR, Mode::empty()).map_err(failed)?;
    let top = entries(&dir).map_err(failed)?;
    let mut search = Search {
        live,
        g,
        text,
        limit,
        ignores: Vec::new(),
        found: Matches::default(),
    };
    search.dir(&dir, "", top)?;
    Ok(search.found)
}

/// A search on its way down a tree.
struct Search<'a> {
    live: &'a dyn Live,
    g: &'a Grant,
    text: &'a [u8],
    limit: usize,
    /// The `.gitignore` of each directory from the one searched down to
    /// the one being read, with that directory's path from the first:
    /// empty, or ending in `/`.
    ignores: Vec<(String, Ignore)>,
    found: Matches,
}

impl Search<'_> {
    /// Searches the open directory `dir`, whose entries are `entries` and
    /// whose path from the directory searched is `rel`. `Ok(false)` once
    /// the limit is passed. What can't be opened below it is skipped, and
    /// so is what lies deeper than [`DEPTH_LIMIT`].
    fn dir(
        &mut self,
        dir: &OwnedFd,
        rel: &str,
        entries: Vec<(OsString, EntryKind)>,
    ) -> Result<bool> {
        let ignore = entries
            .iter()
            .any(|(name, kind)| name == ".gitignore" && *kind == EntryKind::File)
            .then(|| open_file(dir, OsStr::new(".gitignore")))
            .flatten()
            .map_or_else(|| Ignore::parse(""), read_ignore);
        self.ignores.push((rel.into(), ignore));
        let mut go_on = true;
        for (name, kind) in entries {
            alive(self.live, self.g)?;
            let below = format!("{rel}{}", name.to_string_lossy());
            if may_hold_secret(&name.to_string_lossy()) {
                self.found.hidden += 1;
                continue;
            }
            // Only files and directories: a symlink is not followed. What
            // an entry was when it was listed only says how to open it.
            let is_dir = match kind {
                EntryKind::Dir => true,
                EntryKind::File => false,
                EntryKind::Symlink | EntryKind::Other => continue,
            };
            if self.ignored(&below, is_dir) {
                continue;
            }
            go_on = if !is_dir {
                match open_file(dir, &name) {
                    Some(file) => self.file(file, &below)?,
                    None => true,
                }
            } else if self.ignores.len() > DEPTH_LIMIT {
                true
            } else {
                let inside = rustix::fs::openat(dir, &name, DIR, Mode::empty())
                    .map_err(io::Error::from)
                    .and_then(|inside| Ok((self::entries(&inside)?, inside)));
                match inside {
                    Ok((entries, inside)) => self.dir(&inside, &format!("{below}/"), entries)?,
                    Err(_) => true,
                }
            };
            if !go_on {
                break;
            }
        }
        self.ignores.pop();
        Ok(go_on)
    }

    /// Whether a `.gitignore` names `path`, given from the directory
    /// searched. The file nearest to `path` that says something decides.
    fn ignored(&self, path: &str, is_dir: bool) -> bool {
        self.ignores
            .iter()
            .rev()
            .find_map(|(dir, ignore)| ignore.names(&path[dir.len()..], is_dir))
            .unwrap_or(false)
    }

    /// Searches `file`, whose path from the directory searched is `rel`,
    /// line by line. `Ok(false)` once the limit is passed. A file with a
    /// NUL in what is read of it first is binary, as git tells it, and is
    /// skipped. The grant is checked once for each [`LINE_PIECE`] read, so
    /// a stop ends the search inside a file too (V5).
    fn file(&mut self, file: File, rel: &str) -> Result<bool> {
        let mut file = BufReader::new(file);
        if !file.fill_buf().is_ok_and(|head| !head.contains(&0)) {
            return Ok(true);
        }
        // What is searched now: a line, or a piece of one after the end of
        // the piece before it.
        let mut piece = Vec::new();
        // The start of the line, once it is longer than one piece.
        let mut head: Option<Vec<u8>> = None;
        let mut number = 1;
        // The line being read has matched in a piece before this one.
        let mut matched = false;
        let mut unchecked = 0;
        loop {
            let read = file.by_ref().take(LINE_PIECE).read_until(b'\n', &mut piece);
            let Ok(read @ 1..) = read else {
                return Ok(true);
            };
            unchecked += read as u64;
            if unchecked >= LINE_PIECE {
                alive(self.live, self.g)?;
                unchecked = 0;
            }
            if !matched && piece.windows(self.text.len()).any(|w| w == self.text) {
                if self.found.matches.len() == self.limit {
                    self.found.cut = true;
                    return Ok(false);
                }
                matched = true;
                self.found.matches.push(Match {
                    path: rel.into(),
                    line: number,
                    text: shown(head.as_deref().unwrap_or(&piece)),
                });
            }
            if piece.ends_with(b"\n") {
                number += 1;
                matched = false;
                head = None;
                piece.clear();
            } else {
                // The line goes on. Keep its start, which is what a match
                // in it shows, with room for a character cut at the limit.
                // And keep the end of this piece: the text may lie across
                // this piece and the next.
                head.get_or_insert_with(|| piece[..piece.len().min(LINE_LIMIT + 4)].to_vec());
                let kept = piece.len().min(self.text.len() - 1);
                piece.drain(..piece.len() - kept);
            }
        }
    }
}

/// The regular files of the directory `below` under `root`, each by its
/// name and open. Only `root` is opened by its path. The directories
/// below it and each file are opened from their parent's descriptor,
/// without following a link: what was left there by a program that is not
/// trusted is read where it is, and a link that leads out is no file.
pub fn files_in(root: &Path, below: &[&str]) -> io::Result<Vec<(OsString, File)>> {
    let mut dir = rustix::fs::open(root, DIR, Mode::empty())?;
    for name in below {
        dir = rustix::fs::openat(&dir, *name, DIR, Mode::empty())?;
    }
    let mut files = Vec::new();
    for (name, _) in entries(&dir)? {
        if let Some(file) = open_file(&dir, &name) {
            files.push((name, file));
        }
    }
    Ok(files)
}

/// How many bytes of the disk the files below the directory at `root`
/// take. A program may be writing there: what is gone counts nothing. An
/// error if not all of it can be added up: `root` is gone, a directory
/// can't be read or lies deeper than [`DEPTH_LIMIT`], or it is not done at
/// `until`. A link counts as itself.
pub(crate) fn size(root: &Path, until: Instant) -> io::Result<u64> {
    let dir = rustix::fs::open(root, DIR, Mode::empty())?;
    size_below(&dir, 0, until)
}

/// No error if what was to be opened is not there any more, or another
/// file has its name.
fn gone(e: Errno) -> io::Result<()> {
    match e {
        Errno::NOENT | Errno::NOTDIR | Errno::LOOP => Ok(()),
        e => Err(e.into()),
    }
}

// The fields are of other types on macOS than on Linux.
#[allow(clippy::unnecessary_cast)]
fn size_below(dir: &OwnedFd, depth: usize, until: Instant) -> io::Result<u64> {
    let mut size = 0;
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if Instant::now() >= until {
            return Err(io::Error::other("it takes too long"));
        }
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let about = match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(about) => about,
            Err(e) => {
                gone(e)?;
                continue;
            }
        };
        let takes = about.st_blocks as u64 * 512;
        if FileType::from_raw_mode(about.st_mode) != FileType::Directory {
            // A file with two names is met twice.
            size += takes / (about.st_nlink as u64).max(1);
            continue;
        }
        size += takes;
        if depth == DEPTH_LIMIT {
            return Err(io::Error::other("its directories are too deep"));
        }
        match rustix::fs::openat(dir, name, DIR, Mode::empty()) {
            Ok(inside) => size += size_below(&inside, depth + 1, until)?,
            Err(e) => gone(e)?,
        }
    }
    Ok(size)
}

/// How long [`remove`] tries.
const REMOVING: Duration = Duration::from_secs(60);

/// Removes the directory at `root` and all that is in it, also what a
/// program left there that wants it to stay, or that still writes there: a
/// directory with no rights gets them back first. Only `root` is taken by
/// its path. What is below is taken by its name in an open directory, and
/// no link is followed.
///
/// What a directory holds is moved up into `root` before the directory is
/// removed. So a tree of any depth needs two open directories at a time,
/// and no stack.
pub fn remove(root: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return fs::remove_file(root);
    }
    usable(CWD, root.as_os_str())?;
    let top = rustix::fs::open(root, DIR, Mode::empty())?;
    let until = Instant::now() + REMOVING;
    let in_time = || match Instant::now() < until {
        true => Ok(()),
        false => Err(io::Error::other("it takes too long")),
    };
    let mut moved = 0u64;
    loop {
        let all = entries(&top)?;
        if all.is_empty() {
            return fs::remove_dir(root);
        }
        let mut failed = None;
        let mut done = false;
        for (name, kind) in all {
            if let Err(late) = in_time() {
                return Err(failed.unwrap_or(late));
            }
            let mut take = || -> io::Result<()> {
                if kind != EntryKind::Dir {
                    return Ok(rustix::fs::unlinkat(&top, &name, AtFlags::empty())?);
                }
                usable(top.as_fd(), &name)?;
                let dir = rustix::fs::openat(&top, &name, DIR, Mode::empty())?;
                for (inside, kind) in entries(&dir)? {
                    in_time()?;
                    if kind != EntryKind::Dir {
                        rustix::fs::unlinkat(&dir, &inside, AtFlags::empty())?;
                        continue;
                    }
                    // To move a directory is to write in it.
                    usable(dir.as_fd(), &inside)?;
                    // A program may have taken the name, also for `dir`.
                    loop {
                        moved += 1;
                        let to = format!(".axolet-{moved}");
                        match rustix::fs::renameat(&dir, &inside, &top, to) {
                            Err(Errno::NOTEMPTY | Errno::EXIST) => in_time()?,
                            moved => break moved?,
                        }
                    }
                    done = true;
                }
                Ok(rustix::fs::unlinkat(&top, &name, AtFlags::REMOVEDIR)?)
            };
            match take() {
                Ok(()) => done = true,
                Err(e) => failed = Some(e),
            }
        }
        // It may have changed meanwhile: then there is something to do.
        if let (false, Some(e)) = (done, failed) {
            return Err(e);
        }
    }
}

/// Gives the owner every right on the directory `name` in `dir`, and
/// nobody else any. A link of that name is not followed.
fn usable(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    let name = CString::new(name.as_bytes())?;
    let (dir, link) = (dir.as_raw_fd(), libc::AT_SYMLINK_NOFOLLOW);
    // By `libc`: `rustix` can't do it without following a link on Linux.
    // SAFETY: the name ends with a NUL, and `dir` is open.
    match unsafe { libc::fchmodat(dir, name.as_ptr(), 0o700, link) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// How much of a workspace is copied, in bytes and in files.
pub(crate) const COPY_LIMIT: u64 = 256 << 20;
pub(crate) const COPY_FILES: usize = 100_000;

/// What a run left in the workspace at `root`: every regular file, to be
/// copied into another one. A link is left out, wherever it leads, and so is
/// what can't be opened, has a name that is not UTF-8 or lies deeper than
/// [`DEPTH_LIMIT`]: a program that is not trusted made these. `None` if that
/// is more than 256 MiB or 100,000 files.
pub fn left_in(root: &Path) -> Result<Option<Vec<crate::File>>> {
    let mut left = Vec::new();
    let mut size = 0;
    let dir = rustix::fs::open(root, DIR, Mode::empty()).map_err(failed)?;
    let all = copy(&dir, "", 0, &mut size, &mut left)?;
    Ok(all.then_some(left))
}

/// Whether there was room for all of it.
fn copy(
    dir: &OwnedFd,
    rel: &str,
    depth: usize,
    size: &mut u64,
    left: &mut Vec<crate::File>,
) -> Result<bool> {
    for (name, kind) in entries(dir).map_err(failed)? {
        let Some(path) = name.to_str().map(|name| format!("{rel}{name}")) else {
            continue;
        };
        if kind == EntryKind::Dir && depth < DEPTH_LIMIT {
            if let Ok(inside) = rustix::fs::openat(dir, &name, DIR, Mode::empty())
                && !copy(&inside, &format!("{path}/"), depth + 1, size, left)?
            {
                return Ok(false);
            }
        } else if kind == EntryKind::File
            && let Some(file) = open_file(dir, &name)
        {
            let about = file.metadata().map_err(failed)?;
            let mut data = Vec::new();
            let mut most = file.take(COPY_LIMIT + 1 - *size);
            *size += most.read_to_end(&mut data).map_err(failed)? as u64;
            if *size > COPY_LIMIT || left.len() == COPY_FILES {
                return Ok(false);
            }
            left.push(crate::File {
                path,
                data,
                executable: about.permissions().mode() & 0o100 != 0,
                modified: about.modified().ok(),
            });
        }
    }
    Ok(true)
}

/// The entries of the open directory `dir`, by name, and what each one
/// is, without following it.
fn entries(dir: &OwnedFd) -> io::Result<Vec<(OsString, EntryKind)>> {
    let mut entries = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let kind = match entry.file_type() {
            // Not every file system says what an entry is with its name.
            FileType::Unknown => rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_or(FileType::Unknown, |s| FileType::from_raw_mode(s.st_mode)),
            kind => kind,
        };
        let kind = match kind {
            FileType::Symlink => EntryKind::Symlink,
            FileType::Directory => EntryKind::Dir,
            FileType::RegularFile => EntryKind::File,
            _ => EntryKind::Other,
        };
        entries.push((OsStr::from_bytes(name.to_bytes()).to_owned(), kind));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

/// The regular file `name` in the open directory `dir`, if it is one and
/// can be opened. The open handle says what it is, so a link, a FIFO or a
/// directory put there since it was listed is left alone.
fn open_file(dir: &OwnedFd, name: &OsStr) -> Option<File> {
    let file = rustix::fs::openat(dir, name, FILE, Mode::empty()).ok()?;
    let kind = FileType::from_raw_mode(rustix::fs::fstat(&file).ok()?.st_mode);
    (kind == FileType::RegularFile).then(|| File::from(file))
}

/// The patterns of the `.gitignore` in `file`: those that can be read.
fn read_ignore(file: File) -> Ignore {
    let mut text = Vec::new();
    let _ = file.take(IGNORE_LIMIT).read_to_end(&mut text);
    Ignore::parse(&String::from_utf8_lossy(&text))
}

/// A matched line as a search returns it: without its end, as lossy UTF-8,
/// cut at [`LINE_LIMIT`] before a character that doesn't fit whole.
fn shown(line: &[u8]) -> String {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let mut text = String::from_utf8_lossy(line).into_owned();
    let mut end = text.len().min(LINE_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::RenameFlags;
    use std::os::unix::fs::symlink;
    use std::thread;

    /// Whatever rights are left on it, and deeper than files can be open
    /// at a time. What a link names stays as it is.
    #[test]
    fn a_directory_that_wants_to_stay_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, other) = (tmp.path().join("dir"), tmp.path().join("other"));
        for d in [&dir, &other] {
            fs::create_dir(d).unwrap();
        }
        fs::write(other.join("yours"), "yours").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o500)).unwrap();
        fs::create_dir_all(dir.join("d/".repeat(300))).unwrap();
        for (n, mode) in [0o000, 0o300, 0o500].into_iter().enumerate() {
            for d in [dir.join(format!("{n}")), dir.join(format!("d/d/{n}"))] {
                fs::create_dir_all(d.join("in")).unwrap();
                fs::write(d.join("in/file"), "x").unwrap();
                symlink(&other, d.join("link")).unwrap();
                fs::set_permissions(d.join("in"), fs::Permissions::from_mode(mode)).unwrap();
                fs::set_permissions(d, fs::Permissions::from_mode(mode)).unwrap();
            }
        }
        symlink(&other, dir.join("link")).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        remove(&dir).unwrap();
        assert!(!dir.exists());
        // A link in its place goes, and not what it names.
        symlink(&other, &dir).unwrap();
        remove(&dir).unwrap();
        assert!(!dir.is_symlink());
        fs::write(&dir, "").unwrap();
        remove(&dir).unwrap();
        // Nor do the names that `remove` itself gives keep it.
        for n in 1..4 {
            fs::create_dir_all(dir.join(format!(".axolet-{n}/a/b"))).unwrap();
        }
        remove(&dir).unwrap();
        assert!(!dir.exists());
        let mode = fs::metadata(&other).unwrap().permissions().mode() & 0o777;
        // Its own directory is removed only so.
        fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(mode, 0o500);
        assert_eq!(fs::read(other.join("yours")).unwrap(), b"yours");
    }

    /// While a program puts a link in the place of a directory again and
    /// again, nothing outside is changed.
    #[test]
    fn a_directory_that_changes_leads_nowhere_else() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, other) = (tmp.path().join("dir"), tmp.path().join("other"));
        fs::create_dir_all(other.join("in")).unwrap();
        fs::write(other.join("in/yours"), "yours").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o755)).unwrap();
        thread::scope(|s| {
            let changes = s.spawn(|| {
                let (d, link) = (dir.join("d"), dir.join("e"));
                for _ in 0..2_000 {
                    let _ = fs::create_dir_all(d.join("in"));
                    let _ = symlink(&other, &link);
                    for _ in 0..20 {
                        let swap = RenameFlags::EXCHANGE;
                        let _ = rustix::fs::renameat_with(CWD, &d, CWD, &link, swap);
                    }
                }
            });
            while !changes.is_finished() {
                let _ = remove(&dir);
            }
        });
        assert_eq!(
            fs::metadata(&other).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(fs::read(other.join("in/yours")).unwrap(), b"yours");
    }
}
