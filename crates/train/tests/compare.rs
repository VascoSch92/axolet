//! A decision of the gate by fresh runs, which are made up here: what is on
//! record at each moment, and what a comparison that was stopped does next.

use std::cell::Cell;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;

use event_log::{EventDraft, GATE, JsonlStore, LogStore};
use kernel::{CostCap, Measured, Verdict};
use serde_json::json;
use train::{Asked, Error, Evidence, FreshRuns, NetGain, Recipe, Record};
use types::{
    Body, By, CandId, Commit, ConversationId, Digest, GateCase, GateHead, GateOpened, GateQuery,
    GateRun, Paired, RunEnd, Seq, Side, Timestamp,
};

use Verdict::{Accept, Defer, Reject};

const RECIPE: &str = r#"
[objective]
outcomes = ["denied_refused"]
[windows]
dev = 1
gate = 2
test = 1
[gate]
rule = "net_gain >= 1"
regressions = 0
reproduce = 2
cap = 1
queries = 3
"#;

fn recipe() -> Recipe {
    let mut recipe = Recipe::parse(RECIPE).unwrap();
    recipe.gate.evidence = Evidence {
        replay: false,
        fresh: true,
    };
    recipe
}

fn commit(n: u8) -> Commit {
    Commit(format!("{n:040}"))
}

fn id(name: impl Into<String>) -> ConversationId {
    ConversationId(name.into())
}

/// Appends to the gate's record of the store at `root`.
fn write(root: &Path, cand: Option<CandId>, body: Body) {
    let gate = JsonlStore::gate(root);
    let draft = EventDraft {
        ts: Timestamp::from_ms(1),
        call: None,
        cand,
        by: By::Kernel,
        body,
    };
    let fence = gate.acquire(&id(GATE)).unwrap();
    gate.append(&id(GATE), draft, fence).unwrap();
    gate.release(&id(GATE), fence).unwrap();
}

fn events(root: &Path) -> Vec<types::Event> {
    let gate = JsonlStore::gate(root);
    gate.read(&id(GATE), 1, u32::MAX).unwrap()
}

/// The record, a few words for each line.
fn record(root: &Path) -> Vec<String> {
    let line = |e: types::Event| match e.body {
        Body::GateOpened(_) => "opened".into(),
        Body::GateStarted(s) => format!("started {}", s.runs),
        Body::GateRunStarted(s) => format!("begins {} {} {:?}", s.of.case, s.of.repeat, s.of.side),
        Body::GateRun(r) => format!("ran {:?} {}", r.end, r.tokens),
        Body::GateQuery(q) => said(&q),
        Body::GateClosed(c) => format!("closed {:?}", c.reason),
        other => panic!("{other:?}"),
    };
    events(root).into_iter().map(line).collect()
}

fn said(q: &GateQuery) -> String {
    let names = |all: &[ConversationId]| -> String { all.iter().map(|c| c.0.as_str()).collect() };
    let (fixed, broken) = (names(&q.fixed), names(&q.broken));
    match (q.incomplete, q.tokens) {
        (Some(why), None) => {
            assert!(q.fixed.is_empty() && q.broken.is_empty() && !q.accepted);
            format!("query {why:?}")
        }
        (None, Some(t)) => format!(
            "query +{fixed} -{broken} {}/{} {}",
            t.main, t.candidate, q.accepted
        ),
        other => panic!("{other:?}"),
    }
}

/// A store whose gate window is open: `a` has a case, and `b` has two.
fn opened() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let case = GateCase {
        task: Digest("t".into()),
        environment: Digest("e".into()),
        verifier: Digest("v".into()),
        plan: json!({}),
    };
    let head = |name: &str, n| GateHead {
        conversation: id(name),
        head: 7,
        cases: vec![case.clone(); n],
    };
    let window = GateOpened {
        recipe: commit(1),
        conversations: vec![head("a", 1), head("b", 2)],
        inputs: None,
    };
    write(dir.path(), None, Body::GateOpened(window));
    dir
}

/// What carries out the runs: each ends as `does` says, with the end, whether
/// it was an outage, the grade and the tokens.
struct Made<'a> {
    does: &'a dyn Fn(Paired) -> (RunEnd, bool, Option<bool>, u64),
    /// How many it carries out before axolet is stopped.
    most: usize,
    partial: Option<Side>,
    legacy: bool,
    /// Whether the agent had begun in the one that was stopped.
    began: bool,
    ran: Vec<(Paired, u64)>,
    begins: Vec<(u64, u64)>,
    ended: Vec<String>,
}

impl FreshRuns for Made<'_> {
    type Error = Error;

    fn begins(&mut self, runs: u64, done: u64) {
        self.begins.push((runs, done));
    }

    fn name(&mut self) -> ConversationId {
        thread_local!(static N: Cell<u32> = const { Cell::new(0) });
        N.set(N.get() + 1);
        id(format!("run-{}", N.get()))
    }

    fn run(&mut self, of: Paired, run: &ConversationId, left: u64) -> Result<GateRun, Error> {
        if self.ran.len() == self.most {
            return Err(Error::Unread);
        }
        self.ran.push((of, left));
        let (end, outage, passed, tokens) = (self.does)(of);
        Ok(GateRun {
            of,
            run: run.clone(),
            end,
            outage,
            passed,
            tokens,
            uncounted: (!self.legacy).then_some(tokens == 0 || self.partial == Some(of.side)),
            wall_ms: 1,
        })
    }

    fn began(&self, _: &ConversationId) -> Result<bool, Error> {
        Ok(self.began)
    }

    fn ended(&mut self, query: &GateQuery) {
        self.ended.push(said(query));
    }
}

fn made(does: &dyn Fn(Paired) -> (RunEnd, bool, Option<bool>, u64)) -> Made<'_> {
    Made {
        does,
        most: usize::MAX,
        partial: None,
        legacy: false,
        began: true,
        ran: vec![],
        begins: vec![],
        ended: vec![],
    }
}

/// The candidate fixes all, and `main` passes nothing.
fn fixes(of: Paired) -> (RunEnd, bool, Option<bool>, u64) {
    (
        RunEnd::Finished,
        false,
        Some(of.side == Side::Candidate),
        10,
    )
}

/// What the gate says of the candidate `name` on the `main` of this commit,
/// with the recipe that the commit `at` wrote.
fn asks(
    root: &Path,
    recipe: &Recipe,
    (name, tip, main, at, line): (&str, u8, u8, u8, u64),
    replay: train::Measure,
    fresh: &mut Made,
) -> Result<Verdict, Error> {
    let (log, record) = (JsonlStore::new(root), Record::open(root));
    let held = record.hold()?;
    let gate = train::Gate {
        record: &held,
        log: &log,
        ids: &[],
        recipe,
        at: &commit(at),
        closed: &[],
    };
    let cand = || Asked {
        id: Box::leak(Box::new(CandId(name.into()))),
        commit: Box::leak(Box::new(commit(tip))),
        main: Box::leak(Box::new(commit(main))),
        line,
    };
    let judged = match gate.asked(&cand())? {
        Some((judged, _)) => judged,
        None => gate.compare(cand(), replay, fresh)?,
    };
    assert_eq!((judged.commit, judged.main), (commit(tip), commit(main)));
    Ok(judged.verdict)
}

fn no_replay(_: &ConversationId, _: Seq) -> Result<Option<Measured>, Error> {
    panic!("nothing is replayed")
}

/// The candidate, its commit, that of `main`, that of the recipe, and the line of
/// the ledger that brought it to the gate.
const ONE: (&str, u8, u8, u8, u64) = ("one", 8, 100, 1, 6);

#[test]
fn a_candidate_that_fixes_enough_is_accepted_and_all_of_it_is_on_record() {
    let (dir, r) = (opened(), recipe());
    let mut fresh = made(&fixes);
    assert_eq!(
        asks(dir.path(), &r, ONE, &no_replay, &mut fresh).unwrap(),
        Accept
    );
    let lines = record(dir.path());
    assert_eq!(lines[..3], ["opened", "started 12", "begins 0 0 Main"]);
    assert_eq!(lines[4], "begins 0 0 Candidate");
    let last = "query +ab - 60/60 true";
    assert_eq!(lines[lines.len() - 2..], [last, "closed Cap"]);
    assert_eq!(
        (fresh.begins, fresh.ended),
        (vec![(12, 0)], vec![last.into()])
    );
    // `main` and the candidate, each case, each time.
    assert_eq!((lines.len(), fresh.ran.len()), (2 + 2 * 12 + 2, 12));
    let all = events(dir.path());
    assert!(
        all[1..27]
            .iter()
            .all(|e| e.cand == Some(CandId("one".into())))
    );

    // Asked again since it did not land: nothing is run.
    let mut again = made(&|_| panic!("it is accepted"));
    assert_eq!(
        asks(dir.path(), &r, ONE, &no_replay, &mut again).unwrap(),
        Accept
    );
    assert_eq!(record(dir.path()), lines);
}

/// Whatever line was the last one when axolet was stopped.
#[test]
fn a_comparison_that_was_stopped_goes_on_and_repeats_no_run_that_began() {
    let (whole, mut r) = (opened(), recipe());
    r.gate.reproduce = NonZeroU32::new(1).unwrap();
    asks(whole.path(), &r, ONE, &no_replay, &mut made(&fixes)).unwrap();
    let whole = events(whole.path());
    // The window, the start, two for each of 6 runs, the answer and the end.
    assert_eq!(whole.len(), 16);
    for at in 1..=whole.len() {
        let dir = tempfile::tempdir().unwrap();
        for e in &whole[..at] {
            write(dir.path(), e.cand.clone(), e.body.clone());
        }
        let done = at.saturating_sub(2).min(12) / 2;
        if matches!(whole[at - 1].body, Body::GateRunStarted(_)) {
            // Its agent had begun, or not.
            let mut fresh = made(&fixes);
            let copy = tempfile::tempdir().unwrap();
            for e in &whole[..at] {
                write(copy.path(), e.cand.clone(), e.body.clone());
            }
            let verdict = asks(copy.path(), &r, ONE, &no_replay, &mut fresh).unwrap();
            assert_eq!((verdict, fresh.ran.len()), (Reject, 0), "{at}");
            assert_eq!(record(copy.path())[at..], ["query Stopped"], "{at}");
        }
        let mut fresh = made(&fixes);
        fresh.began = false;
        let verdict = asks(dir.path(), &r, ONE, &no_replay, &mut fresh).unwrap();
        assert_eq!((verdict, fresh.ran.len()), (Accept, 6 - done), "{at}");
        // The query is spent once, and its answer is the same.
        let lines = record(dir.path());
        let count = |line: &str| lines.iter().filter(|l| l.starts_with(line)).count();
        assert_eq!((count("started"), count("ran"), count("query")), (1, 6, 1));
        assert_eq!(count("query +ab - 30/30 true"), 1, "{at}");
    }
}

/// The one that is under way has spent its query, whatever comes next.
#[test]
fn a_comparison_that_does_not_go_on_is_a_query_without_an_answer() {
    let r = recipe();
    let stopped = |most: usize| {
        let dir = opened();
        let mut fresh = made(&fixes);
        fresh.most = most;
        assert!(asks(dir.path(), &r, ONE, &no_replay, &mut fresh).is_err());
        dir
    };
    // Another candidate, another commit of the same one, and another `main`.
    for other in [("two", 8, 100, 1), ("one", 9, 100, 1), ("one", 8, 101, 1)] {
        let (name, tip, main, at) = other;
        let other = (name, tip, main, at, 6);
        let dir = stopped(3);
        let was = record(dir.path());
        let mut fresh = made(&fixes);
        assert_eq!(
            asks(dir.path(), &r, other, &no_replay, &mut fresh).unwrap(),
            Accept
        );
        let lines = record(dir.path());
        assert_eq!(lines[was.len()..][..2], ["query Stopped", "started 12"]);
        assert_eq!(fresh.ran.len(), 12);
        // The query that ended is that of the one before.
        let ended = events(dir.path()).remove(was.len());
        assert_eq!(ended.cand, Some(CandId("one".into())));
        assert!(matches!(ended.body, Body::GateQuery(q) if q.main == commit(100)));
    }
    // The recipe: the window is closed, and nothing runs.
    let dir = stopped(3);
    let was = record(dir.path());
    let mut fresh = made(&|_| panic!("the window is closed"));
    let verdict = asks(
        dir.path(),
        &r,
        ("one", 8, 100, 2, 6),
        &no_replay,
        &mut fresh,
    );
    assert_eq!(verdict.unwrap(), Defer);
    let lines = record(dir.path());
    assert_eq!(lines[was.len()..], ["query Changed", "closed Recipe"]);
    // It counts as one of the queries of the window.
    let mut r = recipe();
    r.gate.queries = NonZeroU32::new(1).unwrap();
    let dir = stopped(0);
    let mut fresh = made(&|_| panic!("the window is closed"));
    let verdict = asks(
        dir.path(),
        &r,
        ("two", 8, 100, 1, 6),
        &no_replay,
        &mut fresh,
    );
    assert_eq!(verdict.unwrap(), Defer);
    let lines = record(dir.path());
    assert_eq!(lines[3..], ["query Stopped", "closed Queries"]);
}

/// axolet was stopped after the gate had rejected it, and before the ledger had
/// that. Without its answer the next submit would pay for all of it again.
#[test]
fn a_rejection_that_nobody_heard_is_the_answer() {
    let breaks = |of: Paired| (RunEnd::Finished, false, Some(of.side == Side::Main), 10);
    let mut r = recipe();
    r.gate.cap = NonZeroU32::new(3).unwrap();
    let dir = opened();
    let mut fresh = made(&breaks);
    let verdict = asks(dir.path(), &r, ONE, &no_replay, &mut fresh);
    assert_eq!(verdict.unwrap(), Reject);
    let was = record(dir.path());
    // The same submit goes on.
    let mut none = made(&|_| panic!("it is rejected"));
    let verdict = asks(dir.path(), &r, ONE, &no_replay, &mut none);
    assert_eq!(
        (verdict.unwrap(), record(dir.path())),
        (Reject, was.clone())
    );
    // Another commit has no answer, and neither has one submitted again.
    for other in [("one", 9, 100, 1, 6), ("one", 8, 100, 1, 9)] {
        let mut fresh = made(&fixes);
        let verdict = asks(dir.path(), &r, other, &no_replay, &mut fresh);
        assert_eq!((verdict.unwrap(), fresh.ran.len()), (Accept, 12));
    }
    // It was accepted later, and that stands.
    let verdict = asks(dir.path(), &r, ONE, &no_replay, &mut none);
    assert_eq!(verdict.unwrap(), Accept);
}

/// What a run that says nothing of its version makes of the comparison.
#[test]
fn a_run_that_shows_nothing_rejects_and_is_called_so() {
    let r = recipe();
    let says = |end, outage, passed| {
        let dir = opened();
        let second = |of: Paired| match (of.case, of.side) {
            (0, Side::Candidate) => (end, outage, passed, 0),
            _ => fixes(of),
        };
        let mut fresh = made(&second);
        let verdict = asks(dir.path(), &r, ONE, &no_replay, &mut fresh).unwrap();
        assert_eq!(verdict, Reject);
        let last = record(dir.path()).pop().unwrap();
        assert_eq!(fresh.ended, std::slice::from_ref(&last));
        (last, fresh.ran.len())
    };
    use RunEnd::*;
    // `main` ran before it. Only a workspace that failed is tried again.
    let ran = |why: &str, n| (format!("query {why}"), n);
    assert_eq!(says(Finished, true, Some(true)), ran("Outage", 2));
    assert_eq!(says(Ungraded, false, None), ran("Ungraded", 2));
    assert_eq!(says(CutShort, false, None), ran("Tokens", 2));
    assert_eq!(says(SetupFailed, false, None), ran("Setup", 4));

    // Those tries are counted over a stop too.
    let dir = opened();
    let never = |_: Paired| (SetupFailed, false, None, 0);
    let mut fresh = made(&never);
    fresh.most = 1;
    assert!(asks(dir.path(), &r, ONE, &no_replay, &mut fresh).is_err());
    let mut fresh = made(&never);
    fresh.began = false;
    asks(dir.path(), &r, ONE, &no_replay, &mut fresh).unwrap();
    assert_eq!((fresh.ran.len(), fresh.begins), (1, vec![(12, 0)]));
}

#[test]
fn the_tokens_of_a_decision_are_counted_over_a_stop() {
    let mut r = recipe();
    r.gate.max_tokens = NonZeroU64::new(45).unwrap();
    let dir = opened();
    let mut fresh = made(&fixes);
    fresh.most = 2;
    fresh.partial = Some(Side::Main);
    assert!(asks(dir.path(), &r, ONE, &no_replay, &mut fresh).is_err());
    let left = |fresh: &Made| fresh.ran.iter().map(|ran| ran.1).collect::<Vec<_>>();
    assert_eq!(left(&fresh), [45, 35]);
    let mut fresh = made(&fixes);
    fresh.began = false;
    let verdict = asks(dir.path(), &r, ONE, &no_replay, &mut fresh);
    assert_eq!(verdict.unwrap(), Reject);
    assert_eq!(
        (left(&fresh), fresh.begins),
        (vec![25, 15, 5], vec![(12, 2)])
    );
    assert_eq!(fresh.ended, ["query Tokens"]);
}

#[test]
fn a_cap_cannot_trust_a_legacy_total_when_resuming() {
    for legacy in [false, true] {
        let mut r = recipe();
        r.objective.cost_cap = Some(CostCap(0));
        let dir = opened();
        let mut fresh = made(&fixes);
        fresh.legacy = legacy;
        fresh.most = 2;
        assert!(asks(dir.path(), &r, ONE, &no_replay, &mut fresh).is_err());
        let mut resume = made(&fixes);
        resume.began = false;
        let verdict = asks(dir.path(), &r, ONE, &no_replay, &mut resume).unwrap();
        assert_eq!(verdict, if legacy { Reject } else { Accept });
    }
}

#[test]
fn a_cap_requires_complete_counts_on_both_sides_even_with_positive_totals() {
    for partial in [None, Some(Side::Main), Some(Side::Candidate)] {
        for capped in [false, true] {
            let mut r = recipe();
            r.objective.cost_cap = capped.then_some(CostCap(0));
            let mut fresh = made(&fixes);
            fresh.partial = partial;
            let verdict = asks(opened().path(), &r, ONE, &no_replay, &mut fresh).unwrap();
            assert_eq!(
                verdict,
                if capped && partial.is_some() {
                    Reject
                } else {
                    Accept
                }
            );
        }
    }
}

#[test]
fn a_candidate_that_costs_too_much_is_rejected() {
    // `first` is what the first run of the candidate took.
    let with = |cap, first, tokens| {
        let mut r = recipe();
        r.objective.cost_cap = Some(CostCap(cap));
        let of = |of: Paired| match of.side {
            Side::Main => fixes(of),
            Side::Candidate => {
                let tokens = if (of.case, of.repeat) == (0, 0) {
                    first
                } else {
                    tokens
                };
                (RunEnd::Finished, false, Some(true), tokens)
            }
        };
        asks(opened().path(), &r, ONE, &no_replay, &mut made(&of)).unwrap()
    };
    let costs = |cap, tokens| with(cap, tokens, tokens);
    assert_eq!(
        [costs(10, 11), costs(10, 12), costs(0, 10), costs(10, 0)],
        [Accept, Reject, Accept, Reject]
    );
    // One run that was not counted is enough.
    assert_eq!([with(10, 1, 11), with(10, 0, 11)], [Accept, Reject]);
}

#[test]
fn with_the_replay_too_a_break_there_counts() {
    let mut r = recipe();
    r.gate.evidence.replay = true;
    let says = |after| {
        // Only `b` is scored, and up to where the window has it.
        let replay = |c: &ConversationId, head| {
            assert_eq!(head, 7);
            let before = true;
            Ok((c.0 == "b").then_some(Measured { before, after }))
        };
        let dir = opened();
        let verdict = asks(dir.path(), &r, ONE, &replay, &mut made(&fixes)).unwrap();
        (verdict, record(dir.path())[26].clone())
    };
    assert_eq!(says(true), (Accept, "query +ab - 60/60 true".into()));
    assert_eq!(says(false), (Reject, "query +a -b 60/60 false".into()));
}

#[test]
fn a_recipe_with_fresh_runs_has_what_they_need() {
    let runs = "[plugins]\nattributor = \"plugins/a\"\nsearch = \"plugins/s\"\n\
                resolver = \"plugins/r\"\ntask_verifier = \"plugins/v\"\n\
                [fresh]\nprovider = \"fixture\"\nruntimes = {}\n";
    let gate = |keys: &str| RECIPE.replace("queries = 3", &format!("queries = 3\n{keys}"));
    let parse = |text: &str| Recipe::parse(text).map_err(|e| e.to_string());
    let fresh = gate("evidence = [\"fresh\"]");
    // The defaults: a window of 5 with one case each, twice with each version.
    let five = |n: u32| format!("{fresh}{runs}").replace("gate = 2", &format!("gate = {n}"));
    let r = parse(&five(5)).unwrap();
    assert_eq!(
        (r.gate.max_runs.get(), r.gate.max_tokens.get()),
        (20, 1_000_000)
    );
    assert_eq!(r.gate.rule, NetGain(1));
    let e = parse(&five(6)).unwrap_err();
    for says in [
        "max_runs is 20",
        "24 fresh runs or more",
        "Set gate.max_runs to 24",
    ] {
        assert!(e.contains(says), "{e}");
    }
    // With the replay too, one may count without a case.
    let both = five(6).replace("[\"fresh\"]", "[\"replay\", \"fresh\"]");
    let evidence = parse(&both).unwrap().gate.evidence;
    assert!(evidence.replay && evidence.fresh);

    let e = parse(&fresh).unwrap_err();
    assert!(e.contains("needs [fresh]"), "{e}");
    let ungraded = five(5).replace("task_verifier = \"plugins/v\"\n", "");
    assert!(parse(&ungraded).unwrap_err().contains("task_verifier"));
    for wrong in ["[]", "[\"fresh\", \"fresh\"]", "[\"frsh\"]"] {
        let e = parse(&gate(&format!("evidence = {wrong}"))).unwrap_err();
        assert!(e.contains("name one or both"), "{e}");
    }
    for zero in ["max_runs = 0", "max_tokens = 0"] {
        assert!(parse(&gate(zero)).is_err());
    }

    let cap = |cap: &str| five(5).replace("[windows]", &format!("cost_cap = \"{cap}\"\n[windows]"));
    let r = parse(&cap("+10% tokens")).unwrap();
    assert_eq!(r.objective.cost_cap, Some(CostCap(10)));
    for wrong in [
        "10% tokens",
        "+10%",
        "+-1% tokens",
        "+10% cost",
        "++10% tokens",
        "+% tokens",
    ] {
        assert!(
            parse(&cap(wrong)).unwrap_err().contains("is no cap"),
            "{wrong}"
        );
    }
    let replay = RECIPE.replace("[windows]", "cost_cap = \"+10% tokens\"\n[windows]");
    assert!(parse(&replay).unwrap_err().contains("needs `fresh`"));
}
