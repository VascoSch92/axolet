//! Open each component relative to the previous directory. Keep that
//! directory open across the version check and the final create or rename.
//! An absolute path checked earlier is never used to open the file.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use rustix::fs::{self, AtFlags, Mode, OFlags};
use rustix::io::Errno;

use crate::{FILE_LIMIT, GatewayError, Result, failed, version};

const OPEN: OFlags = OFlags::CLOEXEC
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NOCTTY)
    .union(OFlags::NONBLOCK);
const CREATE: OFlags = OPEN
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::WRONLY);

/// To pass through a directory needs only search permission on it, as for
/// any path. To open it for reading would also need read permission.
#[cfg(any(target_os = "linux", target_os = "android"))]
const SEARCH: OFlags = OFlags::PATH;
#[cfg(target_vendor = "apple")]
const SEARCH: OFlags = OFlags::from_bits_retain(libc::O_SEARCH as _);
#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
const SEARCH: OFlags = OFlags::RDONLY;

fn changed() -> GatewayError {
    GatewayError::NotGranted("the file or a directory above it changed".into())
}

fn opening(error: Errno) -> GatewayError {
    match error {
        Errno::LOOP => changed(),
        _ => failed(error),
    }
}

/// The directory at `path`, to open or change what is in it by name.
fn directory(path: &Path) -> Result<OwnedFd> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(changed());
    }
    let flags = OPEN | SEARCH | OFlags::DIRECTORY;
    let mut dir = fs::open("/", flags, Mode::empty()).map_err(opening)?;
    for part in components {
        let Component::Normal(name) = part else {
            return Err(changed());
        };
        dir = fs::openat(&dir, name, flags, Mode::empty()).map_err(opening)?;
    }
    Ok(dir)
}

/// The same, to list what is in it.
pub(super) fn readable(path: &Path) -> Result<OwnedFd> {
    let flags = OPEN | OFlags::RDONLY | OFlags::DIRECTORY;
    fs::openat(directory(path)?, ".", flags, Mode::empty()).map_err(opening)
}

/// A grant names a path. Bind it to a parent directory when the effect starts.
pub(super) struct Target<'a> {
    parent: &'a Path,
    dir: OwnedFd,
    name: &'a OsStr,
    bounded: bool,
}

impl<'a> Target<'a> {
    pub(super) fn new(path: &'a Path, bounded: bool) -> Result<Self> {
        let parent = path.parent().ok_or_else(changed)?;
        let name = path.file_name().ok_or_else(changed)?;
        Ok(Self {
            parent,
            dir: directory(parent)?,
            name,
            bounded,
        })
    }

    fn check_parent(&self) -> Result<()> {
        let before = fs::fstat(&self.dir).map_err(failed)?;
        let after = fs::fstat(directory(self.parent).map_err(|_| changed())?).map_err(failed)?;
        if (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino) {
            return Err(changed());
        }
        Ok(())
    }

    /// Check the handle, including the length limit, even after a successful
    /// metadata check on the path. Opening a substituted FIFO must not wait.
    pub(super) fn open(&self) -> Result<Option<File>> {
        let file = match fs::openat(&self.dir, self.name, OPEN | OFlags::RDONLY, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(opening(e)),
        };
        let meta = file.metadata().map_err(failed)?;
        if !meta.is_file() || (self.bounded && meta.len() > FILE_LIMIT) {
            return Err(GatewayError::NotGranted(
                "expected a regular file within the size limit".into(),
            ));
        }
        Ok(Some(file))
    }

    fn contents(&self, file: &File) -> Result<Vec<u8>> {
        let limit = if self.bounded { FILE_LIMIT } else { u64::MAX };
        let mut data = Vec::new();
        file.take(limit.saturating_add(1))
            .read_to_end(&mut data)
            .map_err(failed)?;
        if data.len() as u64 > limit {
            return Err(GatewayError::NotGranted(
                "file grew beyond the size limit".into(),
            ));
        }
        Ok(data)
    }

    pub(super) fn read(&self, live: impl Fn() -> Result<()>) -> Result<Vec<u8>> {
        self.contents(&self.reader(live)?)
    }

    pub(super) fn reader(&self, live: impl Fn() -> Result<()>) -> Result<File> {
        let file = self.open()?.ok_or_else(|| failed(Errno::NOENT))?;
        live()?;
        self.check_parent()?;
        self.check_name(self.name, &file)?;
        Ok(file)
    }

    /// Only return the scanned range if the name still refers to this file,
    /// and the file was not edited while its lines were being counted.
    pub(super) fn check_read(&self, file: &File, before: &std::fs::Metadata) -> Result<()> {
        self.check_parent()?;
        self.check_name(self.name, file)?;
        let after = file.metadata().map_err(failed)?;
        if (before.ctime(), before.ctime_nsec(), before.len())
            != (after.ctime(), after.ctime_nsec(), after.len())
        {
            return Err(changed());
        }
        Ok(())
    }

    /// A displaced temporary must neither be installed nor removed.
    fn check_name(&self, name: &OsStr, file: &File) -> Result<()> {
        let held = fs::fstat(file).map_err(failed)?;
        let named = fs::statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(opening)?;
        if (held.st_dev, held.st_ino) != (named.st_dev, named.st_ino) {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn write(
        &self,
        data: &[u8],
        read: Option<u64>,
        live: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let Some(file) = self.open()? else {
            if read.is_some() {
                return Err(GatewayError::StaleVersion(0));
            }
            live()?;
            self.check_parent()?;
            return match fs::openat(&self.dir, self.name, CREATE, Mode::from_raw_mode(0o666)) {
                Ok(fd) => File::from(fd).write_all(data).map_err(failed),
                Err(Errno::EXIST) => {
                    let now = self.open()?.map(|f| self.contents(&f)).transpose()?;
                    Err(GatewayError::StaleVersion(
                        now.as_deref().map_or(0, version),
                    ))
                }
                Err(e) => Err(opening(e)),
            };
        };
        let before = file.metadata().map_err(failed)?;
        let current = version(&self.contents(&file)?);
        if read != Some(current) {
            return Err(GatewayError::StaleVersion(current));
        }
        let tmp = format!(".axolet-{:016x}", getrandom::u64().map_err(failed)?);
        self.replace(tmp.as_ref(), data, &file, || {
            live()?;
            self.check_parent()?;
            self.check_name(self.name, &file)?;
            let after = file.metadata().map_err(failed)?;
            if (before.ctime(), before.ctime_nsec(), before.len())
                != (after.ctime(), after.ctime_nsec(), after.len())
            {
                // The checked inode is still named here. Report a concurrent
                // edit using that handle, without reopening the path.
                (&file).rewind().map_err(failed)?;
                let latest = version(&self.contents(&file)?);
                if latest != current {
                    return Err(GatewayError::StaleVersion(latest));
                }
                return Err(changed());
            }
            Ok(())
        })
    }

    fn replace(
        &self,
        tmp: &OsStr,
        data: &[u8],
        old: &File,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let fd = fs::openat(&self.dir, tmp, CREATE, Mode::RUSR | Mode::WUSR).map_err(failed)?;
        let mut file = File::from(fd);
        let result = (|| {
            file.write_all(data).map_err(failed)?;
            check()?;
            file.set_permissions(old.metadata().map_err(failed)?.permissions())
                .map_err(failed)?;
            self.check_name(tmp, &file)?;
            fs::renameat(&self.dir, tmp, &self.dir, self.name).map_err(failed)
        })();
        if result.is_err() && self.check_name(tmp, &file).is_ok() {
            let _ = fs::unlinkat(&self.dir, tmp, AtFlags::empty());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn a_collision_leaves_both_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let path = dir.join("note");
        let tmp = dir.join(".existing");
        fs::write(&path, b"original").unwrap();
        fs::write(&tmp, b"existing").unwrap();
        let t = Target::new(&path, false).unwrap();
        let old = t.open().unwrap().unwrap();
        assert!(
            t.replace(".existing".as_ref(), b"new", &old, || Ok(()))
                .is_err()
        );
        assert_eq!(fs::read(path).unwrap(), b"original");
        assert_eq!(fs::read(tmp).unwrap(), b"existing");
    }

    #[test]
    fn a_failed_rename_cleans_up_the_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let path = dir.join("directory");
        fs::create_dir(&path).unwrap();
        let t = Target::new(&path, false).unwrap();
        let old = File::open(&path).unwrap();
        assert!(t.replace(".tmp".as_ref(), b"new", &old, || Ok(())).is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn replacement_keeps_the_permissions_and_swaps_the_inode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("script");
        fs::write(&path, b"original").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        let before = fs::metadata(&path).unwrap();
        let t = Target::new(&path, false).unwrap();
        t.write(b"new", Some(version(b"original")), || Ok(()))
            .unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_ne!(after.ino(), before.ino());
        assert_eq!(after.mode(), before.mode());
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn a_substituted_temporary_is_neither_installed_nor_removed() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let path = dir.join("note");
        let tmp = dir.join(".tmp");
        fs::write(&path, b"original").unwrap();
        let t = Target::new(&path, false).unwrap();
        let old = t.open().unwrap().unwrap();
        let result = t.replace(".tmp".as_ref(), b"new", &old, || {
            fs::remove_file(&tmp).unwrap();
            fs::write(&tmp, b"other").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(), b"original");
        assert_eq!(fs::read(tmp).unwrap(), b"other");
    }

    #[test]
    fn a_different_file_with_the_same_bytes_does_not_get_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let path = dir.join("note");
        fs::write(&path, b"old").unwrap();
        let t = Target::new(&path, false).unwrap();
        let result = t.write(b"new", Some(version(b"old")), || {
            fs::remove_file(&path).unwrap();
            fs::write(&path, b"old").unwrap();
            Ok(())
        });
        assert!(matches!(result, Err(GatewayError::NotGranted(_))));
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn a_fifo_swapped_in_before_open_is_refused_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let path = dir.join("note");
        fs::write(&path, b"old").unwrap();
        let target = Target::new(&path, false).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );

        // Bound the wait even if a regression removes O_NONBLOCK.
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let _ = tx.send(target.open());
            });
            let result = rx.recv_timeout(std::time::Duration::from_secs(5));
            if result.is_err() {
                // Release a blocked reader, if any, before joining the thread.
                let _writer = fs::OpenOptions::new().read(true).write(true).open(&path);
                panic!("opening a substituted FIFO did not return promptly");
            }
            assert!(matches!(result.unwrap(), Err(GatewayError::NotGranted(_))));
        });
    }

    #[test]
    fn neither_an_intermediate_nor_a_final_link_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let path = dir.join("note");
        let t = Target::new(&path, false).unwrap();
        fs::write(dir.join("keep"), b"private").unwrap();
        symlink("keep", &path).unwrap();
        assert!(t.open().is_err());
        symlink(&dir, dir.join("link")).unwrap();
        assert!(Target::new(&dir.join("link/keep"), false).is_err());
    }
}
