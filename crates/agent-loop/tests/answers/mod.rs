//! Send scripted answers only after their exact Asking event is visible.

use std::path::Path;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use agent_loop::{Inbox, InboxItem, UserAnswer};
use event_log::{JsonlStore, LogStore};
use types::{Body, CallId, CallState};

pub fn respond(
    root: &Path,
    inbox: &Inbox,
    script: impl IntoIterator<Item = (CallId, UserAnswer)>,
) -> JoinHandle<()> {
    let store = JsonlStore::new(root);
    let inbox = inbox.clone();
    let script: Vec<_> = script.into_iter().collect();
    thread::spawn(move || {
        let mut next = 1;
        for (id, answer) in script {
            let deadline = Instant::now() + Duration::from_secs(20);
            let seq = loop {
                let events = store.read(&super::conv(), next, 256).unwrap();
                if let Some(e) = events.iter().find(|e| {
                    e.call.as_ref() == Some(&id)
                        && matches!(&e.body, Body::CallState(s) if s.state == CallState::Asking)
                }) {
                    break e.seq;
                }
                if let Some(e) = events.last() {
                    next = e.seq + 1;
                }
                assert!(Instant::now() < deadline, "no ask for {id:?}");
                thread::sleep(Duration::from_millis(5));
            };
            next = seq + 1;
            // Race a second client answering the same prompt. A stale
            // refusal must never apply to the next declaration.
            let edit = matches!(answer, UserAnswer::Edit(_));
            inbox.send(InboxItem::Answer(id.clone(), seq, answer));
            if edit {
                inbox.send(InboxItem::Answer(id, seq, UserAnswer::Deny));
            }
        }
    })
}
