//! The log of a store that looks, before each append, whether the loop keeps
//! deletions out of the blobs: as one that comes between a put and its append.

use std::collections::{HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::{Arc, Mutex};

use event_log::{EventDraft, Fence, JsonlStore, LogStore, Result};
use serde_json::Value;
use types::{Body, ConversationId, ConversationState, Event, Seq};

/// Whether a deletion would have to wait now.
pub fn held(root: &Path) -> bool {
    let mut open = File::options();
    let open = open.create(true).truncate(false).write(true);
    let lock = open.open(root.join("blobs.lock")).unwrap();
    match lock.try_lock() {
        Ok(()) => {
            lock.unlock().unwrap();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => panic!("{e}"),
    }
}

pub struct Held {
    log: Arc<JsonlStore>,
    /// The blobs that each log names.
    seen: Mutex<HashSet<(ConversationId, String)>>,
    /// The step that each is at.
    steps: Mutex<HashMap<ConversationId, u32>>,
}

impl Held {
    pub fn new(log: Arc<JsonlStore>) -> Held {
        Held {
            log,
            seen: Mutex::default(),
            steps: Mutex::default(),
        }
    }
}

fn blobs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| blobs(v, out)),
        Value::Object(map) => match map.get("blob") {
            Some(Value::String(blob)) => out.push(blob.clone()),
            _ => map.values().for_each(|v| blobs(v, out)),
        },
        _ => {}
    }
}

impl LogStore for Held {
    fn acquire(&self, conversation: &ConversationId) -> Result<Fence> {
        let fence = self.log.acquire(conversation)?;
        // What was named before this loop had it.
        for event in self.log.read(conversation, 1, u32::MAX)? {
            let mut named = Vec::new();
            blobs(&serde_json::to_value(&event).unwrap()["body"], &mut named);
            let named = named.into_iter().map(|blob| (conversation.clone(), blob));
            self.seen.lock().unwrap().extend(named);
        }
        Ok(fence)
    }

    fn release(&self, conversation: &ConversationId, fence: Fence) -> Result<()> {
        self.log.release(conversation, fence)
    }

    fn append(&self, conversation: &ConversationId, ev: EventDraft, fence: Fence) -> Result<Event> {
        let held = held(self.log.root());
        let ev = self.log.append(conversation, ev, fence)?;
        let mut named = Vec::new();
        blobs(&serde_json::to_value(&ev).unwrap()["body"], &mut named);
        for blob in named {
            let new = self
                .seen
                .lock()
                .unwrap()
                .insert((conversation.clone(), blob));
            assert!(held || !new, "a deletion can take a blob of {:?}", ev.body);
        }
        // It is about to wait for you, a policy has just run, or a new step
        // starts, with files to read and plugins to run.
        let waits = match &ev.body {
            Body::ConversationState(ConversationState::Running { step }) => {
                let at = conversation.clone();
                self.steps.lock().unwrap().insert(at, *step) != Some(*step)
            }
            Body::ConversationState(ConversationState::AwaitingAnswer) | Body::CallVote(_) => true,
            _ => false,
        };
        assert!(!held || !waits, "a deletion waits at {:?}", ev.body);
        Ok(ev)
    }

    fn read(&self, conversation: &ConversationId, start: Seq, limit: u32) -> Result<Vec<Event>> {
        self.log.read(conversation, start, limit)
    }

    fn head(&self, conversation: &ConversationId) -> Result<Seq> {
        self.log.head(conversation)
    }
}
