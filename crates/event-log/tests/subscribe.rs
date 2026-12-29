//! Subscriptions on the JSONL store, with real threads: readers that keep up,
//! fall behind, stall, reconnect or join late all get every event once, in
//! order, exactly as stored.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use event_log::{EventDraft, JsonlStore, Log, LogStore, Subscription, SubscriptionItem};
use tempfile::TempDir;
use types::{Body, By, ConversationId, ConversationState, Event, Seq};

const EVENTS: u32 = 120;
const BUFFER: usize = 8;

fn conv() -> ConversationId {
    ConversationId("conv_01JE7Q".into())
}

fn draft(step: u32) -> EventDraft {
    EventDraft {
        ts: "2026-12-03T10:15:02.123Z".parse().unwrap(),
        call: None,
        cand: None,
        by: By::Kernel,
        body: Body::ConversationState(ConversationState::Running { step }),
    }
}

/// Run a future on this thread, parking it until the future is woken.
fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        thread::park();
    }
}

/// What a reader got: its events and the seqs its lag markers named.
#[derive(Default)]
struct Got {
    events: Vec<Event>,
    lagged: Vec<Seq>,
}

impl Got {
    /// Read until `last` arrives, calling `between` after each event.
    fn until(&mut self, sub: &mut Subscription, last: Seq, mut between: impl FnMut(&Self)) {
        while self.events.last().is_none_or(|e| e.seq < last) {
            match block_on(sub.next()) {
                Some(Ok(SubscriptionItem::Event(e))) => {
                    self.events.push(e);
                    between(self);
                }
                Some(Ok(SubscriptionItem::Lagged { resume_from })) => {
                    assert_eq!(resume_from, sub.resume_from());
                    self.lagged.push(resume_from);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}

#[test]
fn every_reader_gets_every_event_once_in_order() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(JsonlStore::new(dir.path()).with_segment_bytes(4096));
    let log = Log::new(store as Arc<dyn LogStore + Send + Sync>).with_buffer(BUFFER);
    let fence = log.acquire(&conv()).unwrap();
    let last = Seq::from(EVENTS);

    // Readers that are live before the first append.
    let mut fast = log.subscribe(&conv(), 1).unwrap();
    let mut slow = log.subscribe(&conv(), 1).unwrap();
    let mut stalled = log.subscribe(&conv(), 1).unwrap();
    for sub in [&mut fast, &mut slow, &mut stalled] {
        assert!(
            sub.poll_next(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }

    let (fast, slow, reconnecting, late, mut stalled) = thread::scope(|s| {
        let fast = s.spawn(move || {
            let mut got = Got::default();
            got.until(&mut fast, last, |_| {});
            got
        });
        let slow = s.spawn(move || {
            let mut got = Got::default();
            got.until(&mut slow, last, |_| thread::sleep(Duration::from_millis(5)));
            got
        });
        let reconnecting = s.spawn(|| {
            let mut got = Got::default();
            let mut sub = log.subscribe(&conv(), 1).unwrap();
            while got.events.last().is_none_or(|e| e.seq < last) {
                let upto = (sub.resume_from() + 6).min(last);
                got.until(&mut sub, upto, |_| {});
                // Disconnect, then resume from the last seq seen plus one.
                let from = got.events.last().map_or(1, |e| e.seq + 1);
                assert_eq!(from, sub.resume_from());
                drop(sub);
                sub = log.subscribe(&conv(), from).unwrap();
            }
            got
        });
        let writer = s.spawn(|| {
            for step in 0..EVENTS {
                log.append(&conv(), draft(step), fence).unwrap();
            }
        });
        // Joins halfway, from the start: storage first, then live.
        let late = s.spawn(|| {
            while log.head(&conv()).unwrap() < last / 2 {
                thread::sleep(Duration::from_millis(1));
            }
            let mut got = Got::default();
            got.until(&mut log.subscribe(&conv(), 1).unwrap(), last, |_| {});
            got
        });
        // The stalled reader never reads while the writer runs, and the
        // writer finishes anyway.
        writer.join().unwrap();
        (
            fast.join().unwrap(),
            slow.join().unwrap(),
            reconnecting.join().unwrap(),
            late.join().unwrap(),
            stalled,
        )
    });
    let mut stalled_got = Got::default();
    stalled_got.until(&mut stalled, last, |_| {});

    let stored = log.read(&conv(), 1, EVENTS).unwrap();
    assert_eq!(stored.len(), EVENTS as usize);
    for (name, got) in [
        ("fast", &fast),
        ("slow", &slow),
        ("reconnecting", &reconnecting),
        ("late", &late),
        ("stalled", &stalled_got),
    ] {
        assert!(got.events == stored, "{name} reader did not get the log");
    }
    // It fell more than the buffer behind at once, and caught up from storage.
    assert_eq!(stalled_got.lagged, [1]);
}

#[test]
fn a_subscription_ends_after_the_log_is_dropped() {
    let dir = TempDir::new().unwrap();
    let log = Log::new(Arc::new(JsonlStore::new(dir.path())));
    let fence = log.acquire(&conv()).unwrap();
    log.append(&conv(), draft(0), fence).unwrap();
    let mut sub = log.subscribe(&conv(), 1).unwrap();
    drop(log);
    assert!(matches!(block_on(sub.next()), Some(Ok(SubscriptionItem::Event(e))) if e.seq == 1));
    assert!(block_on(sub.next()).is_none());
}

#[test]
fn a_refused_append_is_not_published() {
    let dir = TempDir::new().unwrap();
    let log = Log::new(Arc::new(JsonlStore::new(dir.path())));
    let old = log.acquire(&conv()).unwrap();
    log.release(&conv(), old).unwrap();
    let fence = log.acquire(&conv()).unwrap();
    let mut sub = log.subscribe(&conv(), 1).unwrap();
    assert!(log.append(&conv(), draft(0), old).is_err());
    assert!(
        sub.poll_next(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let event = log.append(&conv(), draft(1), fence).unwrap();
    assert_eq!(
        block_on(sub.next()).unwrap().unwrap(),
        SubscriptionItem::Event(event)
    );
}

#[test]
fn a_reader_catches_up_across_external_and_local_writers() {
    let dir = TempDir::new().unwrap();
    let local = Log::new(Arc::new(JsonlStore::new(dir.path())));
    let other = Log::new(Arc::new(JsonlStore::new(dir.path())));
    let mut reader = local.subscribe(&conv(), 1).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    assert!(reader.poll_next(&mut cx).is_pending());

    let first = other.acquire(&conv()).unwrap();
    let a = other.append(&conv(), draft(1), first).unwrap();
    other.release(&conv(), first).unwrap();
    // A new subscription sees the external write even with a live topic.
    let mut joined = local.subscribe(&conv(), 1).unwrap();
    assert_eq!(
        joined.poll_next(&mut cx).map(|r| r.unwrap().unwrap()),
        Poll::Ready(SubscriptionItem::Event(a.clone()))
    );

    // A local publication races the timer. Both readers get each seq once.
    let second = local.acquire(&conv()).unwrap();
    let b = local.append(&conv(), draft(2), second).unwrap();
    local.release(&conv(), second).unwrap();
    assert_eq!(
        block_on(reader.next()).unwrap().unwrap(),
        SubscriptionItem::Event(a)
    );
    for sub in [&mut reader, &mut joined] {
        assert_eq!(
            block_on(sub.next()).unwrap().unwrap(),
            SubscriptionItem::Event(b.clone())
        );
        assert_eq!(sub.resume_from(), 3);
        assert!(sub.poll_next(&mut cx).is_pending());
    }
}

#[test]
fn an_external_append_wakes_the_reader_and_dropped_readers_release_their_wakers() {
    use std::sync::mpsc;

    struct Signal(mpsc::Sender<()>);
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.0.send(()).unwrap();
        }
    }

    let dir = TempDir::new().unwrap();
    let local = Log::new(Arc::new(JsonlStore::new(dir.path())));
    let other = Log::new(Arc::new(JsonlStore::new(dir.path())));
    let (tx, rx) = mpsc::channel();
    let signal = Arc::new(Signal(tx));
    let waker = Waker::from(signal.clone());
    let mut cx = Context::from_waker(&waker);
    let mut reader = local.subscribe(&conv(), 1).unwrap();
    assert!(reader.poll_next(&mut cx).is_pending());
    let fence = other.acquire(&conv()).unwrap();
    let event = other.append(&conv(), draft(1), fence).unwrap();
    other.release(&conv(), fence).unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        reader.poll_next(&mut cx).map(|r| r.unwrap().unwrap()),
        Poll::Ready(SubscriptionItem::Event(event))
    );
    drop(reader);

    for _ in 0..100 {
        let mut sub = local.subscribe(&conv(), 2).unwrap();
        assert!(sub.poll_next(&mut cx).is_pending());
    }
    // The timer thread may still be processing cancellations.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&signal) > 2 && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(Arc::strong_count(&signal), 2);
}
