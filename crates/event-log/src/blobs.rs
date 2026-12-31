//! Content-addressed payloads, next to the log (F1), and their redaction (F4).
//!
//! ```text
//! <root>/blobs/sha256/ab/cd/abcd…            raw bytes, named by the SHA-256 of the bytes
//! <root>/blobs/sha256/ab/cd/abcd….redacted   left in their place by a redaction
//! <root>/blobs/tmp/                          files that are being written
//! <root>/delete.lock                         serializes conversation deletions
//! <root>/blobs.lock                          empty: see [`Hold`]
//! <root>/blobs.swept                         empty: no older axolet left files in `sha256/`
//! ```
//!
//! Blobs are shared by every conversation that stores the same bytes, so a
//! redaction removes them for all of those conversations. The marker tells
//! each of them why. It is a cache: the `redacted` events in the logs hold
//! the same facts (F6).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use types::{BlobRef, Body, By, ConversationId, Digest, Event, Redacted, Seq, Timestamp};

use crate::jsonl::sync_dir;
use crate::stops::stop;
use crate::{Error, EventDraft, Fence, LogStore, Result, line_digest};

/// Storage for payloads, addressed by the SHA-256 of their bytes.
pub trait BlobStore {
    /// Keep deletions out: see [`Hold`].
    fn hold(&self) -> Result<Hold>;

    /// Store `bytes` once; storing the same bytes again only returns the same
    /// ref, and puts back what was changed.
    /// Fails with [`Error::Redacted`] if these bytes were redacted, so
    /// redacted content can't come back. Let `hold`, which is of this store,
    /// go only once an event that names the blob is appended.
    fn put(&self, hold: &Hold, bytes: &[u8]) -> Result<BlobRef>;

    /// A blob's bytes, or why they are gone: redacted (through any
    /// conversation), or missing. Fails with [`Error::Changed`] if they are not
    /// those that were stored.
    fn get(&self, blob: &Digest) -> Result<Content>;

    /// Like [`get`](BlobStore::get), but at most the first `max` bytes, for a
    /// reader that needs no more. All of them are checked, but for a `max` of
    /// 0, which only asks whether the blob is there.
    fn get_prefix(&self, blob: &Digest, max: usize) -> Result<Content>;

    /// Like [`get_prefix`](BlobStore::get_prefix), from byte `start` on.
    fn get_range(&self, blob: &Digest, start: u64, max: usize) -> Result<Content> {
        Ok(match self.get(blob)? {
            Content::Present(bytes) => {
                let start = bytes
                    .len()
                    .min(usize::try_from(start).unwrap_or(usize::MAX));
                let end = bytes.len().min(start.saturating_add(max));
                Content::Present(bytes[start..end].to_vec())
            }
            gone => gone,
        })
    }

    /// Delete a blob and record why (F4): appends a `redacted` event to
    /// `conversation` with `fence`, marks the blob redacted for every
    /// conversation that shares it, then deletes the bytes. Returns the
    /// event's seq. The log line comes first, so a crash after it leaves a
    /// record and a blob that replay of this conversation already treats as
    /// gone. The next lease on the conversation finishes the job, or its
    /// deletion. An error after that line ends the lease, as one of `append`
    /// does, so nothing is appended before it is finished.
    ///
    /// It waits until nobody has a [`Hold`] of this store, so have none.
    fn redact(
        &self,
        log: &dyn LogStore,
        conversation: &ConversationId,
        fence: Fence,
        ts: Timestamp,
        blob: &Digest,
        reason: &str,
    ) -> Result<Seq>;
}

/// No deletion of a conversation removes blobs while there is one of these. A
/// deletion looks which blobs no other log names, and one that was put is in
/// no log until its event is there.
///
/// Any number can be there at once, also in one thread. But a deletion waits
/// for all of them, so have one only for the puts and the append, and not
/// while a plugin, a model or you are waited for. It ends with its process.
pub struct Hold(File);

impl Hold {
    fn new(root: &Path, name: &str, lock: fn(&File) -> io::Result<()>) -> Result<Hold> {
        let path = root.join(name);
        let mut open = OpenOptions::new();
        let open = open.read(true).write(true).create(true).truncate(false);
        let held = || {
            fs::create_dir_all(root)?;
            let file = open.open(&path)?;
            lock(&file)?;
            Ok(Hold(file))
        };
        // Without it no conversation goes on, so say what file it is.
        held().map_err(|e: io::Error| {
            io::Error::new(e.kind(), format!("{}: {e}", path.display())).into()
        })
    }

    /// Only deletions take this lock. A put can still run during the scan.
    pub(crate) fn deleting(root: &Path) -> Result<Hold> {
        Hold::new(root, "delete.lock", File::lock)
    }

    /// Waits until nobody holds the blobs at `root`, and keeps all others out.
    pub(crate) fn alone(root: &Path) -> Result<Hold> {
        Hold::new(root, "blobs.lock", File::lock)
    }

    /// Like [`alone`](Hold::alone), but `None` if somebody holds them now.
    fn alone_now(root: &Path) -> Result<Option<Hold>> {
        match Hold::new(root, "blobs.lock", |file| Ok(file.try_lock()?)) {
            Ok(hold) => Ok(Some(hold)),
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Drop for Hold {
    /// Not only closed: a child that this process forks has the file too.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The local [`BlobStore`]: one file per blob under `<root>/blobs/sha256/`.
pub struct LocalBlobStore {
    root: PathBuf,
    /// Tests set this to run after the look for a redaction of a read.
    #[cfg(test)]
    after_look: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl LocalBlobStore {
    /// `root` is the store root, the same one the [`crate::JsonlStore`] uses.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        LocalBlobStore {
            root: root.into(),
            #[cfg(test)]
            after_look: std::sync::Mutex::new(None),
        }
    }

    /// Where a blob's bytes live: `<root>/blobs/sha256/ab/cd/abcd…`.
    pub fn path(&self, blob: &Digest) -> Result<PathBuf> {
        let hex = blob
            .0
            .strip_prefix("sha256:")
            .filter(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .ok_or_else(|| Error::InvalidDigest(blob.0.clone()))?;
        Ok(self
            .root
            .join("blobs/sha256")
            .join(&hex[..2])
            .join(&hex[2..4])
            .join(hex))
    }

    /// At most `max` bytes of a blob from byte `start` on, or why they are
    /// gone. Only the whole blob can be checked against its digest.
    fn read(&self, blob: &Digest, start: u64, max: usize) -> Result<Content> {
        let path = self.path(blob)?;
        if let Some(marker) = read_marker(&path)? {
            return Ok(Content::Redacted {
                reason: marker.reason,
            });
        }
        self.race_point();
        let read = match max {
            0 => fs::metadata(&path).map(|_| Vec::new()),
            _ => fs::read(&path),
        };
        let mut bytes = match read {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // It may have been redacted since.
                let marker = read_marker(&path)?;
                return Ok(
                    marker.map_or(Content::Missing, |m| Content::Redacted { reason: m.reason })
                );
            }
            Err(e) => return Err(e.into()),
        };
        if max > 0 && line_digest(&bytes) != *blob {
            return Err(Error::Changed(blob.clone()));
        }
        let start = usize::try_from(start).unwrap_or(usize::MAX);
        bytes.drain(..start.min(bytes.len()));
        bytes.truncate(max);
        Ok(Content::Present(bytes))
    }

    /// Does what the `redacted` event `seq` of `conversation` says: leaves a
    /// marker, if there is none yet, and deletes the bytes.
    pub(crate) fn gone(
        &self,
        conversation: &ConversationId,
        seq: Seq,
        blob: &Digest,
        reason: &str,
    ) -> Result<()> {
        let path = self.path(blob)?;
        if !self.unfinished(blob) {
            return Ok(());
        }
        // A `put` that has not seen the marker is over then: it has written the
        // bytes, and they are removed here, or it died.
        let _alone = Hold::alone(&self.root)?;
        let marker = marker_path(&path);
        if !marker.exists() {
            let marker_bytes = serde_json::to_vec(&Marker {
                reason: reason.to_owned(),
                conversation: conversation.clone(),
                seq,
            })
            .expect("a marker serializes");
            self.write_file(&marker, &marker_bytes)?;
        }
        stop("marked");
        remove(&path)
    }

    /// Whether there is something left to do of a redaction of `blob`. Nothing
    /// is if that names no blob.
    pub(crate) fn unfinished(&self, blob: &Digest) -> bool {
        self.path(blob)
            .is_ok_and(|path| path.exists() || !marker_path(&path).exists())
    }

    /// Removes what writers that died have left. It does not wait: while
    /// somebody holds the blobs, it leaves all as it is.
    pub(crate) fn sweep(&self) -> Result<()> {
        // An older axolet wrote its files next to the blobs. To look there
        // takes a while in a large store, so it is done once.
        let blobs = self.root.join("blobs");
        let swept = self.root.join("blobs.swept");
        let once = blobs.exists() && !swept.exists();
        let left = || -> io::Result<Vec<PathBuf>> {
            let mut left = entries(&self.tmp())?;
            if once {
                for dir in entries(&blobs.join("sha256"))? {
                    for dir in entries(&dir)? {
                        left.extend(entries(&dir)?.into_iter().filter(|file| {
                            let name = file.file_name().unwrap_or_default();
                            name.as_encoded_bytes().starts_with(b".tmp-")
                        }));
                    }
                }
            }
            Ok(left)
        };
        if !left()?.is_empty() {
            let Some(_alone) = Hold::alone_now(&self.root)? else {
                return Ok(());
            };
            // Those of before may have been of writers that were still at it.
            for file in left()? {
                remove(&file)?;
            }
        }
        if once {
            // Without it the next start looks again.
            let _ = File::create(swept);
        }
        Ok(())
    }

    fn tmp(&self) -> PathBuf {
        self.root.join("blobs/tmp")
    }

    /// Write aside, fsync and rename, so the file is either whole or absent.
    /// Only for one who holds the blobs: see [`sweep`](Self::sweep).
    fn write_file(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let dir = path.parent().expect("a blob path has a parent");
        fs::create_dir_all(dir)?;
        fs::create_dir_all(self.tmp())?;
        let (tmp, file) = loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let tmp = self.tmp().join(format!("{}-{n}", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&tmp) {
                Ok(file) => break (tmp, file),
                // Of one that died, or of another machine's or container's
                // process with this id. It is not ours to remove.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        };
        let result = write_durably(file, bytes)
            .inspect(|()| stop("written aside"))
            .and_then(|()| fs::rename(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        sync_dir(dir)?;
        Ok(())
    }

    /// Where tests make a redaction race a read.
    fn race_point(&self) {
        #[cfg(test)]
        {
            let f = self.after_look.lock().unwrap().take();
            if let Some(f) = f {
                f();
            }
        }
    }
}

impl BlobStore for LocalBlobStore {
    fn hold(&self) -> Result<Hold> {
        Hold::new(&self.root, "blobs.lock", File::lock_shared)
    }

    fn put(&self, _hold: &Hold, bytes: &[u8]) -> Result<BlobRef> {
        let blob = BlobRef {
            blob: line_digest(bytes),
            size: bytes.len() as u64,
        };
        let path = self.path(&blob.blob)?;
        if marker_path(&path).exists() {
            // One of an older axolet may have left them.
            remove(&path)?;
            return Err(Error::Redacted(blob.blob));
        }
        if !fs::read(&path).is_ok_and(|had| had == bytes) {
            self.write_file(&path, bytes)?;
        }
        stop("after a put");
        Ok(blob)
    }

    fn get(&self, blob: &Digest) -> Result<Content> {
        self.read(blob, 0, usize::MAX)
    }

    fn get_prefix(&self, blob: &Digest, max: usize) -> Result<Content> {
        self.read(blob, 0, max)
    }

    fn get_range(&self, blob: &Digest, start: u64, max: usize) -> Result<Content> {
        self.read(blob, start, max)
    }

    fn redact(
        &self,
        log: &dyn LogStore,
        conversation: &ConversationId,
        fence: Fence,
        ts: Timestamp,
        blob: &Digest,
        reason: &str,
    ) -> Result<Seq> {
        self.path(blob)?;
        let event = EventDraft {
            ts,
            call: None,
            cand: None,
            by: By::Kernel,
            body: Body::Redacted(Redacted {
                blob: blob.clone(),
                reason: reason.to_owned(),
            }),
        };
        let seq = log.append(conversation, event, fence)?.seq;
        stop("logged");
        if let Err(e) = self.gone(conversation, seq, blob, reason) {
            let _ = log.release(conversation, fence);
            return Err(e);
        }
        Ok(seq)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Present(Vec<u8>),
    /// Redacted: a `redacted` event in this conversation names the blob, or
    /// another conversation that shares it redacted it.
    Redacted {
        reason: String,
    },
    /// Not in the blob store and never redacted: deleted some other way, or
    /// never stored.
    Missing,
}

/// The blobs that `redacted` events among `events` name, with the reason.
/// They count as redacted even if the bytes are still there (F4).
pub fn redactions<'a>(events: impl IntoIterator<Item = &'a Event>) -> HashMap<Digest, String> {
    events
        .into_iter()
        .filter_map(|e| match &e.body {
            Body::Redacted(r) => Some((r.blob.clone(), r.reason.clone())),
            _ => None,
        })
        .collect()
}

/// What a redaction leaves in place of the bytes: why, and which `redacted`
/// event recorded it.
#[derive(Serialize, Deserialize)]
struct Marker {
    reason: String,
    conversation: ConversationId,
    seq: Seq,
}

/// `<blob path>.redacted`.
fn marker_path(blob_path: &Path) -> PathBuf {
    blob_path.with_extension("redacted")
}

fn read_marker(blob_path: &Path) -> Result<Option<Marker>> {
    let path = marker_path(blob_path);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| Error::Corrupt(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// What is in a directory, or nothing if it is none.
fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| Ok(entry?.path())).collect(),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Vec::new())
        }
        Err(e) => Err(e),
    }
}

/// Delete a blob's bytes, if they are there.
pub(crate) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => sync_dir(path.parent().expect("a blob path has a parent"))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// The number of the next file in `blobs/tmp` that this process writes.
static NEXT: AtomicU64 = AtomicU64::new(0);

fn write_durably(mut file: File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JsonlStore;
    use crate::stops::{self, Child};

    #[test]
    fn the_next_lease_finishes_a_redaction_that_was_cut_short() {
        let conv = |id: &str| ConversationId(id.into());
        let ts = || "2026-12-03T10:15:02.123Z".parse().unwrap();
        let blob = line_digest(b"a key");
        if let Some(root) = stops::root() {
            let (log, blobs) = (JsonlStore::new(&root), LocalBlobStore::new(&root));
            let fence = log.acquire(&conv("a")).unwrap();
            blobs
                .redact(&log, &conv("a"), fence, ts(), &blob, "leaked")
                .unwrap();
            return;
        }
        let test = "blobs::tests::the_next_lease_finishes_a_redaction_that_was_cut_short";
        for at in ["logged", "marked"] {
            let dir = tempfile::TempDir::new().unwrap();
            let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
            // Two conversations have the same bytes.
            for id in ["a", "b"] {
                let fence = log.acquire(&conv(id)).unwrap();
                let message = blobs.put(&blobs.hold().unwrap(), b"a key").unwrap();
                let draft = EventDraft {
                    ts: ts(),
                    call: None,
                    cand: None,
                    by: By::Kernel,
                    body: Body::InputUser(types::InputBody { message }),
                };
                log.append(&conv(id), draft, fence).unwrap();
                log.release(&conv(id), fence).unwrap();
            }
            Child::stopped(test, dir.path(), at).dies();
            assert!(blobs.path(&blob).unwrap().exists(), "{at}");

            // The lease that finishes it may be cut short too.
            Child::stopped(test, dir.path(), "marked").dies();
            for _ in 0..2 {
                let fence = log.acquire(&conv("a")).unwrap();
                log.release(&conv("a"), fence).unwrap();
                assert!(!blobs.path(&blob).unwrap().exists(), "{at}");
                let reason = "leaked".into();
                assert_eq!(blobs.get(&blob).unwrap(), Content::Redacted { reason });
                assert!(matches!(
                    blobs.put(&blobs.hold().unwrap(), b"a key"),
                    Err(Error::Redacted(_))
                ));
            }
            // It wrote nothing more to a log: only the one event says so.
            let events = log.read(&conv("a"), 1, 9).unwrap();
            assert_eq!(events.len(), 2, "{at}");
            assert_eq!(log.head(&conv("b")).unwrap(), 1);
        }
        // Nobody waits for one that goes on: it is gone for all by its marker.
        let dir = tempfile::TempDir::new().unwrap();
        let blobs = LocalBlobStore::new(dir.path());
        blobs.put(&blobs.hold().unwrap(), b"a key").unwrap();
        let child = Child::stopped(test, dir.path(), "marked");
        let read = || blobs.get(&blob).unwrap();
        assert!(matches!(read(), Content::Redacted { .. }));
        child.goes_on();
        assert!(matches!(read(), Content::Redacted { .. }));
        assert!(!blobs.path(&blob).unwrap().exists());
    }

    fn id(id: &str) -> ConversationId {
        ConversationId(id.into())
    }

    fn draft(body: Body) -> EventDraft {
        EventDraft {
            ts: "2026-12-03T10:15:02.123Z".parse().unwrap(),
            call: None,
            cand: None,
            by: By::Kernel,
            body,
        }
    }

    /// Appends these with one lease. A redaction is only the event, as if it
    /// had been cut short there.
    fn logs(log: &JsonlStore, conversation: &str, bodies: Vec<Body>) {
        let fence = log.acquire(&id(conversation)).unwrap();
        for body in bodies {
            log.append(&id(conversation), draft(body), fence).unwrap();
        }
        log.release(&id(conversation), fence).unwrap();
    }

    fn says(blobs: &LocalBlobStore, text: &str) -> Body {
        let message = blobs.put(&blobs.hold().unwrap(), text.as_bytes());
        Body::InputUser(types::InputBody {
            message: message.unwrap(),
        })
    }

    fn redacted(text: &str, reason: &str) -> Body {
        Body::Redacted(Redacted {
            blob: line_digest(text.as_bytes()),
            reason: reason.into(),
        })
    }

    fn names_no_blob() -> Body {
        Body::Redacted(Redacted {
            blob: Digest("none".into()),
            reason: "leaked".into(),
        })
    }

    /// Whether the bytes are gone, and for this reason.
    fn is_gone(blobs: &LocalBlobStore, text: &str, reason: &str) -> bool {
        let blob = line_digest(text.as_bytes());
        let reason = reason.into();
        blobs.get(&blob).unwrap() == Content::Redacted { reason }
            && !blobs.path(&blob).unwrap().exists()
    }

    /// A directory in the place of the bytes, which can't be removed as a file.
    fn stuck(blobs: &LocalBlobStore, text: &str) -> PathBuf {
        let path = blobs.path(&line_digest(text.as_bytes())).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        path
    }

    fn free(path: &Path, text: &str) {
        fs::remove_dir(path).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_lease_finishes_all_redactions_that_were_cut_short() {
        let dir = tempfile::TempDir::new().unwrap();
        let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
        let mut bodies: Vec<_> = ["one", "two"].map(|text| says(&blobs, text)).into();
        bodies.extend([
            redacted("one", "leaked"),
            names_no_blob(),
            redacted("two", "leaked"),
        ]);
        logs(&log, "a", bodies);
        // There is no lease while one can't be finished.
        let path = stuck(&blobs, "two");
        for _ in 0..2 {
            assert!(matches!(log.acquire(&id("a")), Err(Error::Io(_))));
        }
        free(&path, "two");
        logs(&log, "a", vec![]);
        assert!(is_gone(&blobs, "one", "leaked") && is_gone(&blobs, "two", "leaked"));

        // A marker that is there stays as it is.
        logs(&log, "b", vec![redacted("one", "later")]);
        logs(&log, "b", vec![]);
        assert!(is_gone(&blobs, "one", "leaked"));
    }

    #[test]
    fn a_redaction_that_fails_after_its_event_ends_the_lease() {
        let dir = tempfile::TempDir::new().unwrap();
        let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
        logs(&log, "a", vec![says(&blobs, "a key")]);
        let path = stuck(&blobs, "a key");
        let fence = log.acquire(&id("a")).unwrap();
        let (ts, blob) = (draft(names_no_blob()).ts, line_digest(b"a key"));
        let failed = blobs.redact(&log, &id("a"), fence, ts, &blob, "leaked");
        assert!(matches!(failed, Err(Error::Io(_))));
        let next = log.append(&id("a"), draft(says(&blobs, "more")), fence);
        assert!(matches!(next, Err(Error::StaleFence)));
        free(&path, "a key");
        logs(&log, "a", vec![]);
        assert!(is_gone(&blobs, "a key", "leaked"));
    }

    #[test]
    fn a_deletion_finishes_the_redactions_first() {
        let dir = tempfile::TempDir::new().unwrap();
        let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
        logs(&log, "b", vec![says(&blobs, "one"), says(&blobs, "two")]);
        let left = vec![
            redacted("one", "leaked"),
            names_no_blob(),
            redacted("two", "leaked"),
        ];
        logs(&log, "a", left);
        // Also a log with a line that can't be read.
        let segment = dir
            .path()
            .join("conversations/a/log/00000000000000000001.jsonl");
        let lines = fs::read(&segment).unwrap();
        fs::write(&segment, [b"no event\n", &lines[..]].concat()).unwrap();

        let path = stuck(&blobs, "two");
        assert!(matches!(log.delete(&id("a")), Err(Error::Io(_))));
        assert!(log.exists(&id("a")).unwrap());
        free(&path, "two");
        log.delete(&id("a")).unwrap();
        assert!(!log.exists(&id("a")).unwrap());
        assert!(is_gone(&blobs, "one", "leaked") && is_gone(&blobs, "two", "leaked"));
    }

    #[test]
    fn tidy_finishes_a_redaction_that_was_cut_short() {
        let dir = tempfile::TempDir::new().unwrap();
        let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
        for text in ["one", "two", "three"] {
            logs(&log, "b", vec![says(&blobs, text)]);
        }
        logs(&log, "a", vec![redacted("one", "leaked")]);
        logs(&log, "c", vec![redacted("two", "leaked")]);
        logs(&log, "d", vec![names_no_blob()]);
        // Also of a sub-agent.
        let agent = format!("b{}1", crate::AGENT);
        logs(&log, &agent, vec![redacted("three", "leaked")]);
        // The last event may be in a later segment than the first.
        let small = JsonlStore::new(dir.path()).with_segment_bytes(1);
        logs(
            &small,
            "f",
            vec![says(&blobs, "five"), redacted("five", "leaked")],
        );
        // One that can't be finished holds up no other, nor the files.
        let path = stuck(&blobs, "one");
        fs::write(blobs.tmp().join("1-0"), "a key").unwrap();
        assert!(matches!(log.tidy(), Err(Error::Io(_))));
        assert_eq!(fs::read_dir(blobs.tmp()).unwrap().count(), 0);
        assert!(is_gone(&blobs, "five", "leaked"));
        assert!(is_gone(&blobs, "two", "leaked") && is_gone(&blobs, "three", "leaked"));
        free(&path, "one");
        // Nor does one of a conversation that somebody has: that one does it.
        let other = JsonlStore::new(dir.path());
        logs(&log, "e", vec![redacted("four", "leaked")]);
        let lease = File::open(dir.path().join("conversations/e/lease")).unwrap();
        lease.lock().unwrap();
        other.tidy().unwrap();
        assert!(is_gone(&blobs, "one", "leaked") && !is_gone(&blobs, "four", "leaked"));
        lease.unlock().unwrap();
        log.tidy().unwrap();
        assert!(is_gone(&blobs, "four", "leaked"));

        assert_eq!(log.read(&id("a"), 1, 9).unwrap().len(), 1);
    }

    #[test]
    fn tidy_finishes_a_redaction_in_a_broken_log() {
        let dir = tempfile::TempDir::new().unwrap();
        let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
        logs(
            &log,
            "a",
            vec![says(&blobs, "a key"), redacted("a key", "leaked")],
        );
        // As if lines had been cut off its end.
        let head = dir.path().join("conversations/a/head");
        let digest = "0".repeat(64);
        fs::write(head, format!(r#"{{"seq":9,"hash":"sha256:{digest}"}}"#)).unwrap();
        assert!(matches!(log.acquire(&id("a")), Err(Error::Corrupt(_))));
        log.tidy().unwrap();
        assert!(is_gone(&blobs, "a key", "leaked"));
        // It is still broken, and says so.
        assert!(matches!(log.acquire(&id("a")), Err(Error::Corrupt(_))));
    }

    #[test]
    fn tidy_looks_once_for_the_files_of_an_older_axolet() {
        let dir = tempfile::TempDir::new().unwrap();
        let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
        says(&blobs, "a key");
        let blob = blobs.path(&line_digest(b"a key")).unwrap();
        let old = blob.with_file_name(".tmp-9-0");
        fs::write(&old, "a key").unwrap();
        // A file where a directory belongs is passed over.
        fs::write(dir.path().join("blobs/sha256/.DS_Store"), "").unwrap();
        // Not while somebody writes, and then it looks again.
        let hold = blobs.hold().unwrap();
        log.tidy().unwrap();
        assert!(old.exists());
        drop(hold);
        log.tidy().unwrap();
        assert!(!old.exists() && blob.exists());
        fs::write(&old, "a key").unwrap();
        log.tidy().unwrap();
        assert!(old.exists());
    }

    #[test]
    fn tidy_does_not_bring_back_a_conversation_that_is_deleted_meanwhile() {
        let test =
            "blobs::tests::tidy_does_not_bring_back_a_conversation_that_is_deleted_meanwhile";
        if let Some(root) = stops::root() {
            return JsonlStore::new(root).tidy().unwrap();
        }
        let dir = tempfile::TempDir::new().unwrap();
        let log = JsonlStore::new(dir.path());
        logs(&log, "a", vec![redacted("a key", "leaked")]);
        let tidies = Child::stopped(test, dir.path(), "before it finishes");
        log.delete(&id("a")).unwrap();
        tidies.goes_on();
        assert!(!log.exists(&id("a")).unwrap());
    }

    #[test]
    fn tidy_removes_what_a_dead_writer_left_and_nothing_of_a_live_one() {
        let test = "blobs::tests::tidy_removes_what_a_dead_writer_left_and_nothing_of_a_live_one";
        if let Some(root) = stops::root() {
            // Which of both is in a file of the parent, next to the store.
            let (log, blobs) = (JsonlStore::new(&root), LocalBlobStore::new(&root));
            match root.join("redacts").exists() {
                true => logs(&log, "a", vec![]),
                false => drop(says(&blobs, "a key")),
            }
            return;
        }
        for redacts in [false, true] {
            let dir = tempfile::TempDir::new().unwrap();
            let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
            // A store that has no such directory yet.
            log.tidy().unwrap();
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
            if redacts {
                fs::write(dir.path().join("redacts"), "").unwrap();
                logs(&log, "a", vec![redacted("a key", "leaked")]);
            }
            let left = || fs::read_dir(blobs.tmp()).unwrap().count();

            Child::stopped(test, dir.path(), "written aside").dies();
            assert_eq!(left(), 1);
            let live = Child::stopped(test, dir.path(), "written aside");
            log.tidy().unwrap();
            assert_eq!(left(), 2, "redacts: {redacts}");
            live.goes_on();
            assert_eq!(left(), 1);
            log.tidy().unwrap();
            assert_eq!(left(), 0);
            match redacts {
                true => assert!(is_gone(&blobs, "a key", "leaked")),
                false => {
                    let there = blobs.get(&line_digest(b"a key")).unwrap();
                    assert_eq!(there, Content::Present(b"a key".into()));
                }
            }
        }
        // The registry of the store has blobs of its own.
        let dir = tempfile::TempDir::new().unwrap();
        let kept = LocalBlobStore::new(dir.path().join(crate::REGISTRY));
        fs::create_dir_all(kept.tmp()).unwrap();
        fs::write(kept.tmp().join("1-0"), "a key").unwrap();
        JsonlStore::new(dir.path()).tidy().unwrap();
        assert_eq!(fs::read_dir(kept.tmp()).unwrap().count(), 0);
    }

    #[test]
    fn a_put_passes_over_the_files_of_another_writer() {
        let dir = tempfile::TempDir::new().unwrap();
        let blobs = LocalBlobStore::new(dir.path());
        fs::create_dir_all(blobs.tmp()).unwrap();
        // As one with the same process id left them.
        let next = NEXT.load(Ordering::Relaxed);
        let theirs: Vec<_> = (next..next + 100)
            .map(|n| blobs.tmp().join(format!("{}-{n}", std::process::id())))
            .collect();
        theirs.iter().for_each(|file| fs::write(file, "").unwrap());
        says(&blobs, "a key");
        assert!(theirs.iter().all(|file| file.exists()));
        assert_eq!(fs::read_dir(blobs.tmp()).unwrap().count(), 100);
    }

    #[test]
    fn a_put_that_is_refused_leaves_no_bytes() {
        let dir = tempfile::TempDir::new().unwrap();
        let (log, blobs) = (JsonlStore::new(dir.path()), LocalBlobStore::new(dir.path()));
        logs(&log, "a", vec![redacted("a key", "leaked")]);
        logs(&log, "a", vec![]);
        // As a `put` that died before its second look left it.
        let blob = line_digest(b"a key");
        fs::write(blobs.path(&blob).unwrap(), "a key").unwrap();
        let again = blobs.put(&blobs.hold().unwrap(), b"a key");
        assert!(matches!(again, Err(Error::Redacted(d)) if d == blob));
        assert!(is_gone(&blobs, "a key", "leaked"));
    }

    #[test]
    fn an_error_of_the_lock_says_which_file_it_is() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("blobs.lock");
        fs::create_dir(&path).unwrap();
        let holds = [
            LocalBlobStore::new(dir.path()).hold(),
            Hold::alone(dir.path()),
        ];
        for hold in holds {
            let error = hold.err().unwrap().to_string();
            assert!(error.contains(path.to_str().unwrap()), "{error}");
        }
    }

    #[test]
    fn changed_bytes_are_not_given_out_and_a_put_brings_back_what_was_stored() {
        let dir = tempfile::TempDir::new().unwrap();
        let blobs = LocalBlobStore::new(dir.path());
        let blob = blobs.put(&blobs.hold().unwrap(), b"abcdef").unwrap().blob;
        let path = blobs.path(&blob).unwrap();
        for bad in ["abcdeg", "abc", "abcdefg", ""] {
            fs::write(&path, bad).unwrap();
            // Also a part that is as it was, or that is not there any more.
            let reads = [
                blobs.get(&blob),
                blobs.get_prefix(&blob, 2),
                blobs.get_range(&blob, 1, 2),
                blobs.get_range(&blob, 9, 2),
            ];
            for read in reads {
                assert!(
                    matches!(&read, Err(Error::Changed(d)) if *d == blob),
                    "{read:?}"
                );
            }
            // This only asks whether it is there.
            assert_eq!(
                blobs.get_prefix(&blob, 0).unwrap(),
                Content::Present(vec![])
            );

            assert_eq!(
                blobs.put(&blobs.hold().unwrap(), b"abcdef").unwrap().blob,
                blob
            );
            assert_eq!(
                blobs.get(&blob).unwrap(),
                Content::Present(b"abcdef".into())
            );
        }
        assert_eq!(
            blobs.get_range(&blob, 4, 9).unwrap(),
            Content::Present(b"ef".into())
        );
        assert_eq!(
            blobs.get_range(&blob, 9, 9).unwrap(),
            Content::Present(vec![])
        );
    }

    /// Redacts `text` once a call of `blobs` has looked for that.
    fn redact_meanwhile(blobs: &LocalBlobStore, text: &[u8]) {
        let (root, target) = (blobs.root.clone(), line_digest(text));
        *blobs.after_look.lock().unwrap() = Some(Box::new(move || {
            let log = JsonlStore::new(&root);
            let conv = ConversationId("c".into());
            let fence = log.acquire(&conv).unwrap();
            let ts = "2026-12-03T10:15:02.123Z".parse().unwrap();
            LocalBlobStore::new(&root)
                .redact(&log, &conv, fence, ts, &target, "leaked")
                .unwrap();
        }));
    }

    #[test]
    fn a_redaction_waits_for_a_put_and_takes_what_it_wrote() {
        let test = "blobs::tests::a_redaction_waits_for_a_put_and_takes_what_it_wrote";
        if let Some(root) = stops::root() {
            says(&LocalBlobStore::new(root), "a key");
            return;
        }
        for (at, dies) in [
            ("written aside", false),
            ("written aside", true),
            ("after a put", false),
            ("after a put", true),
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            let blobs = LocalBlobStore::new(dir.path());
            // The event is there, and the next lease writes the marker.
            let log = JsonlStore::new(dir.path());
            logs(&log, "c", vec![redacted("a key", "leaked")]);
            // It has seen no marker.
            let puts = Child::stopped(test, dir.path(), at);
            std::thread::scope(|s| {
                let redacts = s.spawn(|| logs(&log, "c", vec![]));
                // Long enough for one that does not wait to be over.
                std::thread::sleep(std::time::Duration::from_millis(300));
                assert!(!redacts.is_finished(), "{at}, dies: {dies}");
                match dies {
                    true => puts.dies(),
                    false => puts.goes_on(),
                }
            });
            assert!(is_gone(&blobs, "a key", "leaked"), "{at}, dies: {dies}");
        }
    }

    #[test]
    fn a_read_racing_a_redaction_says_why_it_is_gone() {
        for max in [0, 9] {
            let dir = tempfile::TempDir::new().unwrap();
            let blobs = LocalBlobStore::new(dir.path());
            let blob = blobs.put(&blobs.hold().unwrap(), b"a key").unwrap().blob;
            redact_meanwhile(&blobs, b"a key");
            assert_eq!(
                blobs.get_prefix(&blob, max).unwrap(),
                Content::Redacted {
                    reason: "leaked".into()
                }
            );
        }
    }
}
