//! `axolet cand`, `axolet rollback` and `axolet bump`: the changes that wait
//! for the gate, the version of the agent that runs, and what a new axolet
//! ships.

use std::io::{IsTerminal, Write, stderr, stdin, stdout};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Subcommand};
use event_log::{GATE, Integrity, JsonlStore, LogStore};
use gateway::Secrets;
use harness::{Error, FileSecrets};
use types::{
    Body, CandId, CandState, ConversationId, Event, GateCases, GateQuery, GateTokens, NoCase,
};
use versions::{Edits, Ledger, Versions};

use crate::text::{clean, clean_line};

#[derive(Args)]
#[command(after_help = concat!(
    "Examples:\n",
    "  axolet cand new\n",
    "  axolet cand submit 3f9a1c2e\n\n",
    "A candidate is a branch of the agent's source, cand/<id>, with a directory\n",
    "of its own. Change and commit there. `submit` checks the candidate and, if\n",
    "it passes, moves main to it and tags it. A candidate may change axolet.toml's\n",
    "[plugins] and the crates of plugins that axolet does not ship, and may take no\n",
    "policy out. An `axolet run` that is open takes the new version before its next\n",
    "turn. What happens to a candidate is written to the ledger, in the store:\n",
    "`show` reads it.\n\n",
    "With a train.toml on main, a candidate must also do better on conversations\n",
    "that are held back. If not, all it says is `rejected`. `gate` shows you what\n",
    "was measured. A candidate that is deferred waits for more conversations:\n",
    "submit it again.\n\n",
    "A candidate that changes a tool or a gated plugin lands only with your yes:\n",
    "`review` shows what it changes and asks you. With no answer in a week, it\n",
    "is rejected.",
))]
pub struct CandArgs {
    #[command(subcommand)]
    command: Cand,
}

#[derive(Subcommand)]
enum Cand {
    /// Make a candidate, and say where to change it.
    New,
    /// List the candidates: id, commit, state and directory.
    List,
    /// Check a candidate and, if it passes, make it the agent.
    Submit {
        /// The candidate's id, as `axolet cand list` shows it.
        id: String,
    },
    /// Show what happened to a candidate: each state it came to.
    Show {
        /// The candidate's id. One that landed or was removed is still shown.
        id: String,
    },
    /// Show what the gate measured of each candidate, on a terminal only.
    #[command(after_help = concat!(
        "It names conversations that are held back, so it needs a terminal. A\n",
        "comparison with `no answer yet` runs now, or was stopped and goes on with\n",
        "the next submit. A candidate that is deferred is not shown, since nothing\n",
        "was measured.\n\n",
        "For each conversation that axolet tried to make cases from for fresh runs, it\n",
        "shows how many there are and why there is no other. Why a case was not\n",
        "admitted is not kept: it is shown on the terminal while the case is tried.",
    ))]
    Gate,
    /// Show what a candidate changes, and answer whether it lands.
    Review {
        /// The id of a candidate that is asking, as `axolet cand list` shows
        /// it.
        id: String,
    },
    /// Remove a candidate: its branch and its directory.
    Drop {
        /// The candidate's id, as `axolet cand list` shows it.
        id: String,
    },
}

#[derive(Args)]
#[command(after_help = concat!(
    "Examples:\n",
    "  axolet rollback h/2026-12-21.1\n",
    "  axolet rollback main\n\n",
    "main keeps every commit, so nothing is lost: `axolet rollback main` runs the\n",
    "latest again. What lands while the agent is rolled back lands on main and\n",
    "does not run before that.",
))]
pub struct RollbackArgs {
    /// A tag such as h/2026-12-21.1, any commit that main has, or `main`.
    version: String,
}

#[derive(Args)]
#[command(after_help = concat!(
    "Example:\n",
    "  axolet bump\n\n",
    "After you install a new axolet, the agent's source still has what the old\n",
    "one shipped. This takes the new compiler pin, wit/ and default plugins\n",
    "into it, as one commit on main. A plugin of yours that no longer builds\n",
    "or loads with them is bound no more, and axolet says which: `axolet rollback`\n",
    "runs the version before.\n\n",
    "If you edited a file that this replaces, axolet names it and asks first.\n",
    "The edit stays in the history. To go on using a plugin as you edited it,\n",
    "copy it to a name of its own.",
))]
pub struct BumpArgs {
    /// Replace files that you edited too, without asking.
    #[arg(long)]
    yes: bool,
}

/// What a bump would replace, and how to keep it.
fn replaces(edits: &Edits) -> String {
    let mut text = String::new();
    for (what, files) in [
        (
            "These files were edited since axolet wrote them, and this replaces them:",
            &edits.edited,
        ),
        (
            "This replaces these files. The history does not say if you wrote them, or an\n\
             older axolet:",
            &edits.unknown,
        ),
    ] {
        if !files.is_empty() {
            text.push_str(what);
            for file in files {
                text.push_str(&format!("\n  {}", clean_line(file)));
            }
            text.push_str("\n\n");
        }
    }
    text + "They stay in the history of the agent's source. To go on using a plugin as\n\
            it is now, copy its directory in plugins/ to a name of its own, put that\n\
            name in place of the old one in axolet.toml or train.toml, commit both, then\n\
            run this again and say yes."
}

pub fn bump(args: BumpArgs) -> ExitCode {
    let bump = || -> Result<(), String> {
        let (source, versions) = open()?;
        let said = |e: versions::Error| e.to_string();
        // Why nothing was replaced, if you did not agree.
        let mut stopped = None;
        let mut agrees = |edits: &Edits| {
            if args.yes {
                return true;
            }
            let text = replaces(edits);
            stopped = Some(if stdin().is_terminal() && stdout().is_terminal() {
                println!("{text}\n");
                match answer("Replace them? [y/N] ") {
                    Ok(said) if ["y", "yes"].contains(&&*said.trim().to_lowercase()) => {
                        return true;
                    }
                    said => said.map(drop),
                }
            } else {
                Err(format!(
                    "nothing was changed.\n\n{text}\n\nTo replace them, answer on a terminal, \
                     or give --yes."
                ))
            });
            false
        };
        let bumped = harness::bump(&source, &mut agrees).map_err(|e| e.to_string())?;
        if let Some(stopped) = stopped {
            return stopped.map(|()| println!("Nothing was changed."));
        }
        let Some(bumped) = bumped else {
            println!("The agent's source has what this axolet ships.");
            return Ok(());
        };
        let commit = &bumped.commit.0;
        let commit = commit.get(..12).unwrap_or(commit);
        println!("Took what this axolet ships: main is at {commit}.");
        for (name, why) in &bumped.unbound {
            println!("Unbound `{name}`, which no longer works: {why}");
        }
        if versions.head().map_err(said)? != bumped.commit {
            println!("The agent is rolled back: `axolet rollback main` runs the latest.");
        }
        Ok(())
    };
    done(bump())
}

/// The agent's source, opened.
fn open() -> Result<(PathBuf, Versions), String> {
    let source = harness::default_source().ok_or("HOME is not set")?;
    let versions = Versions::open(&source).map_err(|e| e.to_string())?;
    Ok((source, versions))
}

/// Shows how the gate's fresh runs go, on a terminal alone. The words have some
/// of what is held back, and what the agent runs has no terminal unless it makes
/// one.
pub(crate) fn of_gate(words: String) {
    if stderr().is_terminal() {
        eprintln!("{}", clean(&words));
    }
}

/// Why it failed, without what is held back unless a terminal shows it.
pub(crate) fn why(e: Error) -> String {
    match e {
        Error::Gate(_) if !stderr().is_terminal() => "the gate failed. The reason can name a \
             conversation that is held back, so it is shown on a terminal only"
            .into(),
        e => e.to_string(),
    }
}

pub(crate) fn done(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("axolet: {e}");
            ExitCode::FAILURE
        }
    }
}

pub fn run(args: CandArgs) -> ExitCode {
    done(cand(args.command))
}

fn cand(command: Cand) -> Result<(), String> {
    let (source, versions) = open()?;
    let said = |e: versions::Error| e.to_string();
    let ledger = harness::ledger(&source).map_err(|e| e.to_string())?;
    match command {
        Cand::New => {
            // Next to the source: `~/.axolet/candidates/<id>`.
            let dir = source
                .parent()
                .ok_or("the source has no parent directory")?;
            let cand = versions
                .new_candidate(Some(&dir.join("candidates")), &ledger)
                .map_err(said)?;
            let (id, dir) = (cand.id.0, cand.dir.unwrap_or_default());
            println!(
                "Made candidate {id}. Change and commit in:\n  {}",
                dir.display()
            );
            println!("Then:\n  axolet cand submit {id}");
        }
        Cand::List => {
            versions.expire(&ledger).map_err(said)?;
            for cand in versions.candidates(&ledger).map_err(said)? {
                let state = listed(cand.state, cand.rejected.as_deref(), cand.superseded);
                let dir = cand.dir.unwrap_or_default();
                let commit = cand.commit.0.get(..12).unwrap_or(&cand.commit.0);
                println!("{}  {commit}  {state}  {}", cand.id.0, dir.display());
            }
        }
        Cand::Submit { id } => {
            // What makes this fail makes the submit fail, which says why.
            for name in harness::unmatched_params(&source).unwrap_or_default() {
                eprintln!(
                    "axolet: train.toml: [params] names `{name}`, and main has no such plugin"
                );
            }
            let secrets = || {
                let path = harness::default_secrets();
                let path = path.ok_or_else(|| Error::Secrets("HOME is not set".into()))?;
                Ok(Arc::new(FileSecrets::open(&path)?) as Arc<dyn Secrets>)
            };
            let tag = harness::submit(&source, &CandId(id.clone()), &secrets, &mut of_gate);
            let tag = tag.map_err(why)?;
            landed(&versions, &ledger, &id, &tag)?;
        }
        Cand::Review { id } => {
            // The answer is yours: what the agent runs has no terminal.
            if !stdin().is_terminal() || !stdout().is_terminal() {
                return Err("a review needs a terminal: the answer is yours to type".into());
            }
            let review = harness::review(&source, &CandId(id.clone()));
            let review = review.map_err(|e| e.to_string())?;
            println!("{}\n{}\n", review.diff, review.files);
            let answer = answer(&format!(
                "Candidate {id} passed the gate. Land this on main? [y/n] "
            ))?;
            let yes = match answer.trim() {
                "y" | "yes" => true,
                "n" | "no" => false,
                _ => return Err("that is no answer: the candidate still waits for one".into()),
            };
            match harness::answer(&source, review, yes).map_err(|e| e.to_string())? {
                Some(tag) => landed(&versions, &ledger, &id, &tag)?,
                None => println!("Candidate {id} is rejected."),
            }
        }
        Cand::Show { id } => {
            // A line that was changed says nothing of what happened.
            if let Integrity::Broken(at) = ledger.verify().map_err(said)? {
                let why = format!("the ledger was changed, at its line {}", at.seq);
                return Err(why);
            }
            versions.expire(&ledger).map_err(said)?;
            let history = ledger.history(&CandId(id.clone())).map_err(said)?;
            if history.is_empty() {
                return Err(format!("the ledger has no candidate `{id}`"));
            }
            for line in history {
                let commit = line.change.commit.map(|c| c.0).unwrap_or_default();
                let commit = commit.get(..12).unwrap_or(&commit);
                let why = line.change.reason.map(|why| format!("  {why}"));
                let (state, why) = (line.change.state.name(), why.unwrap_or_default());
                println!("{}  {state:<10}  {commit}{why}", line.at);
            }
        }
        Cand::Gate => {
            if !stdout().is_terminal() {
                return Err(
                    "this needs a terminal: it names conversations that are held back".into(),
                );
            }
            let store = harness::agent_store(&source).map_err(|e| e.to_string())?;
            let (store, gate) = (JsonlStore::gate(store), ConversationId(GATE.into()));
            // What a line has is not said: an error can end up in a file.
            let said = |e| match e {
                event_log::Error::Io(e) => format!("the gate's record can't be read: {e}"),
                _ => "the gate's record has a line that this axolet can't read".into(),
            };
            if let Integrity::Broken(at) = store.verify(&gate).map_err(said)? {
                let why = format!("the gate's record was changed, at its line {}", at.seq);
                return Err(why);
            }
            print!("{}", decided(store.read(&gate, 1, u32::MAX).map_err(said)?));
        }
        Cand::Drop { id } => {
            let id = CandId(id);
            versions.drop_candidate(&id, &ledger).map_err(said)?;
            println!("Removed candidate {}.", id.0);
        }
    }
    Ok(())
}

/// What the gate's record says of each candidate, and of the cases of each
/// conversation that was held back.
fn decided(record: Vec<Event>) -> String {
    let (mut decisions, mut under) = (Vec::new(), None);
    let mut cases: Vec<GateCases> = Vec::new();
    for event in record {
        let at = format!(
            "{}  {}",
            event.ts,
            event.cand.map(|c| c.0).unwrap_or_default()
        );
        match event.body {
            Body::GateStarted(_) => under = Some(format!("{at}  no answer yet")),
            Body::GateQuery(query) => {
                under = None;
                decisions.extend(measured(&at, &query));
            }
            // The last one of a conversation holds.
            Body::GateCases(tried) => {
                cases.retain(|c| c.conversation != tried.conversation);
                cases.push(tried);
            }
            _ => {}
        }
    }
    decisions.extend(under);
    if decisions.is_empty() && cases.is_empty() {
        return "The gate has measured no candidate and made no case yet.\n".into();
    }
    let cases = cases.iter().map(of_conversation).collect();
    let mut out = String::new();
    for (title, lines) in [("Decisions", decisions), ("Cases", cases)] {
        if !lines.is_empty() {
            let lines: Vec<_> = lines.iter().map(|line| clean_line(line)).collect();
            let gap = if out.is_empty() { "" } else { "\n" };
            out += &format!("{gap}{title}\n{}\n", lines.join("\n"));
        }
    }
    out
}

/// The lines of one decision.
fn measured(at: &str, query: &GateQuery) -> Vec<String> {
    let answer = if query.accepted {
        "accepted"
    } else {
        "rejected"
    };
    if let Some(why) = query.incomplete {
        return vec![format!("{at}  {answer}  not compared: {}", why.words())];
    }
    // 0 stands for a version whose tokens are not known.
    let count = |tokens| match tokens {
        0 => "not counted".into(),
        n => n.to_string(),
    };
    let how = match query.tokens {
        Some(GateTokens { main, candidate }) => {
            let (main, candidate) = (count(main), count(candidate));
            format!("tokens: main {main}, candidate {candidate}")
        }
        None => "by the replay alone".into(),
    };
    let names = |all: &[ConversationId]| match all {
        [] => "none".into(),
        all => all.iter().map(|c| &*c.0).collect::<Vec<_>>().join(", "),
    };
    vec![
        format!("{at}  {answer}  {how}"),
        format!("  fixed:  {}", names(&query.fixed)),
        format!("  broken: {}", names(&query.broken)),
    ]
}

/// How many cases a conversation gave, and why there is no other.
fn of_conversation(tried: &GateCases) -> String {
    let mut said = vec![match tried.cases.len() {
        0 => "no case".into(),
        1 => "1 case".into(),
        n => format!("{n} cases"),
    }];
    let mut not_admitted = 0;
    for left_out in &tried.left_out {
        let plugin = left_out.plugin.as_deref().unwrap_or("?");
        said.push(match left_out.why {
            NoCase::NotAdmitted => {
                not_admitted += 1;
                continue;
            }
            NoCase::Gone => "the conversation can't be read".into(),
            NoCase::Failed => format!("plugin `{plugin}` failed"),
            NoCase::Budget => {
                format!("plugin `{plugin}` needs more calls of the model than [budget] has")
            }
            NoCase::Nothing => {
                "nothing that was made is a task with its check and an environment".into()
            }
        });
    }
    if not_admitted > 0 {
        said.push(format!("{not_admitted} not admitted"));
    }
    if !tried.not_set_up.is_empty() {
        said.push(format!("{} could not be set up", tried.not_set_up.len()));
    }
    format!("{}  {}", tried.conversation.0, said.join(", "))
}

/// Says that a candidate landed, and what is left to know.
pub(crate) fn landed(
    versions: &Versions,
    ledger: &Ledger,
    id: &str,
    tag: &str,
) -> Result<(), String> {
    let said = |e: versions::Error| e.to_string();
    println!("Candidate {id} passed. It is on main, as {tag}.");
    if std::env::current_dir().is_err() {
        println!("You are in its directory, which is gone now: `cd` out of it.");
    }
    let all = versions.candidates(ledger).map_err(said)?;
    if let Some(dir) = all.into_iter().find(|c| c.id.0 == id).and_then(|c| c.dir) {
        let dir = dir.display();
        println!("Its directory holds more than what landed, and stays:\n  {dir}");
    }
    let main = versions.resolve("refs/heads/main").map_err(said)?;
    if versions.head().map_err(said)? != main {
        println!("The agent is rolled back: `axolet rollback main` runs the latest.");
    }
    Ok(())
}

/// Where a candidate is, as `axolet cand list` says it. How often `main`
/// moved under it is said in any state: the others wait for it (W5).
pub(crate) fn listed(state: CandState, rejected: Option<&str>, superseded: u32) -> String {
    let at = match (state, rejected) {
        (CandState::Rejected, Some(why)) => format!("rejected: {why}"),
        (state, _) => state.name().to_string(),
    };
    match superseded {
        0 => at,
        n if state == CandState::Superseded => format!("superseded {n} times"),
        n => format!("superseded {n} times, {at}"),
    }
}

pub fn rollback(args: RollbackArgs) -> ExitCode {
    let roll = || -> Result<(), String> {
        let (_, versions) = open()?;
        let said = |e: versions::Error| e.to_string();
        let commit = versions.rollback(&args.version).map_err(said)?;
        let main = versions.resolve("refs/heads/main").map_err(said)?;
        let hash = commit.0.get(..12).unwrap_or(&commit.0);
        if commit == main {
            println!("The agent is at {hash}, the latest of main.");
        } else {
            println!("The agent is at {hash}. `axolet rollback main` runs the latest again.");
        }
        Ok(())
    };
    done(roll())
}

/// What you type at `question`, with the end of the line: nothing at the end of
/// the input. Nothing typed before the question answers it.
pub fn answer(question: &str) -> Result<String, String> {
    #[cfg(unix)]
    if stdin().is_terminal() {
        // SAFETY: tcflush takes no pointers.
        unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
    }
    line(question)
}

/// The same, with what was typed before.
pub fn line(question: &str) -> Result<String, String> {
    print!("{question}");
    stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// The record with these lines: kind, candidate and body.
    fn record(lines: &[(&str, Option<&str>, Value)]) -> Vec<Event> {
        let event = |(i, (kind, cand, body)): (usize, &(&str, Option<&str>, Value))| {
            let mut event = json!({
                "v": 1, "seq": i + 1, "ts": "2026-12-20T10:12:03.000Z", "conversation": "gate",
                "kind": kind, "by": {"kernel": true}, "body": body,
            });
            if let Some(cand) = cand {
                event["cand"] = json!(cand);
            }
            serde_json::from_value(event).unwrap()
        };
        lines.iter().enumerate().map(event).collect()
    }

    fn query(more: Value) -> Value {
        let mut query = json!({
            "commit": "a", "main": "b", "fixed": [], "broken": [], "accepted": false,
        });
        let more = more.as_object().unwrap().clone();
        query.as_object_mut().unwrap().extend(more);
        query
    }

    #[test]
    fn a_decision_says_what_was_measured_or_why_nothing_was() {
        let started = || json!({"commit": "a", "main": "b", "runs": 4});
        let said = decided(record(&[
            ("gate.started", Some("one"), started()),
            (
                "gate.query",
                Some("one"),
                query(json!({
                    "fixed": ["c1", "c2"], "accepted": true,
                    "tokens": {"main": 812, "candidate": 601},
                })),
            ),
            ("gate.query", Some("two"), query(json!({"broken": ["c1"]}))),
            (
                "gate.query",
                Some("three"),
                query(json!({"incomplete": "outage"})),
            ),
            ("gate.started", Some("four"), started()),
        ]));
        let at = "2026-12-20T10:12:03.000Z";
        assert_eq!(
            said,
            format!(
                "Decisions\n\
                 {at}  one  accepted  tokens: main 812, candidate 601\n  \
                   fixed:  c1, c2\n  broken: none\n\
                 {at}  two  rejected  by the replay alone\n  \
                   fixed:  none\n  broken: c1\n\
                 {at}  three  rejected  not compared: the model's provider failed in a run\n\
                 {at}  four  no answer yet\n"
            )
        );
        // A version with a run that nobody counted has 0 on record.
        for (main, candidate, said) in [
            (0, 601, "tokens: main not counted, candidate 601\n"),
            (812, 0, "tokens: main 812, candidate not counted\n"),
        ] {
            let tokens = json!({"tokens": {"main": main, "candidate": candidate}});
            let shown = decided(record(&[("gate.query", Some("one"), query(tokens))]));
            assert!(shown.contains(said), "{shown}");
        }
        // One that has its answer waits for none.
        let answered = decided(record(&[
            ("gate.started", Some("one"), started()),
            ("gate.query", Some("one"), query(json!({}))),
        ]));
        assert!(!answered.contains("no answer yet"), "{answered}");
        let none = "The gate has measured no candidate and made no case yet.\n";
        assert_eq!(decided(vec![]), none);
    }

    #[test]
    fn a_conversation_says_why_it_gave_no_other_case() {
        let digests = json!({"task": "t", "environment": "e", "verifier": "v"});
        let case = json!({"task": "t", "environment": "e", "verifier": "v", "plan": "p"});
        let tried = |of: &str, cases: usize, left_out: Value, not_set_up: Value| {
            let body = json!({
                "conversation": of, "head": 3, "with": "w", "cases": vec![case.clone(); cases],
                "left_out": left_out, "not_set_up": not_set_up,
            });
            ("gate.cases", None, body)
        };
        let no = json!([]);
        let said = decided(record(&[
            tried("c1", 0, json!([{"why": "gone"}]), no.clone()),
            tried(
                "c2",
                0,
                json!([{"why": "failed", "plugin": "a\u{1b}[2J\nb"}]),
                no.clone(),
            ),
            tried(
                "c3",
                0,
                json!([{"why": "budget", "plugin": "p"}]),
                no.clone(),
            ),
            tried("c4", 0, json!([{"why": "nothing"}]), no.clone()),
            tried(
                "c5",
                1,
                json!([{"why": "not_admitted"}, {"why": "not_admitted"}]),
                json!([digests]),
            ),
            // It went on, and was tried again.
            tried("c1", 2, no.clone(), no),
        ]));
        assert_eq!(
            said,
            "Cases\n\
             c2  no case, plugin `a\\x1b[2J\\nb` failed\n\
             c3  no case, plugin `p` needs more calls of the model than [budget] has\n\
             c4  no case, nothing that was made is a task with its check and an environment\n\
             c5  1 case, 2 not admitted, 1 could not be set up\n\
             c1  2 cases\n"
        );
    }

    #[test]
    fn the_list_says_how_often_main_moved_under_a_candidate_in_any_state() {
        use CandState::*;
        for (state, why, n, said) in [
            (Draft, None, 0, "draft"),
            (Superseded, None, 0, "superseded"),
            (Superseded, None, 2, "superseded 2 times"),
            (Draft, None, 3, "superseded 3 times, draft"),
            (Rejected, Some("it x"), 0, "rejected: it x"),
            (
                Rejected,
                Some("it x"),
                3,
                "superseded 3 times, rejected: it x",
            ),
            (RolledBack, None, 0, "rolled-back"),
        ] {
            assert_eq!(listed(state, why, n), said);
        }
    }
}
