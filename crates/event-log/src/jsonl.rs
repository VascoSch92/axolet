//! The local backend: JSONL segments on the file system.
//!
//! ```text
//! <root>/conversations/<id>/
//!   log/00000000000000000001.jsonl   segment, named by its first seq
//!   log/00000000000000000001.idx     cache: one u64 LE byte offset per line
//!   head                             {"seq":…,"hash":"sha256:…"} of the last line
//!   lease                            the last fencing token handed out
//! ```

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use types::{Body, ConversationId, Digest, ENVELOPE_VERSION, Event, Redacted, Seq};

use crate::blobs::{Hold, LocalBlobStore, remove};
use crate::stops::stop;
use crate::{
    AGENT, Error, EventDraft, Fence, GATE, LEDGER, LogStore, REGISTRY, Result, is_agent,
    line_digest,
};

/// Rotate a segment once it would grow past this size (~64 MiB, docs/19).
const DEFAULT_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

/// `~/.axolet/store`, or `None` if `HOME` is not set.
pub fn default_store() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".axolet").join("store"))
}

/// The local [`LogStore`]: one directory of JSONL segments per conversation.
///
/// A writer first takes the lease with [`LogStore::acquire`]. The lease is
/// an OS lock on the conversation's `lease` file, held until
/// [`LogStore::release`] or until the store is dropped or the process
/// dies. Each lease writes a larger token to that file; the token is the
/// [`Fence`].
pub struct JsonlStore {
    root: PathBuf,
    /// The one stream that this is, if it is the ledger of the store, the
    /// record of its gate or its registry, and no conversation.
    stream: Option<&'static str>,
    segment_bytes: u64,
    /// The conversations this store holds the lease on. Each has its own
    /// lock, so a slow fsync in one conversation never blocks another. This
    /// map's lock is never held while waiting for a conversation's lock.
    slots: Mutex<HashMap<ConversationId, Slot>>,
    /// The last seq this store made durable in each conversation, for when
    /// the head file could not be written.
    appended: Mutex<HashMap<ConversationId, Seq>>,
    /// Tests set this to make the next append fail after writing its line.
    #[cfg(test)]
    fail_next_write: std::sync::atomic::AtomicBool,
}

struct Slot {
    fence: Fence,
    writer: Arc<Mutex<Writer>>,
}

/// The state of a conversation this store holds the lease on.
struct Writer {
    /// Open and locked for as long as the lease is held.
    _lease: Lease,
    /// False once the lease is released or an append failed; appends that
    /// were already waiting for this writer then fail.
    live: bool,
    dir: PathBuf,
    segment: File,
    segment_len: u64,
    /// `None` once a write to it failed; reads then fall back to scanning.
    index: Option<File>,
    last_seq: Seq,
    last_hash: Option<Digest>,
    /// Whether the head file names an earlier seq, as its last write failed.
    head_behind: bool,
}

impl Drop for Writer {
    /// Tries the head file once more, so that other processes see all that
    /// was appended. The lease is still held: its field is dropped after this.
    fn drop(&mut self) {
        if self.head_behind {
            let _ = write_head(&self.dir, self.last_seq, self.last_hash.as_ref(), false);
        }
    }
}

/// A conversation's `lease` file, locked. Dropping it unlocks the file:
/// closing it does not give the lock up while a child that this process
/// forked, and that has not called exec yet, holds a copy of it, and the
/// next `acquire` would find the lease taken.
struct Lease(File);

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The result of [`JsonlStore::verify`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Integrity {
    /// Every line chains to the one before it, and the head file matches
    /// the line it names. `head` is the last seq, `anchored` the one the
    /// head file names (0 if there is none). Lines after `anchored` chain
    /// correctly, but nothing outside them vouches for them: they come from
    /// a crash between an append and its head write, or from lines added
    /// by hand.
    Intact {
        head: Seq,
        anchored: Seq,
    },
    Broken(Break),
}

/// Where the chain breaks first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Break {
    pub seq: Seq,
    pub problem: Problem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The line is not a JSON object with a `seq`.
    Unreadable,
    /// A line or segment holds `found` where `seq` belongs: a gap, a repeat or a reorder.
    WrongSeq { found: Seq },
    /// The line's bytes do not hash to what the next line's `prev`, or the
    /// head file, recorded: the line was changed.
    Edited,
    /// The head file names a later seq than the log holds: lines were cut off the end.
    Missing,
    /// The log has lines but no readable head file.
    NoHead,
}

/// The fields of a line that the chain needs, and its kind.
#[derive(Deserialize)]
struct Link {
    seq: Seq,
    #[serde(default)]
    prev: Option<Digest>,
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Head {
    seq: Seq,
    hash: Digest,
}

impl JsonlStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        JsonlStore {
            root: root.into(),
            stream: None,
            segment_bytes: DEFAULT_SEGMENT_BYTES,
            slots: Mutex::new(HashMap::new()),
            appended: Mutex::new(HashMap::new()),
            #[cfg(test)]
            fail_next_write: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The ledger of the store at `root`: one stream, named [`LEDGER`], at
    /// `<root>/ledger`, in the format of a conversation (docs/19). It is
    /// next to the conversations and none of them: a store of
    /// conversations does not reach it, whatever a conversation is named.
    pub fn ledger(root: impl Into<PathBuf>) -> Self {
        let mut store = Self::new(root);
        store.stream = Some(LEDGER);
        store
    }

    /// The record of the gate of training of the store at `root`: one
    /// stream, named [`GATE`], at `<root>/gate`. Like the ledger, it is
    /// none of the conversations, and it is not the ledger: neither a
    /// store of conversations nor the ledger reaches it.
    pub fn gate(root: impl Into<PathBuf>) -> Self {
        let mut store = Self::new(root);
        store.stream = Some(GATE);
        store
    }

    /// The registry of training artifacts of the store at `root`: one
    /// stream, named [`REGISTRY`], at `<root>/registry`. Like the record of
    /// the gate, no other store reaches it.
    pub fn registry(root: impl Into<PathBuf>) -> Self {
        let mut store = Self::new(root);
        store.stream = Some(REGISTRY);
        store
    }

    /// Rotate segments at `bytes` instead of ~64 MiB.
    pub fn with_segment_bytes(mut self, bytes: u64) -> Self {
        self.segment_bytes = bytes;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The stored lines from the first with `seq >= start` on, at most
    /// `limit`, byte for byte without their newline. Only the lines up to
    /// that first one are parsed.
    pub fn read_raw(
        &self,
        conversation: &ConversationId,
        start: Seq,
        limit: u32,
    ) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        self.scan(conversation, start, limit, |line, _| {
            out.push(line.to_vec());
            Ok(())
        })?;
        Ok(out)
    }

    /// Calls `f` on each complete line from the first with `seq >= start`
    /// on, at most `limit` of them, with the segment it is in.
    fn scan(
        &self,
        conversation: &ConversationId,
        start: Seq,
        limit: u32,
        mut f: impl FnMut(&[u8], &Path) -> Result<()>,
    ) -> Result<()> {
        let log_dir = self.conversation_dir(conversation)?.join("log");
        let start = start.max(1);
        // Reading past the end is what a tail does all the time: this answers
        // it without scanning the segment. If the last line can't be read, the
        // lines before it still can: scan.
        let last = match self.head(conversation) {
            Err(Error::Corrupt(_)) => lock(&self.appended)
                .get(conversation)
                .copied()
                .unwrap_or(Seq::MAX),
            last => last?,
        };
        let left = last.saturating_add(1).saturating_sub(start);
        let limit = left.min(limit.into());
        if limit == 0 {
            return Ok(());
        }
        let segments = segments(&log_dir)?;
        let mut n = 0;
        walk(&log_dir, &segments, start, |line, path| {
            f(line, path)?;
            n += 1;
            Ok(n < limit)
        })
    }

    /// The conversations the store has a directory for, sorted by id, but for
    /// those of sub-agents: each belongs to the one that started it.
    pub fn conversations(&self) -> Result<Vec<ConversationId>> {
        let mut ids = self.all()?;
        ids.retain(|id| !is_agent(id));
        Ok(ids)
    }

    /// The conversations of the sub-agents that `conversation` started.
    pub fn agents(&self, conversation: &ConversationId) -> Result<Vec<ConversationId>> {
        let mut ids = self.all()?;
        let of = format!("{}{AGENT}", conversation.0);
        ids.retain(|id| id.0.starts_with(&of));
        Ok(ids)
    }

    /// Both.
    fn all(&self) -> Result<Vec<ConversationId>> {
        let entries = match fs::read_dir(self.root.join("conversations")) {
            Ok(entries) => entries,
            // No conversation was started here yet.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            let id = ConversationId(entry.file_name().to_string_lossy().into_owned());
            // A file, or a name that is no id, is no conversation.
            if entry.file_type()?.is_dir() && self.conversation_dir(&id).is_ok() {
                ids.push(id);
            }
        }
        ids.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(ids)
    }

    /// Whether some store, in this process or another, holds the lease on
    /// this conversation: a turn of it runs. To ask takes the lock for a
    /// moment when none does, so ask only of one whose log says that a turn
    /// runs: nobody else is about to take that.
    pub fn held(&self, conversation: &ConversationId) -> Result<bool> {
        let lease = match File::open(self.conversation_dir(conversation)?.join("lease")) {
            Ok(lease) => lease,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        match lease.try_lock_shared() {
            Ok(()) => {
                drop(Lease(lease));
                Ok(false)
            }
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Whether the store has a directory for this conversation, even an empty one.
    pub fn exists(&self, conversation: &ConversationId) -> Result<bool> {
        Ok(self.conversation_dir(conversation)?.is_dir())
    }

    /// Deletes a conversation for good: its log, and the blobs that only
    /// its log names. One that another log names too stays, and so does
    /// what a redaction left. Fails with [`Error::Leased`] while a turn of
    /// it runs.
    ///
    /// The log goes last: if this is cut short, it is still there to
    /// delete again.
    pub fn delete(&self, conversation: &ConversationId) -> Result<()> {
        let dir = self.conversation_dir(conversation)?;
        // Keep every other log in place from the first scan until this
        // one is gone. Otherwise two deletes can each see the other as
        // the remaining owner of the same blob and both leave it behind.
        let _deleting = Hold::deleting(&self.root)?;
        stop("before the deletion lease");
        let lease = lease_there(&dir)?;
        // No lease finishes these once the log is gone.
        self.finish(conversation, redactions(&dir.join("log"))?)?;
        let mut only = HashSet::new();
        digests(&dir.join("log"), |digest| {
            only.insert(digest.to_owned());
        })?;
        // While this holds the blobs alone, each turn waits at its next put. So
        // all that can be done before that or after it is.
        let mut read = HashMap::new();
        for log in self.other_logs(conversation)? {
            let end = end(&log)?;
            digests(&log, |digest| {
                only.remove(digest);
            })?;
            read.insert(log, end);
        }
        stop("before it is alone");
        let alone = Hold::alone(&self.root)?;
        stop("alone");
        for log in self.other_logs(conversation)? {
            // Also one that is new.
            if read.get(&log) != Some(&end(&log)?) {
                digests(&log, |digest| {
                    only.remove(digest);
                })?;
            }
        }
        let blobs = LocalBlobStore::new(&self.root);
        let mut dirs = HashSet::new();
        for digest in only {
            let path = blobs.path(&Digest(digest))?;
            match fs::remove_file(&path) {
                Ok(()) => dirs.extend(path.parent().map(Path::to_owned)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        stop("removed");
        drop(alone);
        stop("before the blobs are synced");
        for dir in dirs {
            sync_dir(&dir)?;
        }
        remove_all(&dir)?;
        drop(lease);
        lock(&self.appended).remove(conversation);
        sync_dir(&self.root.join("conversations")).map_err(Error::from)
    }

    /// Finishes what a crash cut short, for when axolet starts: the redactions
    /// of conversations that nobody may open again, and files that were being
    /// written. What somebody else is at stays as it is. An error of one
    /// conversation does not keep the others from it. The first is returned.
    ///
    /// A redaction that is not finished is the last event of its log, so this
    /// reads only the last line of each, and takes no lease on the others.
    ///
    /// Fresh runs have stores of their own, which this does not reach.
    pub fn tidy(&self) -> Result<()> {
        let blobs = LocalBlobStore::new(&self.root);
        let mut result = Ok(());
        for id in self.all()? {
            let done = self.last_redacts(&id).and_then(|blob| match blob {
                Some(blob) if blobs.unfinished(&blob) => self.finish_there(&id),
                _ => Ok(()),
            });
            result = result.and(done);
        }
        let kept = LocalBlobStore::new(self.root.join(REGISTRY));
        result.and(blobs.sweep()).and(kept.sweep())
    }

    /// Finishes the redactions of `conversation`, if nobody has the lease. Not
    /// with `acquire`: that would bring one back that was deleted just now.
    fn finish_there(&self, conversation: &ConversationId) -> Result<()> {
        let dir = self.conversation_dir(conversation)?;
        stop("before it finishes");
        let lease = match lease_there(&dir) {
            Ok(Some(lease)) => lease,
            Ok(None) | Err(Error::Leased) => return Ok(()),
            Err(e) => return Err(e),
        };
        let log_dir = dir.join("log");
        // Not with `recover`, which refuses a log that is broken. As there, the
        // last line may be of a writer that died before its fsync.
        if let Some((_, path)) = segments(&log_dir)?.last() {
            File::open(path)?.sync_all()?;
        }
        let finished = self.finish(conversation, redactions(&log_dir)?);
        drop(lease);
        finished
    }

    /// The blob that the last event of `conversation` redacts, if it does.
    fn last_redacts(&self, conversation: &ConversationId) -> Result<Option<Digest>> {
        let log_dir = self.conversation_dir(conversation)?.join("log");
        for (_, path) in segments(&log_dir)?.iter().rev() {
            if let Some(line) = last_line(path)? {
                let event = serde_json::from_slice::<Event>(&line);
                return Ok(match event.map(|e| e.body) {
                    Ok(Body::Redacted(r)) => Some(r.blob),
                    _ => None,
                });
            }
        }
        Ok(None)
    }

    /// Finishes the redactions of `conversation` that were cut short. An event
    /// that names no blob has nothing to finish.
    fn finish(&self, conversation: &ConversationId, redacted: Vec<(Seq, Redacted)>) -> Result<()> {
        let blobs = LocalBlobStore::new(&self.root);
        for (seq, r) in redacted {
            match blobs.gone(conversation, seq, &r.blob, &r.reason) {
                Ok(()) | Err(Error::InvalidDigest(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The directories of all logs that can name a blob of `conversation`, but
    /// for its own.
    fn other_logs(&self, conversation: &ConversationId) -> Result<Vec<PathBuf>> {
        // The ledger and the record of the gate are logs of the store too.
        let mut logs = vec![self.root.join(LEDGER), self.root.join(GATE)];
        for other in self.all()? {
            if other != *conversation {
                logs.push(self.conversation_dir(&other)?);
            }
        }
        Ok(logs.iter().map(|dir| dir.join("log")).collect())
    }

    /// Deletes this whole store, which has `conversation` and no other. All
    /// its blobs go, whatever names them. As with [`delete`](Self::delete),
    /// the log goes last, and its first events after all others: they say what
    /// it is of.
    pub fn delete_all(&self, conversation: &ConversationId) -> Result<()> {
        let dir = self.conversation_dir(conversation)?;
        let lease = lease_there(&dir)?;
        remove_all(&self.root.join("blobs"))?;
        for (_, later) in segments(&dir.join("log"))?.iter().skip(1) {
            remove(later)?;
        }
        remove_all(&dir)?;
        drop(lease);
        lock(&self.appended).remove(conversation);
        remove_all(&self.root)?;
        match self.root.parent() {
            Some(above) => sync_dir(above).map_err(Error::from),
            None => Ok(()),
        }
    }

    /// Re-hash the chain and check every seq, from the first line to the head file.
    ///
    /// Returns the first seq where the log breaks. An incomplete last line
    /// is ignored: it was never acknowledged.
    pub fn verify(&self, conversation: &ConversationId) -> Result<Integrity> {
        let dir = self.conversation_dir(conversation)?;
        let head = read_head(&dir);
        let segments = segments(&dir.join("log"))?;
        let broken = |seq, problem| Ok(Integrity::Broken(Break { seq, problem }));

        let mut expected: Seq = 1;
        let mut prev: Option<Digest> = None;
        // A line whose `prev` doesn't match the line before it: either that
        // line or this one changed. The next line, or the head file, says
        // whether this one is as written.
        let mut suspect: Option<Seq> = None;
        let mut buf = Vec::new();
        for (i, (first, path)) in segments.iter().enumerate() {
            if *first != expected {
                return broken(expected, Problem::WrongSeq { found: *first });
            }
            let mut reader = BufReader::new(File::open(path)?);
            loop {
                match read_line(&mut reader, &mut buf)? {
                    Line::Eof => break,
                    Line::Partial if i + 1 == segments.len() => break,
                    Line::Partial => return broken(expected, Problem::Unreadable),
                    Line::Complete => {}
                }
                let Ok(link) = serde_json::from_slice::<Link>(&buf) else {
                    return broken(expected, Problem::Unreadable);
                };
                if link.seq != expected {
                    return broken(expected, Problem::WrongSeq { found: link.seq });
                }
                if let Some(k) = suspect {
                    // Line k is as written only if this line still chains to it.
                    let edited = if link.prev == prev { k - 1 } else { k };
                    return broken(edited, Problem::Edited);
                }
                let hash = line_digest(&buf);
                let anchor = head.as_ref().filter(|h| h.seq == expected);
                if link.prev != prev {
                    if expected == 1 {
                        return broken(1, Problem::Edited);
                    }
                    match anchor {
                        Some(h) if h.hash == hash => return broken(expected - 1, Problem::Edited),
                        Some(_) => return broken(expected, Problem::Edited),
                        None => suspect = Some(expected),
                    }
                }
                if anchor.is_some_and(|h| h.hash != hash) {
                    return broken(expected, Problem::Edited);
                }
                prev = Some(hash);
                expected += 1;
            }
        }
        if let Some(k) = suspect {
            // Nothing after line k vouches for it.
            return broken(k, Problem::Edited);
        }
        let last = expected - 1;
        match head {
            None if last == 0 => Ok(Integrity::Intact {
                head: 0,
                anchored: 0,
            }),
            None => broken(last, Problem::NoHead),
            Some(h) if h.seq > last => broken(last + 1, Problem::Missing),
            Some(h) => Ok(Integrity::Intact {
                head: last,
                anchored: h.seq,
            }),
        }
    }

    fn slots(&self) -> MutexGuard<'_, HashMap<ConversationId, Slot>> {
        lock(&self.slots)
    }

    /// Forget a writer after a failed append, unless a new lease replaced it.
    fn forget(&self, conversation: &ConversationId, writer: &Arc<Mutex<Writer>>) {
        let mut slots = self.slots();
        if slots
            .get(conversation)
            .is_some_and(|s| Arc::ptr_eq(&s.writer, writer))
        {
            slots.remove(conversation);
        }
    }

    /// Where tests inject a failed write.
    fn fail_point(&self) -> io::Result<()> {
        #[cfg(test)]
        if self
            .fail_next_write
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(io::Error::other("injected write failure"));
        }
        Ok(())
    }

    fn conversation_dir(&self, conversation: &ConversationId) -> Result<PathBuf> {
        let id = &conversation.0;
        if let Some(stream) = self.stream {
            return match id == stream {
                true => Ok(self.root.join(stream)),
                false => Err(Error::InvalidConversation(id.clone())),
            };
        }
        let ok = !id.is_empty()
            && id.len() <= 200
            && !id.starts_with('.')
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        if !ok {
            return Err(Error::InvalidConversation(id.clone()));
        }
        Ok(self.root.join("conversations").join(id))
    }

    fn write(
        &self,
        w: &mut Writer,
        conversation: &ConversationId,
        ev: EventDraft,
    ) -> Result<Event> {
        // With no head, readers can only recognize the first line as
        // possibly in flight. Publish its durable boundary before writing
        // a second line, even if the first attempt to do so failed.
        if w.head_behind && w.last_seq == 1 {
            write_head(&w.dir, w.last_seq, w.last_hash.as_ref(), false)?;
            w.head_behind = false;
        }
        let seq = w.last_seq + 1;
        let event = Event {
            v: ENVELOPE_VERSION,
            seq,
            ts: ev.ts,
            conversation: conversation.clone(),
            call: ev.call,
            cand: ev.cand,
            by: ev.by,
            body: ev.body,
            prev: w.last_hash.clone(),
        };
        let mut line = serde_json::to_vec(&event).map_err(|e| Error::Corrupt(e.to_string()))?;
        let hash = line_digest(&line);
        line.push(b'\n');

        if w.segment_len > 0 && w.segment_len + line.len() as u64 > self.segment_bytes {
            rotate(w, seq)?;
        }
        let before = w.segment_len;
        let written = w
            .segment
            .write_all(&line)
            .inspect(|()| stop("written"))
            .and_then(|()| self.fail_point())
            .and_then(|()| w.segment.sync_data())
            .inspect(|()| stop("synced"));
        if let Err(e) = written {
            // Take back whatever reached the file, so an append that failed
            // never stays in the log. If even that fails, the caller still
            // loses the lease, and recovery keeps the line only if it is whole.
            let _ = w
                .segment
                .set_len(before)
                .and_then(|()| w.segment.sync_data());
            return Err(e.into());
        }

        // Durable: everything below is a cache or a summary of the log.
        if let Some(index) = &mut w.index
            && index.write_all(&w.segment_len.to_le_bytes()).is_err()
        {
            w.index = None;
        }
        w.segment_len += line.len() as u64;
        w.last_seq = seq;
        w.last_hash = Some(hash);
        lock(&self.appended).insert(conversation.clone(), seq);
        w.head_behind = write_head(&w.dir, seq, w.last_hash.as_ref(), false).is_err();
        Ok(event)
    }
}

impl LogStore for JsonlStore {
    /// Takes the lease: an OS lock on the conversation's `lease` file.
    ///
    /// Recovers the log first: an incomplete last line, never acknowledged,
    /// is cut off, and missing or stale `.idx` files are rebuilt. Fails with
    /// [`Error::Leased`] while any store, in this process or another, holds
    /// the lease.
    fn acquire(&self, conversation: &ConversationId) -> Result<Fence> {
        let dir = self.conversation_dir(conversation)?;
        if self.slots().contains_key(conversation) {
            return Err(Error::Leased);
        }
        // From here on the OS lock keeps out every other acquire of this
        // conversation, so recovery runs without holding `slots`.
        let log_dir = dir.join("log");
        fs::create_dir_all(&log_dir)?;
        sync_dir(&log_dir)?;
        sync_dir(&dir)?;
        if let Some(above) = dir.parent() {
            sync_dir(above)?;
        }

        let (mut lease, new) = lock_lease(&dir.join("lease"), true)?;
        let mut text = Vec::new();
        lease.0.read_to_end(&mut text)?;
        let last = str::from_utf8(&text)
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok());
        let fence = Fence(match last {
            Some(last) => last
                .checked_add(1)
                .ok_or_else(|| Error::Corrupt(format!("lease token `{last}`")))?,
            None if new => 1,
            // Older versions emptied the file before they wrote it, and a
            // crash could leave it so. What it had is lost, but no count gets
            // to the time in nanoseconds: a lease takes longer than one.
            None => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos() as u64,
        });
        stop("before the token");
        write_token(&mut lease.0, last, fence.0)?;
        stop("after the token");
        lease.0.sync_all()?;

        let (writer, redacted) = recover(lease, dir, &log_dir)?;
        // The head file is right again, and the log may be a new one.
        lock(&self.appended).remove(conversation);
        self.finish(conversation, redacted)?;
        let writer = Arc::new(Mutex::new(writer));
        self.slots()
            .insert(conversation.clone(), Slot { fence, writer });
        Ok(fence)
    }

    fn release(&self, conversation: &ConversationId, fence: Fence) -> Result<()> {
        let slot = match self.slots().entry(conversation.clone()) {
            Entry::Occupied(e) if e.get().fence == fence => e.remove(),
            _ => return Err(Error::StaleFence),
        };
        // Waits for an append in progress, then stops the ones queued behind it.
        lock(&slot.writer).live = false;
        Ok(())
    }

    fn append(&self, conversation: &ConversationId, ev: EventDraft, fence: Fence) -> Result<Event> {
        let writer = match self.slots().get(conversation) {
            Some(s) if s.fence == fence => Arc::clone(&s.writer),
            _ => return Err(Error::StaleFence),
        };
        let mut w = lock(&writer);
        if !w.live {
            return Err(Error::StaleFence);
        }
        let result = self.write(&mut w, conversation, ev);
        if matches!(result, Err(Error::Io(_))) {
            // An fsync failed, or the segment may be in a state we don't
            // know: drop the lease, so the next writer recovers the log first.
            w.live = false;
            drop(w);
            self.forget(conversation, &writer);
        }
        result
    }

    fn read(&self, conversation: &ConversationId, start: Seq, limit: u32) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        self.scan(conversation, start, limit, |line, path| {
            out.push(serde_json::from_slice(line).map_err(|e| corrupt(path, e))?);
            Ok(())
        })?;
        Ok(out)
    }

    /// What the head file names. It is written once its line is durable, so
    /// no reader sees a line that a failed append takes back (O1). `read` and
    /// `read_raw` stop there too.
    ///
    /// Without a readable head, only trust the physical tail when we
    /// can exclude a writer for the entire scan. A lost first head still
    /// needs recovery before its single line can be published.
    fn head(&self, conversation: &ConversationId) -> Result<Seq> {
        let dir = self.conversation_dir(conversation)?;
        let named = match read_head(&dir) {
            Some(head) => head.seq,
            None => {
                let local = lock(&self.appended).contains_key(conversation);
                unanchored_head(&dir, local)?
            }
        };
        let appended = lock(&self.appended).get(conversation).copied();
        Ok(match appended {
            // Else another store deleted it.
            Some(appended) if dir.is_dir() => named.max(appended),
            _ => named,
        })
    }
}

/// Writes the token `next` over the one before it. A crash can leave the
/// first bytes of the new one and the last of the old one. Where both have as
/// many digits that is never less than the old one. So where `next` has one
/// more, as 10 after 9, the old one gets a zero first: 9, 90, 10.
fn write_token(lease: &mut File, last: Option<u64>, next: u64) -> io::Result<()> {
    let next = format!("{next}\n");
    let longer = last.map(|last| format!("{last}0\n"));
    if let Some(longer) = longer.filter(|longer| longer.len() == next.len()) {
        lease.rewind()?;
        lease.write_all(longer.as_bytes())?;
        stop("within the token");
    }
    lease.rewind()?;
    lease.write_all(next.as_bytes())?;
    // What could not be read may have been longer.
    lease.set_len(next.len() as u64)
}

/// Take the exclusive lease for writing or deletion. The second result
/// says whether the locked file is known to be new.
fn lock_lease(path: &Path, create: bool) -> Result<(Lease, bool)> {
    use std::time::{Duration, Instant};

    let mut open = OpenOptions::new();
    open.read(true).write(create);
    let (mut lease, mut new) = if create {
        match open.clone().create_new(true).open(path) {
            Ok(file) => (file, true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (open.open(path)?, false),
            Err(e) => return Err(e.into()),
        }
    } else {
        (open.open(path)?, false)
    };
    let began = Instant::now();
    loop {
        match lease.try_lock() {
            Ok(()) => return Ok((Lease(lease), new)),
            Err(TryLockError::WouldBlock) if began.elapsed() < Duration::from_millis(250) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::Leased),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        // A writer excludes even a shared lock. Only give a reader
        // scanning an unanchored log a short chance to finish.
        match lease.try_lock_shared() {
            Ok(()) => drop(Lease(lease)),
            Err(TryLockError::WouldBlock) => return Err(Error::Leased),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        stop("waiting for a reader");
        std::thread::sleep(Duration::from_millis(1));
        // Reopen in case a deletion removed the file while we waited.
        lease = open.open(path)?;
        new = false;
    }
}

/// The lease of the conversation in `dir`, to delete it: not with `acquire`,
/// which would make one that is not there. `None` if it never had one.
fn lease_there(dir: &Path) -> Result<Option<Lease>> {
    match lock_lease(&dir.join("lease"), false) {
        Ok((lease, _)) => Ok(Some(lease)),
        Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The last segment of a log, its size and its last line.
type End = (PathBuf, u64, Option<Vec<u8>>);

/// How far a log goes, or `None` if it has no segment.
/// Only the end of a log ever changes, so one with the same end is the same. A
/// line that an append took back can be as long as the one after it, so the
/// size alone does not say it.
fn end(log_dir: &Path) -> Result<Option<End>> {
    let Some((_, path)) = segments(log_dir)?.pop() else {
        return Ok(None);
    };
    let len = fs::metadata(&path)?.len();
    let last = last_line(&path)?;
    Ok(Some((path, len, last)))
}

/// Every digest that the lines of a log name, whatever kind of event names
/// it: also one that this axolet does not know (F5).
fn digests(log_dir: &Path, mut each: impl FnMut(&str)) -> Result<()> {
    const PREFIX: &str = "sha256:";
    for (_, path) in segments(log_dir)? {
        for line in BufReader::new(File::open(path)?).split(b'\n') {
            let line = line?;
            let line = String::from_utf8_lossy(&line);
            for (at, _) in line.match_indices(PREFIX) {
                let digest = line.get(at..at + PREFIX.len() + 64);
                let hex = |d: &&str| {
                    let mut hex = d[PREFIX.len()..].bytes();
                    hex.all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                };
                if let Some(digest) = digest.filter(hex) {
                    each(digest);
                }
            }
        }
    }
    Ok(())
}

/// The redactions in a log that is deleted. Lines that can't be read are left
/// out: also a broken log can be deleted.
fn redactions(log_dir: &Path) -> Result<Vec<(Seq, Redacted)>> {
    let mut found = Vec::new();
    let mut line = Vec::new();
    for (_, path) in segments(log_dir)? {
        let mut reader = BufReader::new(File::open(path)?);
        while read_line(&mut reader, &mut line)? == Line::Complete {
            let event = serde_json::from_slice::<Event>(&line);
            if let Ok((seq, Body::Redacted(r))) = event.map(|e| (e.seq, e.body)) {
                found.push((seq, r));
            }
        }
    }
    Ok(found)
}

/// Start a new segment for `w`, whose first line is `first`.
fn rotate(w: &mut Writer, first: Seq) -> Result<()> {
    let log_dir = w.dir.join("log");
    let segment = OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(segment_path(&log_dir, first))?;
    sync_dir(&log_dir)?;
    w.segment = segment;
    w.segment_len = 0;
    w.index = File::create(index_path(&log_dir, first)).ok();
    Ok(())
}

/// Cut off an incomplete last line, rebuild `.idx` files, rewrite the head
/// file, and open the last segment for appending. Also gives the redactions
/// in that segment.
fn recover(lease: Lease, dir: PathBuf, log_dir: &Path) -> Result<(Writer, Vec<(Seq, Redacted)>)> {
    let mut segments = segments(log_dir)?;
    rebuild_indexes(log_dir, &segments)?;
    let (first, path, scan) = loop {
        let Some((first, path)) = segments.pop() else {
            let path = segment_path(log_dir, 1);
            File::create(&path)?;
            sync_dir(log_dir)?;
            break (1, path, Scan::default());
        };
        let scan = scan_segment(&path, first)?;
        let file = OpenOptions::new().write(true).open(&path)?;
        if scan.valid_len < file.metadata()?.len() {
            file.set_len(scan.valid_len)?;
        }
        // Also a whole last line may be of a writer that died before its fsync.
        file.sync_all()?;
        if scan.offsets.is_empty() && !segments.is_empty() {
            // A segment created by a rotation whose first line never became durable.
            fs::remove_file(&path)?;
            let _ = fs::remove_file(index_path(log_dir, first));
            sync_dir(log_dir)?;
            continue;
        }
        if scan.offsets.is_empty() && first != 1 {
            return Err(Error::Corrupt(format!(
                "the only segment starts at seq {first}"
            )));
        }
        break (first, path, scan);
    };

    let index = index_path(log_dir, first);
    write_index(&index, &scan.offsets)?;
    let last_seq = first + scan.offsets.len() as u64 - 1;
    check_head(&dir, log_dir, last_seq)?;
    if let Some(hash) = &scan.last_hash {
        write_head(&dir, last_seq, Some(hash), true)?;
    }
    let writer = Writer {
        _lease: lease,
        live: true,
        dir,
        segment: OpenOptions::new().append(true).open(&path)?,
        segment_len: scan.valid_len,
        index: OpenOptions::new().append(true).open(&index).ok(),
        last_seq,
        last_hash: scan.last_hash,
        head_behind: false,
    };
    Ok((writer, scan.redacted))
}

/// Rebuild the `.idx` of each segment but the last whose length doesn't
/// match its number of lines. `recover` rewrites the last one's anyway.
fn rebuild_indexes(log_dir: &Path, segments: &[(Seq, PathBuf)]) -> Result<()> {
    for pair in segments.windows(2) {
        let ((first, path), (next, _)) = (&pair[0], &pair[1]);
        let index = index_path(log_dir, *first);
        if !fs::metadata(&index).is_ok_and(|m| m.len() == (next - first) * 8) {
            write_index(&index, &scan_segment(path, *first)?.offsets)?;
        }
    }
    Ok(())
}

/// Refuse to recover a log that `verify` would call broken through its head
/// file: lines cut off the end, or an edit to the line the head file
/// recorded (for the last line, the head file is the only witness).
/// Rewriting the head file would hide both.
///
/// A head file that can't be read is rebuilt: appends don't fsync it, so a
/// crash can leave it empty. One that names an earlier seq is fine for the
/// same reason, as long as that line still matches.
fn check_head(dir: &Path, log_dir: &Path, last_seq: Seq) -> Result<()> {
    let Some(head) = read_head(dir) else {
        return Ok(());
    };
    if head.seq > last_seq {
        return Err(Error::Corrupt(format!(
            "the head file names seq {} but the log ends at seq {last_seq}: lines were removed",
            head.seq
        )));
    }
    match line_at(log_dir, head.seq)? {
        Some(line) if line_digest(&line) == head.hash => Ok(()),
        _ => Err(Error::Corrupt(format!(
            "seq {} does not match the head file: the line was changed",
            head.seq
        ))),
    }
}

fn read_head(dir: &Path) -> Option<Head> {
    let bytes = fs::read(dir.join("head")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn unanchored_head(dir: &Path, local: bool) -> Result<Seq> {
    // Do not compete for the lease while the first writer creates it.
    if segments(&dir.join("log"))?.is_empty() {
        return Ok(0);
    }
    let lease = match File::open(dir.join("lease")) {
        Ok(lease) => lease,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    let _guard = match lease.try_lock_shared() {
        Ok(()) => Lease(lease),
        // A writer may have published the head since our first look.
        Err(TryLockError::WouldBlock) => {
            if let Some(head) = read_head(dir) {
                return Ok(head.seq);
            }
            if local {
                // Keep reporting corruption of a line we wrote, but do
                // not use the physical tail as a publication boundary.
                last_seq(&segments(&dir.join("log"))?)?;
            }
            return Ok(0);
        }
        Err(TryLockError::Error(e)) => return Err(e.into()),
    };
    if let Some(head) = read_head(dir) {
        return Ok(head.seq);
    }
    let last = last_seq(&segments(&dir.join("log"))?)?.unwrap_or(0);
    Ok(if last == 1 && !dir.join("head").exists() {
        0
    } else {
        last
    })
}

/// The seq of the last complete line, or `None` for an empty log.
fn last_seq(segments: &[(Seq, PathBuf)]) -> Result<Option<Seq>> {
    for (_, path) in segments.iter().rev() {
        if let Some(line) = last_line(path)? {
            let link: Link = serde_json::from_slice(&line).map_err(|e| corrupt(path, e))?;
            return Ok(Some(link.seq));
        }
    }
    Ok(None)
}

/// The raw bytes of the line with `seq`, without its newline.
fn line_at(log_dir: &Path, seq: Seq) -> Result<Option<Vec<u8>>> {
    let mut out = None;
    walk(log_dir, &segments(log_dir)?, seq, |line, path| {
        let link: Link = serde_json::from_slice(line).map_err(|e| corrupt(path, e))?;
        out = (link.seq == seq).then(|| line.to_vec());
        Ok(false)
    })?;
    Ok(out)
}

/// Calls `f` on each complete line from the first with `seq >= start` to
/// the end of the log, with the segment it is in, until `f` returns false.
/// Only the lines up to that first one are parsed, and the `.idx` usually
/// finds it without reading the ones before it.
fn walk(
    log_dir: &Path,
    segments: &[(Seq, PathBuf)],
    start: Seq,
    mut f: impl FnMut(&[u8], &Path) -> Result<bool>,
) -> Result<()> {
    let from = segments
        .partition_point(|(first, _)| *first <= start)
        .saturating_sub(1);
    let mut found = false;
    let mut buf = Vec::new();
    for (first, path) in &segments[from..] {
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = if !found
            && start > *first
            && index_lookup(log_dir, *first, start, &mut reader, &mut buf).is_some()
        {
            found = true;
            Line::Complete
        } else {
            reader.rewind()?;
            read_line(&mut reader, &mut buf)?
        };
        while line == Line::Complete {
            if !found {
                let link: Link = serde_json::from_slice(&buf).map_err(|e| corrupt(path, e))?;
                found = link.seq >= start;
            }
            if found && !f(&buf, path)? {
                return Ok(());
            }
            line = read_line(&mut reader, &mut buf)?;
        }
    }
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Scan {
    /// Byte offset of each complete line.
    offsets: Vec<u64>,
    /// Bytes up to the end of the last complete line.
    valid_len: u64,
    last_hash: Option<Digest>,
    redacted: Vec<(Seq, Redacted)>,
}

/// Read a segment's complete lines and check that they are numbered from `first`.
fn scan_segment(path: &Path, first: Seq) -> Result<Scan> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut buf = Vec::new();
    let mut scan = Scan::default();
    while read_line(&mut reader, &mut buf)? == Line::Complete {
        let link: Link = serde_json::from_slice(&buf).map_err(|e| corrupt(path, e))?;
        let expected = first + scan.offsets.len() as u64;
        if link.seq != expected {
            return Err(Error::Corrupt(format!(
                "{}: seq {} where {expected} belongs",
                path.display(),
                link.seq
            )));
        }
        scan.offsets.push(scan.valid_len);
        scan.valid_len += buf.len() as u64 + 1;
        scan.last_hash = Some(line_digest(&buf));
        if link.kind.as_deref() == Some("redacted") {
            let event: Event = serde_json::from_slice(&buf).map_err(|e| corrupt(path, e))?;
            if let Body::Redacted(r) = event.body {
                scan.redacted.push((event.seq, r));
            }
        }
    }
    Ok(scan)
}

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Complete,
    /// Bytes without a final newline: a write that never finished.
    Partial,
    Eof,
}

/// Read one line into `buf`, without its newline.
fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<Line> {
    buf.clear();
    if reader.read_until(b'\n', buf)? == 0 {
        return Ok(Line::Eof);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        Ok(Line::Complete)
    } else {
        Ok(Line::Partial)
    }
}

/// The last complete line of a file, without its newline.
fn last_line(path: &Path) -> io::Result<Option<Vec<u8>>> {
    const CHUNK: u64 = 8192;
    let mut file = File::open(path)?;
    let mut pos = file.metadata()?.len();
    let mut tail: Vec<u8> = Vec::new();
    loop {
        if let Some(end) = tail.iter().rposition(|&b| b == b'\n') {
            if let Some(start) = tail[..end].iter().rposition(|&b| b == b'\n') {
                return Ok(Some(tail[start + 1..end].to_vec()));
            }
            if pos == 0 {
                tail.truncate(end);
                return Ok(Some(tail));
            }
        } else if pos == 0 {
            return Ok(None);
        }
        let n = pos.min(CHUNK);
        pos -= n;
        let mut chunk = vec![0; n as usize];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&tail);
        tail = chunk;
    }
}

/// Read the line with `seq` into `buf`, from the offset that the `.idx` of
/// the segment starting at `first` gives, if the line there really is
/// `seq`. Any doubt gives `None`.
fn index_lookup(
    log_dir: &Path,
    first: Seq,
    seq: Seq,
    segment: &mut BufReader<File>,
    buf: &mut Vec<u8>,
) -> Option<()> {
    let mut index = File::open(index_path(log_dir, first)).ok()?;
    index.seek(SeekFrom::Start((seq - first) * 8)).ok()?;
    let mut bytes = [0; 8];
    index.read_exact(&mut bytes).ok()?;
    segment
        .seek(SeekFrom::Start(u64::from_le_bytes(bytes)))
        .ok()?;
    if read_line(segment, buf).ok()? != Line::Complete {
        return None;
    }
    let link: Link = serde_json::from_slice(buf).ok()?;
    (link.seq == seq).then_some(())
}

fn write_index(path: &Path, offsets: &[u64]) -> io::Result<()> {
    let bytes: Vec<u8> = offsets.iter().flat_map(|o| o.to_le_bytes()).collect();
    fs::write(path, bytes)
}

/// Replace the head file. `durable` also fsyncs it; after an append it is
/// not, because the log line already is and recovery rewrites the head.
fn write_head(dir: &Path, seq: Seq, hash: Option<&Digest>, durable: bool) -> io::Result<()> {
    let Some(hash) = hash else { return Ok(()) };
    let mut text = serde_json::to_vec(&Head {
        seq,
        hash: hash.clone(),
    })
    .map_err(io::Error::other)?;
    text.push(b'\n');
    let tmp = dir.join("head.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&text)?;
    if durable {
        file.sync_all()?;
    }
    fs::rename(&tmp, dir.join("head"))?;
    if durable {
        sync_dir(dir)?;
    }
    Ok(())
}

/// Segments of a log, sorted by first seq. A missing directory has none.
fn segments(log_dir: &Path) -> io::Result<Vec<(Seq, PathBuf)>> {
    let entries = match fs::read_dir(log_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else {
            continue;
        };
        if stem.len() == 20
            && stem.bytes().all(|b| b.is_ascii_digit())
            && let Ok(first) = stem.parse()
        {
            out.push((first, entry.path()));
        }
    }
    out.sort();
    Ok(out)
}

fn segment_path(log_dir: &Path, first: Seq) -> PathBuf {
    log_dir.join(format!("{first:020}.jsonl"))
}

fn index_path(log_dir: &Path, first: Seq) -> PathBuf {
    log_dir.join(format!("{first:020}.idx"))
}

/// Removes a directory with all in it. That another did is as good.
fn remove_all(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn corrupt(path: &Path, e: serde_json::Error) -> Error {
    Error::Corrupt(format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use crate::{BlobStore, Content};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use types::{Body, By, ConversationState};

    use super::*;
    use crate::stops::{self, Child};

    fn ev(step: u32) -> EventDraft {
        EventDraft {
            ts: "2026-12-03T10:15:02.123Z".parse().unwrap(),
            call: None,
            cand: None,
            by: By::Kernel,
            body: Body::ConversationState(ConversationState::Running { step }),
        }
    }

    #[test]
    fn it_says_whether_the_lease_is_held_and_leaves_it_free() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (JsonlStore::new(tmp.path()), JsonlStore::new(tmp.path()));
        let id = ConversationId("conv_1".into());
        assert!(!two.held(&id).unwrap());
        let fence = one.acquire(&id).unwrap();
        assert!(two.held(&id).unwrap());
        one.release(&id, fence).unwrap();
        assert!(!two.held(&id).unwrap());
        two.acquire(&id).unwrap();
    }

    #[test]
    fn a_crash_while_the_lease_is_taken_gives_no_token_twice() {
        let conv = ConversationId("c".into());
        if let Some(root) = stops::root() {
            JsonlStore::new(root).acquire(&conv).unwrap();
            return;
        }
        let test = "jsonl::tests::a_crash_while_the_lease_is_taken_gives_no_token_twice";
        for at in ["before the token", "after the token"] {
            let dir = tempfile::tempdir().unwrap();
            let store = JsonlStore::new(dir.path());
            let mut old = Fence(0);
            // Past 9, where the number gets longer.
            for _ in 0..12 {
                let child = Child::stopped(test, dir.path(), at);
                assert!(matches!(store.acquire(&conv), Err(Error::Leased)), "{at}");
                child.goes_on();
                Child::stopped(test, dir.path(), at).dies();
                let new = store.acquire(&conv).unwrap();
                assert!(new > old, "{at}: {new:?} after {old:?}");
                // It lost no count, or it would go on from the time.
                assert!(new.0 <= old.0 + 3, "{at}: {new:?} after {old:?}");
                let stale = store.append(&conv, ev(0), old);
                assert!(matches!(stale, Err(Error::StaleFence)), "{at}");
                store.append(&conv, ev(0), new).unwrap();
                store.release(&conv, new).unwrap();
                old = new;
            }
        }
        // One that gets longer is written in two steps.
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        store.acquire(&conv).unwrap();
        drop(store);
        for last in [9, 99, 999] {
            let lease = dir.path().join("conversations/c/lease");
            fs::write(lease, format!("{last}\n")).unwrap();
            Child::stopped(test, dir.path(), "within the token").dies();
            let store = JsonlStore::new(dir.path());
            assert!(store.acquire(&conv).unwrap().0 > last);
        }
    }

    #[test]
    fn a_token_that_was_half_written_is_not_followed_by_a_lower_one() {
        let dir = tempfile::tempdir().unwrap();
        let (store, conv) = (JsonlStore::new(dir.path()), ConversationId("c".into()));
        let lease = dir.path().join("conversations/c/lease");
        let next = || {
            let fence = store.acquire(&conv).unwrap();
            store.release(&conv, fence).unwrap();
            fence.0
        };
        // One more each time, also where the number gets longer.
        for k in 1..=120 {
            assert_eq!(next(), k);
        }
        for last in [
            1, 8, 9, 10, 19, 89, 90, 99, 109, 199, 999, 1099, 9999, 129_999,
        ] {
            let old = format!("{last}\n").into_bytes();
            fs::write(&lease, &old).unwrap();
            assert!(next() > last);
            let new = fs::read(&lease).unwrap();
            // What the file has after each write of it.
            let mut stages = vec![old];
            if new.len() > stages[0].len() {
                stages.push(format!("{last}0\n").into_bytes());
            }
            stages.push(new);
            for pair in stages.windows(2) {
                for cut in 0..=pair[1].len() {
                    let mut torn = pair[1][..cut].to_vec();
                    torn.extend(pair[0].iter().skip(cut));
                    fs::write(&lease, &torn).unwrap();
                    let after = next();
                    assert!(after > last, "{after} after {last}, from {torn:?}");
                }
            }
        }
        // As an older version left it, or a power cut.
        // The time in nanoseconds, and not in anything longer than a lease takes.
        let mut last = 1_000_000_000_000_000_000;
        let long = "x".repeat(99);
        for lost in ["", "\n", "12\0\0", "x", &long] {
            fs::write(&lease, lost).unwrap();
            let after = next();
            assert!(after > last, "{after} after {last}, from {lost:?}");
            last = next();
            assert_eq!(last, after + 1);
        }

        fs::write(&lease, format!("{}\n", u64::MAX)).unwrap();
        let store = JsonlStore::new(dir.path());
        assert!(matches!(store.acquire(&conv), Err(Error::Corrupt(_))));
    }

    #[test]
    fn reads_use_the_index() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = JsonlStore::new(dir.path());
        let conv = ConversationId("c".into());
        let fence = store.acquire(&conv).unwrap();
        for step in 0..5 {
            store.append(&conv, ev(step), fence).unwrap();
        }
        let log_dir = dir.path().join("conversations/c/log");
        let mut segment = BufReader::new(File::open(segment_path(&log_dir, 1)).unwrap());
        let text = fs::read_to_string(segment_path(&log_dir, 1)).unwrap();
        let mut buf = Vec::new();
        assert_eq!(
            index_lookup(&log_dir, 1, 4, &mut segment, &mut buf),
            Some(())
        );
        assert_eq!(buf, text.lines().nth(3).unwrap().as_bytes());
        assert_eq!(index_lookup(&log_dir, 1, 6, &mut segment, &mut buf), None);
    }

    #[test]
    fn a_failed_append_leaves_no_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = JsonlStore::new(dir.path());
        let conv = ConversationId("c".into());
        let fence = store.acquire(&conv).unwrap();
        store.append(&conv, ev(0), fence).unwrap();
        store.append(&conv, ev(1), fence).unwrap();
        let segment = segment_path(&dir.path().join("conversations/c/log"), 1);
        let len = fs::metadata(&segment).unwrap().len();

        // The line is written, then the write fails.
        store.fail_next_write.store(true, Ordering::SeqCst);
        assert!(matches!(
            store.append(&conv, ev(2), fence),
            Err(Error::Io(_))
        ));
        assert_eq!(fs::metadata(&segment).unwrap().len(), len);
        assert_eq!(store.head(&conv).unwrap(), 2);
        // The lease is gone; the next writer recovers first.
        assert!(matches!(
            store.append(&conv, ev(2), fence),
            Err(Error::StaleFence)
        ));
        let fence = store.acquire(&conv).unwrap();
        assert_eq!(store.append(&conv, ev(2), fence).unwrap().seq, 3);
        assert_eq!(
            store.verify(&conv).unwrap(),
            Integrity::Intact {
                head: 3,
                anchored: 3
            }
        );
    }

    /// A store with a log of two events, and another store, as another
    /// process has it.
    fn two_events() -> (tempfile::TempDir, ConversationId, [JsonlStore; 2]) {
        let dir = tempfile::tempdir().unwrap();
        let stores = [0; 2].map(|_| JsonlStore::new(dir.path()));
        let conv = ConversationId("c".into());
        let fence = stores[0].acquire(&conv).unwrap();
        for step in 0..2 {
            stores[0].append(&conv, ev(step), fence).unwrap();
        }
        stores[0].release(&conv, fence).unwrap();
        (dir, conv, stores)
    }

    /// The last seq that each way to read the log comes to.
    fn ends(store: &JsonlStore, conv: &ConversationId) -> [Seq; 3] {
        let events = store.read(conv, 1, 9).unwrap();
        let raw = store.read_raw(conv, 1, 9).unwrap();
        let head = store.head(conv).unwrap();
        // One past the head says nothing either.
        assert!(store.read(conv, head + 1, 9).unwrap().is_empty());
        [head, events.last().map_or(0, |e| e.seq), raw.len() as Seq]
    }

    #[test]
    fn no_other_process_reads_an_event_before_it_is_durable() {
        if let Some(root) = stops::root() {
            let (store, conv) = (JsonlStore::new(root), ConversationId("c".into()));
            let fence = store.acquire(&conv).unwrap();
            store.append(&conv, ev(2), fence).unwrap();
            return;
        }
        let test = "jsonl::tests::no_other_process_reads_an_event_before_it_is_durable";
        for at in ["written", "synced"] {
            let (dir, conv, [store, _]) = two_events();
            let child = Child::stopped(test, dir.path(), at);
            assert_eq!(ends(&store, &conv), [2; 3], "{at}");
            child.goes_on();
            assert_eq!(ends(&store, &conv), [3; 3], "{at}");

            // One that died there wrote a whole line: the next lease keeps
            // it, and no other event ever has its seq.
            let child = Child::stopped(test, dir.path(), at);
            child.dies();
            assert_eq!(ends(&store, &conv), [3; 3], "{at}");
            let fence = store.acquire(&conv).unwrap();
            assert_eq!(ends(&store, &conv), [4; 3], "{at}");
            assert_eq!(store.append(&conv, ev(4), fence).unwrap().seq, 5);
            assert_eq!(ends(&store, &conv), [5; 3], "{at}");
        }
    }

    #[test]
    fn a_first_event_is_not_read_before_it_is_durable() {
        let test = "jsonl::tests::a_first_event_is_not_read_before_it_is_durable";
        let conv = ConversationId("c".into());
        if let Some(root) = stops::root() {
            let store = JsonlStore::new(root);
            let fence = store.acquire(&conv).unwrap();
            store.append(&conv, ev(0), fence).unwrap();
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlStore::new(dir.path());
        let child = Child::stopped(test, dir.path(), "written");
        assert_eq!(ends(&store, &conv), [0; 3]);
        child.goes_on();
        assert_eq!(ends(&store, &conv), [1; 3]);
    }

    #[test]
    fn a_reader_checking_the_tail_does_not_turn_away_the_next_writer() {
        let test = "jsonl::tests::a_reader_checking_the_tail_does_not_turn_away_the_next_writer";
        if let Some(root) = stops::root() {
            let store = JsonlStore::new(root);
            store.acquire(&ConversationId("c".into())).unwrap();
            return;
        }
        let (dir, conv, [store, _]) = two_events();
        let path = dir.path().join("conversations/c");
        fs::write(path.join("head"), "").unwrap();
        // Hold the shared lock used by unanchored_head until the writer
        // has actually met it, without depending on thread timing.
        let reader = File::open(path.join("lease")).unwrap();
        reader.try_lock_shared().unwrap();
        // Even a reader that never lets go cannot make us wait forever.
        assert!(matches!(store.acquire(&conv), Err(Error::Leased)));
        let child = Child::stopped(test, dir.path(), "waiting for a reader");
        reader.unlock().unwrap();
        child.goes_on();
        assert_eq!(read_head(&path).unwrap().seq, 2);
        assert_eq!(ends(&store, &conv), [2; 3]);
    }

    #[test]
    fn an_unreadable_head_does_not_expose_an_in_flight_write() {
        let test = "jsonl::tests::an_unreadable_head_does_not_expose_an_in_flight_write";
        let conv = ConversationId("c".into());
        if let Some(root) = stops::root() {
            let writer = JsonlStore::new(root);
            let fence = writer.acquire(&conv).unwrap();
            writer.append(&conv, ev(0), fence).unwrap();
            return;
        }
        for prior in [0, 2] {
            let dir = tempfile::tempdir().unwrap();
            let reader = JsonlStore::new(dir.path());
            if prior > 0 {
                let writer = JsonlStore::new(dir.path());
                let fence = writer.acquire(&conv).unwrap();
                for step in 0..prior {
                    writer.append(&conv, ev(step), fence).unwrap();
                }
            }
            let child = Child::stopped(test, dir.path(), "written");
            fs::write(dir.path().join("conversations/c/head"), "broken").unwrap();
            let visible = ends(&reader, &conv);
            child.goes_on();
            assert!(visible.iter().all(|n| *n <= Seq::from(prior)));
            assert_eq!(ends(&reader, &conv), [Seq::from(prior) + 1; 3]);
        }
    }

    #[test]
    fn a_failed_first_head_write_does_not_publish_the_next_line() {
        let test = "jsonl::tests::a_failed_first_head_write_does_not_publish_the_next_line";
        let conv = ConversationId("c".into());
        if let Some(root) = stops::root() {
            let store = JsonlStore::new(&root);
            let fence = store.acquire(&conv).unwrap();
            let tmp = root.join("conversations/c/head.tmp");
            fs::create_dir(&tmp).unwrap();
            store.append(&conv, ev(0), fence).unwrap();
            fs::remove_dir(tmp).unwrap();

            let fail = root.join("fail").exists();
            store.fail_next_write.store(fail, Ordering::SeqCst);
            assert_eq!(store.append(&conv, ev(1), fence).is_err(), fail);
            return;
        }

        for fail in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            if fail {
                fs::write(dir.path().join("fail"), "").unwrap();
            }
            let reader = JsonlStore::new(dir.path());
            let child = Child::stopped_after(test, dir.path(), "written", 1);
            let before_sync = ends(&reader, &conv);
            child.goes_on();
            assert_eq!(before_sync, [1; 3]);
            let last = if fail { 1 } else { 2 };
            assert_eq!(ends(&reader, &conv), [last; 3]);
            reader.acquire(&conv).unwrap();
            assert_eq!(ends(&reader, &conv), [last; 3]);
        }
    }

    #[test]
    fn a_head_file_that_was_not_written_hides_nothing_for_long() {
        let (dir, conv, [store, other]) = two_events();
        let head = dir.path().join("conversations/c/head.tmp");
        let fence = store.acquire(&conv).unwrap();
        // Nothing can be written there.
        fs::create_dir(&head).unwrap();
        store.append(&conv, ev(2), fence).unwrap();
        assert_eq!(ends(&store, &conv), [3; 3]);
        assert_eq!(ends(&other, &conv), [2; 3]);
        // They agree from the next append on, or from the end of the lease.
        fs::remove_dir(&head).unwrap();
        store.append(&conv, ev(3), fence).unwrap();
        assert_eq!(ends(&other, &conv), [4; 3]);
        fs::create_dir(&head).unwrap();
        store.append(&conv, ev(4), fence).unwrap();
        fs::remove_dir(&head).unwrap();
        assert_eq!(ends(&other, &conv), [4; 3]);
        store.release(&conv, fence).unwrap();
        assert_eq!(ends(&other, &conv), [5; 3]);

        // What this store has shown it still shows without the lease.
        let fence = store.acquire(&conv).unwrap();
        fs::create_dir(&head).unwrap();
        store.append(&conv, ev(5), fence).unwrap();
        store.release(&conv, fence).unwrap();
        assert_eq!(ends(&store, &conv), [6; 3]);
        fs::remove_dir(&head).unwrap();
        other.acquire(&conv).unwrap();
        assert_eq!(ends(&other, &conv), [6; 3]);
    }

    #[test]
    fn a_log_whose_head_file_is_lost_is_read_to_its_last_line() {
        let (dir, conv, [_, other]) = two_events();
        let head = dir.path().join("conversations/c/head");
        fs::write(&head, "").unwrap();
        assert_eq!(ends(&other, &conv), [2; 3]);
        fs::remove_file(&head).unwrap();
        assert_eq!(ends(&other, &conv), [2; 3]);
    }

    #[test]
    fn one_conversation_does_not_block_another() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = JsonlStore::new(dir.path());
        let (a, b) = (ConversationId("a".into()), ConversationId("b".into()));
        store.acquire(&a).unwrap();
        let fence_b = store.acquire(&b).unwrap();

        // As if an append to `a` were stuck in a slow fsync.
        let writer_a = Arc::clone(&store.slots().get(&a).unwrap().writer);
        let held = lock(&writer_a);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let (store, b) = (&store, &b);
            s.spawn(move || {
                let seq = store
                    .append(b, ev(0), fence_b)
                    .map(|e| e.seq)
                    .map_err(|e| e.to_string());
                tx.send(seq).unwrap();
            });
            let got = rx.recv_timeout(Duration::from_secs(10));
            drop(held);
            assert_eq!(got.expect("the append to b waited for a").unwrap(), 1);
        });
    }

    /// Conversations that share blobs, in the store at `dir`.
    struct Shared<'a> {
        dir: &'a Path,
        log: JsonlStore,
        blobs: LocalBlobStore,
    }

    impl Shared<'_> {
        fn new(dir: &Path) -> Shared<'_> {
            Shared {
                dir,
                log: JsonlStore::new(dir),
                blobs: LocalBlobStore::new(dir),
            }
        }

        fn says(&self, id: &str, texts: &[&str]) {
            let id = ConversationId(id.into());
            let fence = self.log.acquire(&id).unwrap();
            for text in texts {
                let hold = self.blobs.hold().unwrap();
                let message = self.blobs.put(&hold, text.as_bytes()).unwrap();
                let body = Body::InputUser(types::InputBody { message });
                let draft = EventDraft { body, ..ev(1) };
                self.log.append(&id, draft, fence).unwrap();
            }
            self.log.release(&id, fence).unwrap();
        }

        fn delete(&self, id: &str) {
            self.log.delete(&ConversationId(id.into())).unwrap();
        }

        /// Whether another could `hold` them, or have them alone.
        fn free(&self) -> (bool, bool) {
            let lock = File::open(self.dir.join("blobs.lock")).unwrap();
            let hold = lock.try_lock_shared().is_ok();
            let _ = lock.unlock();
            let alone = lock.try_lock().is_ok();
            let _ = lock.unlock();
            (hold, alone)
        }

        fn is_there(&self, text: &str) -> bool {
            let blob = line_digest(text.as_bytes());
            self.blobs.get(&blob).unwrap() == Content::Present(text.into())
        }
    }

    #[test]
    fn a_deletion_and_a_put_with_its_append_wait_for_each_other() {
        let test = "jsonl::tests::a_deletion_and_a_put_with_its_append_wait_for_each_other";
        if let Some(root) = stops::root() {
            let store = Shared::new(&root);
            // Which of both the parent stops says what this child is for.
            match std::env::var("AXOLET_TEST_STOP").unwrap().as_str() {
                "after a put" => store.says("b", &["Continue."]),
                _ => store.delete("a"),
            }
            return;
        }
        for dies in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = Shared::new(dir.path());
            store.says("a", &["Continue."]);
            assert_eq!(store.free(), (true, true));
            // More than one can put at once, but none can delete.
            let puts = Child::stopped(test, dir.path(), "after a put");
            assert_eq!(store.free(), (true, false));
            match dies {
                false => puts.goes_on(),
                true => puts.dies(),
            }
            assert_eq!(store.free(), (true, true));

            let deletes = Child::stopped(test, dir.path(), "alone");
            assert_eq!(store.free(), (false, false));
            match dies {
                false => deletes.goes_on(),
                true => deletes.dies(),
            }
            assert_eq!(store.free(), (true, true));
            // One that was cut short left what it had to do.
            assert_eq!(store.log.exists(&ConversationId("a".into())).unwrap(), dies);
            assert!(store.is_there("Continue."));
        }
    }

    #[test]
    fn deletion_checks_the_lease_after_waiting_for_other_deletes() {
        let test = "jsonl::tests::deletion_checks_the_lease_after_waiting_for_other_deletes";
        let id = ConversationId("b".into());
        if let Some(root) = stops::root() {
            assert!(matches!(
                JsonlStore::new(root).delete(&id),
                Err(Error::Leased)
            ));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let writer = JsonlStore::new(dir.path());
        let child = Child::stopped(test, dir.path(), "before the deletion lease");
        let fence = writer.acquire(&id).unwrap();
        writer.append(&id, ev(1), fence).unwrap();
        child.goes_on();
        assert_eq!(ends(&writer, &id), [1; 3]);
    }

    #[test]
    fn the_last_of_two_deletes_removes_the_shared_blob() {
        use std::sync::mpsc;
        use std::time::Duration;

        let test = "jsonl::tests::the_last_of_two_deletes_removes_the_shared_blob";
        if let Some(root) = stops::root() {
            return Shared::new(&root).delete("a");
        }
        for crash in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = Shared::new(dir.path());
            store.says("a", &["shared", "keep"]);
            store.says("b", &["shared", "keep"]);
            store.says("c", &["keep"]);

            let first = Child::stopped(test, dir.path(), "before it is alone");
            let lock = File::open(dir.path().join("delete.lock")).unwrap();
            assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
            assert_eq!(store.free(), (true, true));

            let root = dir.path().to_owned();
            let (tx, rx) = mpsc::channel();
            let second = std::thread::spawn(move || {
                Shared::new(&root).delete("b");
                tx.send(()).unwrap();
            });
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            if crash {
                first.dies();
            } else {
                first.goes_on();
            }
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            second.join().unwrap();
            if crash {
                assert!(store.is_there("shared"));
                store.delete("a");
            }
            assert!(!store.is_there("shared"));
            assert!(store.is_there("keep"));
        }
    }

    #[test]
    fn a_deletion_leaves_what_was_logged_since_it_read_the_logs() {
        let test = "jsonl::tests::a_deletion_leaves_what_was_logged_since_it_read_the_logs";
        if let Some(root) = stops::root() {
            return Shared::new(&root).delete("a");
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Shared::new(dir.path());
        let texts = ["in b", "in a new one", "in place of a line", "only in a"];
        store.says("a", &texts);
        store.says("b", &["something else"]);
        // This line of an append may still be taken back.
        store.says("c", &["a line", "another"]);
        let c = segment_path(&dir.path().join("conversations/c/log"), 1);
        let line = fs::read_to_string(&c).unwrap();
        let old = line_digest(b"another").0;
        assert!(line.contains(&old));

        let deletes = Child::stopped(test, dir.path(), "before it is alone");
        store.says("b", &["in b"]);
        store.says("new", &["in a new one"]);
        let new = line_digest(b"in place of a line").0;
        fs::write(&c, line.replace(&old, &new)).unwrap();
        deletes.goes_on();
        for kept in ["in b", "in a new one", "in place of a line"] {
            assert!(store.is_there(kept), "{kept}");
        }
        assert!(!store.is_there("only in a"));
    }

    #[test]
    fn a_blob_that_is_put_again_during_a_deletion_stays() {
        let test = "jsonl::tests::a_blob_that_is_put_again_during_a_deletion_stays";
        if let Some(root) = stops::root() {
            return Shared::new(&root).delete("a");
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Shared::new(dir.path());
        store.says("a", &["Continue.", "only in a"]);
        // Nobody puts them again before the last one is removed.
        let removes = Child::stopped(test, dir.path(), "removed");
        assert!(!store.is_there("Continue.") && !store.is_there("only in a"));
        assert_eq!(store.free(), (false, false));
        removes.dies();

        store.says("a", &["Continue.", "only in a"]);
        let cut = Child::stopped(test, dir.path(), "before the blobs are synced");
        assert!(!store.is_there("Continue.") && !store.is_there("only in a"));
        // Its log is still there: it goes only once they are gone for sure.
        assert!(store.log.exists(&ConversationId("a".into())).unwrap());
        // The others do not wait for that.
        assert_eq!(store.free(), (true, true));
        store.says("b", &["Continue."]);
        cut.dies();
        assert!(store.is_there("Continue."));
        store.delete("a");
        assert!(store.is_there("Continue.") && !store.is_there("only in a"));
        assert!(!store.log.exists(&ConversationId("a".into())).unwrap());
    }
}
