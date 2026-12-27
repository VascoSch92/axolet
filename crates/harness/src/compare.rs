//! The gate's comparison of a candidate with `main` in fresh runs (docs/17,
//! "What a gate decision may spend"): what it needs is there, and the runs are
//! carried out. [`train::Gate::compare`] says which run is next, and decides.

use std::path::Path;
use std::sync::Arc;

use event_log::{JsonlStore, LogStore};
use gateway::Secrets;
use kernel::Judged;
use train::{Asked, FreshRuns, Gate, Measure, Recipe};
use types::{ConversationId, GateQuery, GateRun, GateTokens, Missing, Paired, RunEnd, Side};
use versions::RecipeFile;

use crate::Error;
use crate::fresh::{Agent, Case, Runs};
use crate::harness::new_id;
use crate::sealed::{MAKING, gate_cases};
use crate::trainer::Asks;

/// Whether the candidate lands, by fresh runs of the gate window, which are
/// carried out here. An error before the first of them spends no query.
///
/// `tell` gets in words what goes on and what came of it. They are for the
/// owner alone, and not to be stored.
pub(crate) fn compare(
    source: &Path,
    recipe: &(Recipe, RecipeFile),
    gate: &Gate,
    cand: Asked,
    measure: Measure,
    secrets: Arc<dyn Secrets>,
    tell: &mut dyn FnMut(String),
) -> Result<Judged, Error> {
    if let Some((judged, incomplete)) = gate.asked(&cand)? {
        if judged.verdict == kernel::Verdict::Reject {
            tell(match incomplete {
                Some(why) => format!(
                    "The candidate was not compared: {}. It is rejected, which says nothing of \
                     what it does. Nothing runs again.",
                    missing(why)
                ),
                None => "The gate rejected the candidate before eft was stopped. Nothing runs \
                         again."
                    .into(),
            });
        }
        return Ok(judged);
    }
    let window = gate_cases(source, recipe, gate.record, secrets.clone(), tell, MAKING);
    let window = window.map_err(Error::of_gate)?;
    let Some(window) = window else {
        return Ok(cand.judged(kernel::Verdict::Defer));
    };
    let runs = Runs::open(source)?;
    let cases = window.into_iter();
    let cases: Vec<_> = cases
        .flat_map(|(id, cases)| cases.into_iter().map(move |case| (id.clone(), case)))
        .collect();
    let agent = |commit| {
        let agent = runs.agent(Some(commit), secrets.clone())?;
        let all = cases.iter().map(|(_, case)| case);
        runs.may_see(&agent, all).map_err(Error::of_gate)?;
        Ok::<_, Error>(agent)
    };
    let agents = [agent(cand.main)?, agent(cand.commit)?];
    reach(source, secrets.clone())?;
    let limits = recipe.0.gate;
    let mut running = Running {
        agents,
        cases,
        runs,
        limits,
        of: 0,
        done: 0,
        tell,
    };
    let judged = gate.compare(cand, measure, &mut running);
    judged.map_err(Error::of_gate)
}

/// Fails if the provider of the workspaces or the server of the model can't be
/// reached. Neither is asked for anything that costs.
pub(crate) fn reach(source: &Path, secrets: Arc<dyn Secrets>) -> Result<(), Error> {
    Runs::open(source)?.version()?;
    Asks::open(source, Box::new(secrets))?.reach()
}

struct Running<'a> {
    runs: Runs,
    /// `main`, and the candidate.
    agents: [Agent; 2],
    /// Of the whole window, each with its conversation.
    cases: Vec<(ConversationId, Case)>,
    limits: train::GateLimits,
    of: u64,
    done: u64,
    tell: &'a mut dyn FnMut(String),
}

impl FreshRuns for Running<'_> {
    type Error = Error;

    fn begins(&mut self, runs: u64, done: u64) {
        (self.of, self.done) = (runs, done);
        // A run, and then its check, which has as long.
        let seconds = self.cases.iter().map(|(_, case)| 2 * case.seconds());
        let each = 2 * u64::from(self.limits.reproduce.get());
        let minutes = (seconds.sum::<u64>() * each).div_ceil(60);
        let tokens = self.limits.max_tokens;
        (self.tell)(match done {
            0 => format!(
                "Comparing the candidate with main: {runs} fresh runs, with {tokens} tokens and \
                 about {minutes} minutes at most. From the first run on the query is spent, also \
                 if you stop it."
            ),
            _ => format!("The comparison goes on: {done} of its {runs} fresh runs are done."),
        });
    }

    fn name(&mut self) -> ConversationId {
        new_id()
    }

    fn run(&mut self, of: Paired, id: &ConversationId, left: u64) -> Result<GateRun, Error> {
        let (conversation, case) = &self.cases[of.case];
        let [main, candidate] = &self.agents;
        let (agent, side) = match of.side {
            Side::Main => (main, "main"),
            Side::Candidate => (candidate, "the candidate"),
        };
        let run = self.runs.measure_as(id, &agent.within(left), case)?;
        let ran = run.report;
        let passed = ran.grade.map(|grade| grade.passed);
        self.done += u64::from(ran.end != RunEnd::SetupFailed);
        let said = match (ran.end, ran.outage, passed) {
            (RunEnd::SetupFailed, ..) => "could not be set up",
            (RunEnd::CutShort, ..) => "ended with the tokens of the decision",
            (_, true, _) => "ended since the model's provider failed",
            (_, _, Some(true)) => "passed",
            (_, _, Some(false)) => "failed",
            (_, _, None) => "got no grade",
        };
        let (n, all, repeat) = (self.done, self.of, of.repeat + 1);
        let (tokens, seconds) = (ran.tokens, ran.wall_ms.div_ceil(1_000));
        let why = ran.why.map(|why| format!(": {why}")).unwrap_or_default();
        (self.tell)(format!(
            "{n} of {all}: {side} on case {} (`{}`), time {repeat}: {said}, {tokens} tokens, \
             {seconds} s{why}",
            of.case + 1,
            conversation.0,
        ));
        Ok(GateRun {
            of,
            run: id.clone(),
            end: ran.end,
            outage: ran.outage,
            passed,
            tokens: ran.tokens,
            uncounted: ran.uncounted,
            wall_ms: ran.wall_ms,
        })
    }

    fn began(&self, id: &ConversationId) -> Result<bool, Error> {
        self.runs.began(id)
    }

    fn ended(&mut self, query: &GateQuery) {
        let names = |all: &[ConversationId]| match all {
            [] => "none".into(),
            all => all.iter().map(|c| &*c.0).collect::<Vec<_>>().join(", "),
        };
        if let Some(why) = query.incomplete {
            (self.tell)(format!(
                "The candidate was not compared: {}. It is rejected, which says nothing of what \
                 it does, and the query is spent.",
                missing(why)
            ));
        }
        if let Some(GateTokens { main, candidate }) = query.tokens {
            (self.tell)(format!(
                "The candidate fixed {} and broke {}. main took {main} tokens, and the \
                     candidate {candidate}.",
                names(&query.fixed),
                names(&query.broken)
            ));
            if main == 0 || candidate == 0 {
                (self.tell)(
                    "The model's server does not say how many tokens each run takes, and a \
                     version with such a run counts as 0. So gate.max_tokens counts too few, and \
                     an objective.cost_cap does not hold: with one, the candidate is rejected."
                        .into(),
                );
            }
        }
    }
}

fn missing(why: Missing) -> &'static str {
    match why {
        Missing::Setup => "a workspace could not be set up",
        Missing::Outage => "the model's provider failed in a run",
        Missing::Ungraded => "a run got no grade",
        Missing::Tokens => "gate.max_tokens was spent",
        Missing::Stopped => "eft was stopped before it was done",
        Missing::Changed => "what the gate window froze changed",
    }
}

impl Runs {
    /// Whether the agent began in the run `id`, by its log. What comes before
    /// is written when the workspace is there.
    fn began(&self, id: &ConversationId) -> Result<bool, Error> {
        let log = JsonlStore::new(self.store(id));
        Ok(log.exists(id)? && log.head(id)? > 2)
    }
}
