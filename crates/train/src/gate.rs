//! The gate of training (docs/11, T3–T6): it measures a candidate on the
//! gate window, and says accept, reject or defer. The kernel's
//! [`gate`](kernel::gate) decides. Here is what it decides on, and the
//! record of it.
//!
//! The record is a stream of the log store of its own, `<store>/gate`. It
//! has the cases that were made for a gate window, the windows that were read,
//! what was measured of each candidate, and what was shown when a window
//! closed. It is for you. It
//! is not in the ledger, which a search may read: there is only whether
//! the candidate was accepted.

use std::collections::HashMap;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use event_log::{EventDraft, Fence, GATE, JsonlStore, LogStore};
use kernel::{
    Compared, Comparison, FamilyCases, Judged, Measured, Shown, Spent, Verdict, Window, broken,
    fixed, shown,
};
use types::{
    Body, By, CandId, Commit, ConversationId, Digest, GateCase, GateCases, GateClosed, GateClosing,
    GateHead, GateInputs, GateOpened, GateQuery, GateRun, GateRunStarted, GateShown, GateStarted,
    GateTokens, Missing, Paired, RunEnd, Seq, Timestamp,
};

use crate::{Conversations, Error, Placed, Recipe};

/// How long the gate waits for another axolet that is at it.
const WAIT: Duration = Duration::from_secs(10);

/// The record of the gate of one store.
pub struct Record {
    store: JsonlStore,
    stream: ConversationId,
}

/// Where the gate is, by its record.
#[derive(Debug, Default)]
pub struct Recorded {
    /// The conversations of every gate window that closed.
    pub(crate) shown: Vec<ConversationId>,
    /// The newest conversation that training could read, and when it began.
    pub(crate) read: Option<(Timestamp, ConversationId)>,
    /// The gate window that it reads.
    pub(crate) open: Option<Open>,
    /// What was tried of each conversation that was held back.
    cases: HashMap<ConversationId, GateCases>,
    /// A window that is closed, and whose line is not there yet.
    unsaid: Option<(Open, GateClosing)>,
}

#[derive(Debug)]
pub(crate) struct Open {
    pub(crate) window: GateOpened,
    spent: Spent,
    /// The comparison that has no answer yet.
    under: Option<Under>,
}

/// A comparison that began: of which candidate, and its runs in order, each
/// with what it showed if it ended.
#[derive(Debug)]
struct Under {
    cand: CandId,
    of: GateStarted,
    runs: Vec<(ConversationId, Option<GateRun>)>,
}

impl Under {
    /// The answer to one that does not go on.
    fn given_up(self, why: Missing) -> (CandId, GateQuery) {
        let query = GateQuery {
            commit: self.of.commit,
            main: self.of.main,
            fixed: vec![],
            broken: vec![],
            tokens: None,
            incomplete: Some(why),
            line: self.of.line,
            accepted: false,
        };
        (self.cand, query)
    }
}

impl Recorded {
    /// The cases that were made from this conversation when it was held back.
    pub(crate) fn cases(&self, id: &ConversationId) -> &[GateCase] {
        self.cases.get(id).map_or(&[], |tried| &tried.cases)
    }

    /// Whether the conversation was tried, however it was then.
    pub fn was_tried(&self, id: &ConversationId) -> bool {
        self.cases.contains_key(id)
    }

    /// What was tried of the conversation up to `head`, and with this. `None`
    /// if it is to be tried.
    pub fn tried(&self, id: &ConversationId, head: Seq, with: &Digest) -> Option<&GateCases> {
        let tried = self.cases.get(id)?;
        (tried.head == head && tried.with == *with).then_some(tried)
    }
}

impl Open {
    fn new(window: GateOpened) -> Open {
        Open {
            window,
            spent: Spent::default(),
            under: None,
        }
    }

    fn closed(&self, reason: GateClosing) -> GateClosed {
        let all = self.window.conversations.iter();
        let shown = all.map(|c| c.conversation.clone());
        GateClosed {
            reason,
            shown: shown.collect(),
        }
    }
}

impl Record {
    /// The record of the store at `root`.
    pub fn open(root: &std::path::Path) -> Record {
        Record {
            store: JsonlStore::gate(root),
            stream: ConversationId(GATE.into()),
        }
    }

    /// Where the gate is now, with `recipe`, which the commit `at` wrote.
    /// A window that spent its cap or its queries, or that was opened with
    /// another recipe, is closed, whether its line is there or not.
    pub fn now(&self, recipe: &Recipe, at: &Commit) -> Result<Recorded, Error> {
        let mut now = Recorded::default();
        for event in self.store.read(&self.stream, 1, u32::MAX)? {
            match event.body {
                Body::GateCases(c) => {
                    now.cases.insert(c.conversation.clone(), c);
                }
                Body::GateOpened(window) => now.open = Some(Open::new(window)),
                Body::GateStarted(of) => {
                    if let (Some(open), Some(cand)) = (&mut now.open, event.cand) {
                        let runs = Vec::new();
                        open.under = Some(Under { cand, of, runs });
                    }
                }
                Body::GateRunStarted(run) => {
                    if let Some(under) = now.open.as_mut().and_then(|o| o.under.as_mut()) {
                        under.runs.push((run.run, None));
                    }
                }
                Body::GateRun(run) => {
                    let under = now.open.as_mut().and_then(|o| o.under.as_mut());
                    let last = under.and_then(|under| under.runs.last_mut());
                    if let Some(last) = last.filter(|last| last.0 == run.run) {
                        last.1 = Some(run);
                    }
                }
                Body::GateQuery(q) => {
                    if let Some(open) = &mut now.open {
                        open.under = None;
                        open.spent.queries += 1;
                        open.spent.accepts += u32::from(q.accepted);
                    }
                }
                Body::GateClosed(c) => {
                    now.shown.extend(c.shown);
                    now.open = None;
                }
                Body::GateShown(s) => {
                    // `shows` writes only what is newer than the last.
                    now.read = Some((s.began, s.conversation));
                }
                _ => {}
            }
        }
        let reason = now.open.as_ref().and_then(|open| {
            if open.window.recipe != *at {
                return Some(GateClosing::Recipe);
            }
            spent(recipe, open.spent)
        });
        if let Some(reason) = reason
            && let Some(open) = now.open.take()
        {
            now.shown.extend(open.closed(reason).shown);
            now.unsaid = Some((open, reason));
        }
        Ok(now)
    }

    /// Takes the record: until what it returns is dropped, no other axolet
    /// is at the gate, so none spends what this one counts on. Whoever
    /// judges a candidate keeps it until the ledger has the answer: the
    /// next axolet then finds the candidate where this one brought it.
    pub fn hold(&self) -> Result<Held<'_>, Error> {
        match lease(&self.store, &self.stream, WAIT) {
            Ok(fence) => Ok(Held {
                record: self,
                fence,
            }),
            Err(event_log::Error::Leased) => Err(Error::Busy),
            Err(e) => Err(e.into()),
        }
    }
}

/// Takes the lease on `stream`, and waits up to `wait` for one who has it.
pub(crate) fn lease(
    store: &JsonlStore,
    stream: &ConversationId,
    wait: Duration,
) -> event_log::Result<Fence> {
    let start = Instant::now();
    loop {
        match store.acquire(stream) {
            Err(event_log::Error::Leased) if start.elapsed() < wait => {
                sleep(Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

/// The time now, for an event.
pub(crate) fn now() -> Timestamp {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    Timestamp::from_ms(now.map_or(0, |d| d.as_millis() as u64))
}

/// Why a window that spent this is closed, if it is.
fn spent(recipe: &Recipe, spent: Spent) -> Option<GateClosing> {
    match recipe.gate.budget() {
        budget if budget.left(spent) => None,
        budget if spent.accepts >= budget.cap => Some(GateClosing::Cap),
        _ => Some(GateClosing::Queries),
    }
}

/// What a run showed of its version.
fn showed(ran: &GateRun) -> Result<Shown, Missing> {
    shown(
        ran.end,
        ran.outage,
        ran.passed,
        ran.tokens,
        ran.uncounted == Some(false),
    )
}

/// An error of the conversations, without the name of one.
fn unread(e: Error) -> Error {
    match e {
        Error::Store(_) => Error::Unread,
        e => e,
    }
}

/// The record, held to be at the gate.
pub struct Held<'a> {
    record: &'a Record,
    fence: Fence,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let _ = self.record.store.release(&self.record.stream, self.fence);
    }
}

impl Held<'_> {
    /// What the gate said of this candidate already, as it is and on this
    /// `main`: that it lands, or that it doesn't, if that was the answer to this
    /// submit and nobody heard of it. Also why it was not compared, if so.
    fn said(&self, cand: &Asked) -> Result<Option<(Judged, Option<Missing>)>, Error> {
        let Record { store, stream } = self.record;
        let events = store.read(stream, 1, u32::MAX)?;
        let of = |event: &types::Event| match &event.body {
            Body::GateQuery(q)
                if event.cand.as_ref() == Some(cand.id)
                    && (&q.commit, &q.main) == (cand.commit, cand.main)
                    && (q.accepted || q.line == Some(cand.line)) =>
            {
                Some((q.accepted, q.incomplete))
            }
            _ => None,
        };
        let said = events.iter().rev().find_map(of);
        Ok(said.map(|(accepted, incomplete)| match accepted {
            true => (cand.judged(Verdict::Accept), None),
            false => (cand.judged(Verdict::Reject), incomplete),
        }))
    }

    /// Writes that training reads all up to `newest`. It is on disk before a
    /// plugin sees any of it, so none of it is held back again.
    pub fn shows(&self, newest: &Placed) -> Result<(), Error> {
        let place = (newest.began, newest.id.clone());
        if self.shown()?.is_some_and(|last| last >= place) {
            return Ok(());
        }
        let shown = GateShown {
            began: newest.began,
            conversation: newest.id.clone(),
        };
        self.write(None, Body::GateShown(shown))
    }

    /// The newest conversation that training could read, and when it began.
    pub(crate) fn shown(&self) -> Result<Option<(Timestamp, ConversationId)>, Error> {
        let Record { store, stream } = self.record;
        let shown = |event: types::Event| match event.body {
            Body::GateShown(s) => Some((s.began, s.conversation)),
            _ => None,
        };
        let events = store.read(stream, 1, u32::MAX)?;
        Ok(events.into_iter().filter_map(shown).max())
    }

    /// Writes what was tried of one conversation, before the next is.
    pub fn tried(&self, cases: GateCases) -> Result<(), Error> {
        self.write(None, Body::GateCases(cases))
    }

    fn write(&self, cand: Option<&CandId>, body: Body) -> Result<(), Error> {
        let draft = EventDraft {
            ts: now(),
            call: None,
            cand: cand.cloned(),
            by: By::Kernel,
            body,
        };
        let Record { store, stream } = self.record;
        store.append(stream, draft, self.fence)?;
        Ok(())
    }
}

/// The gate of training of one store, as the recipe on `main` sets it.
pub struct Gate<'a> {
    pub record: &'a Held<'a>,
    /// The conversations, and which there are.
    pub log: &'a dyn LogStore,
    pub ids: &'a [ConversationId],
    pub recipe: &'a Recipe,
    /// The last commit that changed the recipe.
    pub at: &'a Commit,
    /// When the recipe changed since it was written: each closed a gate
    /// window.
    pub closed: &'a [Timestamp],
}

/// Measures the candidate once on a conversation, up to an event of it.
/// `None` is for one that is not scored.
pub type Measure<'a> = &'a dyn Fn(&ConversationId, Seq) -> Result<Option<Measured>, Error>;

/// What carries out the fresh runs of a comparison.
pub trait Fresh {
    type Error: From<Error>;

    /// Says that it begins, or that it goes on after `done` of its `runs`.
    fn begins(&mut self, runs: u64, done: u64);

    /// The name of the next run, which no other has.
    fn name(&mut self) -> ConversationId;

    /// Carries out the run `id`, which may take `left` tokens.
    fn run(&mut self, of: Paired, id: &ConversationId, left: u64) -> Result<GateRun, Self::Error>;

    /// Whether the agent began in the run `id`, which did not end.
    fn began(&self, id: &ConversationId) -> Result<bool, Self::Error>;

    /// Says what came of it. It is on disk.
    fn ended(&mut self, query: &GateQuery);
}

/// A candidate at the gate: its last commit, and the last of `main`.
pub struct Asked<'a> {
    pub id: &'a CandId,
    pub commit: &'a Commit,
    pub main: &'a Commit,
    /// The line of the ledger that brought it to the gate. A rejection of
    /// another one was heard: the candidate was submitted again since.
    pub line: Seq,
}

impl Asked<'_> {
    pub fn judged(&self, verdict: Verdict) -> Judged {
        Judged {
            verdict,
            commit: self.commit.clone(),
            main: self.main.clone(),
        }
    }

    /// Whether the comparison is of this candidate, as it is and on this
    /// `main`.
    fn is(&self, under: &Under) -> bool {
        (&under.cand, &under.of.commit, &under.of.main) == (self.id, self.commit, self.main)
    }
}

impl Gate<'_> {
    /// Whether `cand` lands. Each conversation of the window is measured
    /// as often as the recipe says, and all of that is one query: the
    /// answer is one bit.
    ///
    /// One that was accepted and did not land, since axolet was stopped or
    /// git refused, is accepted still while neither it nor `main` changed.
    /// That accept is spent already: nothing is measured and nothing is
    /// written, also if the window is closed by now. So it is with one that was
    /// rejected if axolet was stopped before the ledger had that. Else one
    /// that was rejected is measured again, as another query.
    ///
    /// The window is read only if it is full: the recipe's size is what
    /// the bound of docs/11, 11.9, is worked out with. Until then a
    /// candidate is deferred, and nothing is measured or spent.
    ///
    /// The caller has checked, with the record held, that `cand` is still
    /// where it left it and that `cand.main` is still the commit of `main`.
    pub fn judge(&self, cand: Asked, measure: Measure) -> Result<Judged, Error> {
        if let Some((judged, _)) = self.record.said(&cand)? {
            return Ok(judged);
        }
        let mut now = self.now()?;
        let open = match now.open.take() {
            Some(open) => open,
            None => {
                let all = Conversations::read(self.log, self.ids, self.recipe);
                let placed = all.map_err(unread)?;
                let placed = placed.placed(self.recipe, self.closed, &now);
                match self.open(&placed, &now, None)? {
                    Some(window) => Open::new(window),
                    None => return Ok(cand.judged(Verdict::Defer)),
                }
            }
        };

        let (mut fixes, mut breaks) = (Vec::new(), Vec::new());
        let heads = &open.window.conversations;
        for (conversation, head) in heads.iter().map(|h| (&h.conversation, &h.head)) {
            // One that is not scored is neither.
            let Some(measured) = self.replayed(conversation, *head, measure)? else {
                continue;
            };
            if fixed(&measured) {
                fixes.push(conversation.clone());
            }
            if broken(&measured) {
                breaks.push(conversation.clone());
            }
        }
        let rule = self.recipe.gate.rule();
        let holds = rule.holds(fixes.len() as u32, breaks.len() as u32);
        let verdict = self.verdict(&open, holds);
        let query = GateQuery {
            commit: cand.commit.clone(),
            main: cand.main.clone(),
            fixed: fixes,
            broken: breaks,
            tokens: None,
            incomplete: None,
            line: Some(cand.line),
            accepted: verdict == Verdict::Accept,
        };
        self.answer(open, cand.id, query)?;
        Ok(cand.judged(verdict))
    }

    /// What the replay of a conversation gives each time. `None` if it is not
    /// scored.
    fn replayed(
        &self,
        c: &ConversationId,
        head: Seq,
        measure: Measure,
    ) -> Result<Option<Vec<Measured>>, Error> {
        let again = 0..self.recipe.gate.reproduce.get();
        let measured = again.map(|_| measure(c, head).map_err(unread));
        measured.collect()
    }

    fn verdict(&self, open: &Open, holds: bool) -> Verdict {
        // What is frozen did not come here: the mechanical gate refused it.
        kernel::gate(false, open.spent, self.recipe.gate.budget(), holds)
    }

    /// Writes the answer to a query of `open`, and that the window is closed if
    /// it was the last. It is on disk before anyone gets the bit.
    fn answer(&self, mut open: Open, cand: &CandId, query: GateQuery) -> Result<(), Error> {
        open.spent.queries += 1;
        open.spent.accepts += u32::from(query.accepted);
        self.record.write(Some(cand), Body::GateQuery(query))?;
        if let Some(reason) = spent(self.recipe, open.spent) {
            let closed = open.closed(reason);
            self.record.write(None, Body::GateClosed(closed))?;
        }
        Ok(())
    }

    /// Before the window is looked at for `cand`: its answer, if there is one
    /// already, as [`judge`](Self::judge) has it, and why it was not compared,
    /// if so. A comparison that is
    /// under way of another candidate, or on another `main`, does not go on.
    pub fn asked(&self, cand: &Asked) -> Result<Option<(Judged, Option<Missing>)>, Error> {
        if let Some(said) = self.record.said(cand)? {
            return Ok(Some(said));
        }
        if let Some(mut open) = self.now()?.open
            && let Some(under) = open.under.take_if(|under| !cand.is(under))
        {
            let (cand, query) = under.given_up(Missing::Stopped);
            self.answer(open, &cand, query)?;
        }
        Ok(None)
    }

    /// Whether `cand` lands, by fresh runs of the cases of the window, which is
    /// open, and by the replay if the recipe has that too. The query is spent
    /// before the first run.
    ///
    /// Each run is on disk before the next. So a comparison that was stopped
    /// goes on where it was, except that a run which was under way is not done
    /// again: with that one it is not complete, unless its agent had not begun.
    ///
    /// The caller has asked [`asked`](Self::asked) first, with the record held
    /// from then on.
    pub fn compare<F: Fresh>(
        &self,
        cand: Asked,
        measure: Measure,
        fresh: &mut F,
    ) -> Result<Judged, F::Error> {
        // It was open a moment ago. If not, it opens again for the next submit.
        let Some(mut open) = self.now()?.open else {
            return Ok(cand.judged(Verdict::Defer));
        };
        let gate = &self.recipe.gate;
        let family = |head: &GateHead| {
            let replayed = match gate.evidence.replay {
                true => self.replayed(&head.conversation, head.head, measure)?,
                false => None,
            };
            Ok(FamilyCases {
                fresh: head.cases.len(),
                replayed: replayed.unwrap_or_default(),
            })
        };
        let families = open.window.conversations.iter().map(family);
        let families = families.collect::<Result<Vec<_>, Error>>()?;
        let cases = families.iter().map(|f| f.fresh).sum::<usize>();
        let runs = cases as u64 * 2 * u64::from(gate.reproduce.get());
        let comparison = Comparison::new(families, gate.reproduce, gate.max_tokens.get());
        // A window opens with a case, and with no more than fit.
        let mut comparison =
            comparison.map_err(|e| Error::Recipe(format!("nothing can be compared: {e:?}")))?;

        let under = open.under.take();
        for (id, ran) in under.iter().flat_map(|under| &under.runs) {
            comparison.ran(match ran {
                Some(ran) => showed(ran),
                None if fresh.began(id)? => Err(Missing::Stopped),
                None => Err(Missing::Setup),
            });
        }
        let done = under.iter().flat_map(|under| &under.runs);
        let done = done
            .filter_map(|run| run.1.as_ref())
            .filter(|run| run.end != RunEnd::SetupFailed);
        let done = done.count() as u64;
        fresh.begins(runs, done);
        if under.is_none() {
            let started = GateStarted {
                commit: cand.commit.clone(),
                main: cand.main.clone(),
                runs,
                line: Some(cand.line),
            };
            self.record
                .write(Some(cand.id), Body::GateStarted(started))?;
        }
        while let Some((of, left)) = comparison.next() {
            let run = fresh.name();
            let started = GateRunStarted {
                of,
                run: run.clone(),
            };
            self.record
                .write(Some(cand.id), Body::GateRunStarted(started))?;
            let ran = fresh.run(of, &run, left)?;
            comparison.ran(showed(&ran));
            self.record.write(Some(cand.id), Body::GateRun(ran))?;
        }

        let compared = comparison.compared();
        let holds = compared.holds(gate.rule(), self.recipe.objective.cost_cap);
        let verdict = self.verdict(&open, holds);
        let named = |all: Vec<usize>| {
            let of = |i: usize| open.window.conversations[i].conversation.clone();
            all.into_iter().map(of).collect()
        };
        let (fixed, broken, tokens, incomplete) = match compared {
            Compared::Complete {
                fixed,
                broken,
                tokens: [main, candidate],
            } => {
                let tokens = GateTokens { main, candidate };
                (named(fixed), named(broken), Some(tokens), None)
            }
            Compared::Incomplete(why) => (vec![], vec![], None, Some(why)),
        };
        let query = GateQuery {
            commit: cand.commit.clone(),
            main: cand.main.clone(),
            fixed,
            broken,
            tokens,
            incomplete,
            line: Some(cand.line),
            accepted: verdict == Verdict::Accept,
        };
        self.answer(open, cand.id, query.clone())?;
        fresh.ended(&query);
        Ok(cand.judged(verdict))
    }

    /// Closes `open`. A comparison that was under way is not complete.
    fn close(&self, mut open: Open, reason: GateClosing) -> Result<(), Error> {
        if let Some(under) = open.under.take() {
            let (cand, query) = under.given_up(Missing::Changed);
            self.record.write(Some(&cand), Body::GateQuery(query))?;
        }
        self.record
            .write(None, Body::GateClosed(open.closed(reason)))
    }

    /// Where the gate is now. A window that is closed has its line then.
    pub fn now(&self) -> Result<Recorded, Error> {
        let mut now = self.record.record.now(self.recipe, self.at)?;
        if let Some((open, reason)) = now.unsaid.take() {
            self.close(open, reason)?;
        }
        Ok(now)
    }

    /// The window that is open, if it was opened with `inputs` and `still` says
    /// of what it holds that it can be measured as it was. Else it is closed,
    /// and what it held is shown. An error leaves it as it is.
    pub fn window<T, E: From<Error>>(
        &self,
        inputs: &GateInputs,
        still: impl FnOnce(&[GateHead]) -> Result<Option<T>, E>,
    ) -> Result<Option<T>, E> {
        let Some(open) = self.now()?.open else {
            return Ok(None);
        };
        if open.window.inputs.as_ref() == Some(inputs)
            && let Some(still) = still(&open.window.conversations)?
        {
            return Ok(Some(still));
        }
        self.close(open, GateClosing::Changed)?;
        Ok(None)
    }

    /// Opens the gate window of `placed`, if it is full: where the gate is
    /// `now`, with none open. Each conversation is read up to where it is now,
    /// or up to where its cases were made from. With fresh runs it needs a case.
    /// It is an error if one decision on it takes more runs than the recipe
    /// allows.
    pub fn open(
        &self,
        placed: &[Placed],
        now: &Recorded,
        inputs: Option<GateInputs>,
    ) -> Result<Option<GateOpened>, Error> {
        let gate: Vec<_> = placed.iter().filter(|p| p.window == Window::Gate).collect();
        let count = gate.iter().filter(|p| p.counts).count();
        if count < self.recipe.windows.gate.get() as usize {
            return Ok(None);
        }
        let fresh = self.recipe.gate.evidence.fresh;
        let head = |p: &Placed| {
            let tried = now.cases.get(&p.id).filter(|_| fresh);
            Ok(GateHead {
                head: match tried {
                    Some(tried) => tried.head,
                    None => self.log.head(&p.id).map_err(|_| Error::Unread)?,
                },
                conversation: p.id.clone(),
                cases: tried.map_or_else(Vec::new, |tried| tried.cases.clone()),
            })
        };
        let window = GateOpened {
            recipe: self.at.clone(),
            conversations: gate.into_iter().map(head).collect::<Result<_, Error>>()?,
            inputs,
        };
        let cases = window.conversations.iter().map(|c| c.cases.len()).sum();
        if fresh && cases == 0 {
            return Ok(None);
        }
        self.recipe.gate.fits(cases)?;
        self.record.write(None, Body::GateOpened(window.clone()))?;
        Ok(Some(window))
    }
}
