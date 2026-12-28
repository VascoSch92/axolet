//! `axolet env`: a conversation made into an environment, in which the agent
//! can do its task again.

use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Subcommand};
use harness::FileSecrets;
use harness::env::{Envs, Ready, Test};
use types::{ConversationId, RunEnd};

use crate::cand_cli::{answer, done, line};
use crate::ctrl_c;
use crate::provider_cli;
use crate::run_cli::has_key;
use crate::text::{clean, clean_line, cut, took};

#[derive(Args)]
#[command(after_help = concat!(
    "Examples:\n",
    "  axolet env make conv_01JE7Q\n",
    "  axolet env list\n",
    "  axolet env run env_3f9a1c2e5b70\n\n",
    "An environment starts from the files that the conversation started from, in a\n",
    "container with no network. The agent gets the first message again. Tests are\n",
    "yours to give: with them a run is graded. It needs Docker or Podman, or a provider\n",
    "that you installed: see `axolet provider`.",
))]
pub struct EnvArgs {
    #[command(subcommand)]
    command: EnvCommand,
}

#[derive(Subcommand)]
enum EnvCommand {
    /// Make an environment of a conversation. It asks for what you don't say
    /// here, and no model.
    #[command(after_help = concat!(
        "Example:\n",
        "  axolet env make conv_01JE7Q --image python:3.13-slim \\\n",
        "    --test 'python3 -c \"from total import total; print(total([1, 2]))\"' \\\n",
        "    --test 'python3 -c \"from total import total; print(total([]))\"'\n\n",
        "A test prints what the program computes, and not whether that is right: the\n",
        "answer is what it prints with the known fix, to the byte. So a plain `pytest`,\n",
        "which prints how long it took, is none. One test at least has to change with the\n",
        "fix, and one has to stay as it was. The agent sees neither the tests nor the fix.",
    ))]
    Make(MakeArgs),
    /// Run the agent in an environment. It says what that may take, and asks.
    Run {
        /// The environment, or the start of its id.
        id: String,
        /// Run it without asking.
        #[arg(long)]
        yes: bool,
        /// Run it with this provider, which you installed. Its files are sent
        /// there: that is always asked.
        #[arg(long, value_name = "NAME")]
        provider: Option<String>,
    },
    /// List the environments: id, conversation, image, tests, runs and task.
    List,
}

#[derive(Args)]
struct MakeArgs {
    /// The conversation.
    conversation: String,
    /// The image of the container, with all that the task needs [default:
    /// python:3.13-slim].
    #[arg(long)]
    image: Option<String>,
    /// The most seconds that a run may take [default: 900].
    #[arg(long, value_name = "N")]
    seconds: Option<NonZeroU32>,
    /// The most memory of a command, in MiB [default: 2048].
    #[arg(long, value_name = "N")]
    memory: Option<NonZeroU32>,
    /// A file or directory that the agent does not get, as `a/b`.
    #[arg(long, value_name = "PATH")]
    leave_out: Vec<String>,
    /// The directory with the known fix [default: that of the conversation].
    #[arg(long, value_name = "DIR")]
    fixed: Option<PathBuf>,
    /// A test: a command for `sh`.
    #[arg(long, value_name = "COMMAND")]
    test: Vec<String>,
    /// A file of the tests, as it is with the fix: the agent's changes to it
    /// don't count.
    #[arg(long, value_name = "PATH")]
    test_file: Vec<String>,
    /// Try the tests with this provider, which you installed. The image needs
    /// its digest. The files are sent there: that is always asked.
    #[arg(long, value_name = "NAME")]
    provider: Option<String>,
    /// Ask nothing: take the defaults, and say yes. Without --test there are no
    /// tests.
    #[arg(long)]
    yes: bool,
}

const IMAGE: &str = "python:3.13-slim";
const SECONDS: NonZeroU32 = NonZeroU32::new(900).unwrap();
const MEMORY: NonZeroU32 = NonZeroU32::new(2048).unwrap();

/// How much is shown of what a test prints, and of a task.
const SHOWN: usize = 2000;
const TASK: usize = 60;

pub fn run(args: EnvArgs) -> ExitCode {
    // With what runs in a container, and the files of the fix there.
    if let Err(e) = ctrl_c::catch() {
        return done(Err(format!("Ctrl-C can't be caught: {e}")));
    }
    done(match args.command {
        EnvCommand::Make(args) => make(args),
        EnvCommand::Run { id, yes, provider } => {
            let provider = provider.as_deref();
            with(provider, |e, s| run_in((e, s), &id, yes, provider))
        }
        EnvCommand::List => with(None, |envs, _| list(envs)),
    })
}

pub(crate) fn said(e: harness::Error) -> String {
    clean(&e.to_string())
}

/// Does `what` with the environments. With a provider, if you name one and agree
/// that it gets the files.
fn with(
    provider: Option<&str>,
    what: impl FnOnce(&Envs, &FileSecrets) -> Result<(), String>,
) -> Result<(), String> {
    let source = harness::default_source().ok_or("HOME is not set")?;
    let path = harness::default_secrets().ok_or("HOME is not set")?;
    let secrets = Arc::new(FileSecrets::open(&path).map_err(said)?);
    let envs = Envs::open(&source, secrets.clone(), provider).map_err(said)?;
    if let Some(name) = provider {
        println!(
            "The files leave this machine. `{name}` gets those that the conversation started from,\n\
             what the agent and the tests run there, and what that prints. With tests it also gets\n\
             their files, the expected answers and the known fix."
        );
        if !provider_cli::only_you(&format!("Send all that to `{name}`?"))? {
            return Err("nothing was sent".into());
        }
    }
    clean_up(&envs);
    let did = what(&envs, &secrets);
    clean_up(&envs);
    did
}

/// What can't be removed is said, and stands in the way of nothing.
fn clean_up(envs: &Envs) {
    if let Err(e) = envs.clean() {
        eprintln!("axolet: {}", said(e));
    }
}

const STOPPED: &str = "no answer: it was stopped there";

/// The answer to `question`, or `default` for an empty one.
fn ask(question: &str, default: &str) -> Result<String, String> {
    let line = match default {
        "" => line(&format!("{question}: "))?,
        default => line(&format!("{question} [{}]: ", clean_line(default)))?,
    };
    match line.trim() {
        _ if line.is_empty() => Err(STOPPED.into()),
        "" => Ok(default.into()),
        line => Ok(line.into()),
    }
}

/// Only a yes is one.
pub fn agreed(question: &str) -> Result<bool, String> {
    match &*answer(&format!("{question} [y/N]: "))? {
        "" => Err(STOPPED.into()),
        answer => Ok(["y", "yes"].contains(&&*answer.trim().to_lowercase())),
    }
}

fn number(question: &str, default: NonZeroU32) -> Result<NonZeroU32, String> {
    let answer = ask(question, &default.to_string())?;
    let wrong = |_| format!("`{}` is no such number", clean_line(&answer));
    answer.parse().map_err(wrong)
}

/// The names in an answer, which has commas between them.
fn names(answer: &str) -> Vec<String> {
    let all = answer.split(',').map(str::trim);
    all.filter(|n| !n.is_empty()).map(str::to_string).collect()
}

fn make(args: MakeArgs) -> Result<(), String> {
    if args.yes && args.test.is_empty() && (args.fixed.is_some() || !args.test_file.is_empty()) {
        return Err("--fixed and --test-file are for tests: give one with --test".into());
    }
    let provider = args.provider.clone();
    if let (Some(name), None) = (&provider, &args.image) {
        return Err(format!("`{name}` needs --image <image>@sha256:<digest>"));
    }
    with(provider.as_deref(), |envs, _| make_in(envs, args))
}

fn make_in(envs: &Envs, args: MakeArgs) -> Result<(), String> {
    let start = envs
        .start(&ConversationId(args.conversation))
        .map_err(said)?;
    let ask_for = !args.yes;
    println!("The task: {}", clean(&cut(&start.prompt, SHOWN)));
    if start.not_kept > 0 {
        println!(
            "{} files or directories were not kept when the conversation started, as names that \
             often hold secrets and other repos. The agent does not get them.",
            start.not_kept
        );
    }
    for (_, why) in &start.unfit {
        println!("It has to be left out: {}.", clean_line(why));
    }
    let image = match args.image {
        Some(image) => image,
        None if ask_for => ask("The image, with all that the task needs", IMAGE)?,
        None => IMAGE.into(),
    };
    let limit = |given, question, default| match given {
        Some(limit) => Ok(limit),
        None if ask_for => number(question, default),
        None => Ok(default),
    };
    let seconds = limit(args.seconds, "The most seconds of a run", SECONDS)?;
    let memory = limit(args.memory, "The most memory, in MiB", MEMORY)?;
    let leave_out = match args.leave_out {
        none if none.is_empty() && ask_for => {
            let unfit: Vec<_> = start.unfit.iter().map(|(path, _)| &**path).collect();
            names(&ask(
                "What to leave out, with commas between the paths",
                &unfit.join(", "),
            )?)
        }
        all => all,
    };
    let workspace = start.workspace.clone();
    let mut draft = envs
        .draft(start, &image, [seconds, memory], leave_out)
        .map_err(said)?;

    let mut tests = Vec::new();
    let asks_tests = ask_for && args.test.is_empty();
    if asks_tests || !args.test.is_empty() {
        let fixed = match args.fixed {
            None if ask_for => {
                let question = "The directory with a known fix, or `-` for no tests";
                let answer = ask(question, &workspace.to_string_lossy())?;
                (answer != "-").then(|| PathBuf::from(answer))
            }
            None => Some(workspace),
            fixed => fixed,
        };
        if let Some(fixed) = fixed {
            let files = match args.test_file {
                none if none.is_empty() && ask_for => names(&ask(
                    "Files of the tests in it, with commas between the paths, or none",
                    "",
                )?),
                all => all,
            };
            let (changed, left_out) = envs.fix(&mut draft, &fixed, &files).map_err(said)?;
            println!("What the fix changes:");
            for path in changed {
                println!("  {}", clean_line(&path));
            }
            if left_out > 0 {
                println!(
                    "{left_out} files or directories there are not looked at, by their names."
                );
            }
            if ask_for && !agreed("Is that the fix, and all of it?")? {
                return Err(
                    "no environment was made. Have the fix alone in a directory, name it \
                            with --fixed, or leave out what is no part of it"
                        .into(),
                );
            }
            let mut commands = args.test;
            loop {
                if !commands.is_empty() {
                    for test in draft.tries(&commands).map_err(said)? {
                        tests.extend(right(test, ask_for)?);
                    }
                }
                if !asks_tests {
                    break;
                }
                let command = ask("A test, or Enter if there is no other", "")?;
                if command.is_empty() {
                    break;
                }
                commands = vec![command];
            }
        } else if !args.test.is_empty() {
            return Err("a test needs a known fix".into());
        }
    }
    let id = envs.make(draft, &tests).map_err(said)?;
    match tests.len() {
        0 => println!("Made {id}. It has no tests, so a run of it gets no grade."),
        n => println!("Made {id}, with {n} tests."),
    }
    println!("Run the agent in it: axolet env run {id}");
    Ok(())
}

/// `test`, shown, if what it prints with the fix is right.
fn right(test: Test, ask_for: bool) -> Result<Option<Test>, String> {
    println!("{}", clean_line(&test.command));
    for (of, did) in [("at the start", &test.start), ("with the fix", &test.fixed)] {
        let end = match did.exit_code {
            Some(code) => format!("ends with {code}"),
            None => "does not end in time".into(),
        };
        println!("  {of} it {end}, and prints:");
        // What it says of an error helps where it fails.
        let both = match did.exit_code {
            Some(0) => did.stdout.clone(),
            _ => [&did.stdout[..], &did.stderr].concat(),
        };
        for line in cut(&String::from_utf8_lossy(&both), SHOWN).lines() {
            println!("    {}", clean_line(line));
        }
    }
    let right = !ask_for || agreed("Is what it prints with the fix right?")?;
    Ok(right.then_some(test))
}

fn list(envs: &Envs) -> Result<(), String> {
    let mut out = io::stdout().lock();
    for env in envs.list().map_err(said)? {
        let line = match env.shown {
            None => format!("{}  held back by training", env.id),
            Some(e) => {
                let tests = if e.graded { "tests" } else { "no tests" };
                let (image, _) = e.image.split_once('@').unwrap_or((&e.image, ""));
                let task = cut(&e.prompt, TASK);
                let (id, conversation) = (env.id, e.conversation);
                format!(
                    "{id}  {conversation}  {image}  {tests}  {} runs  {task}",
                    e.runs
                )
            }
        };
        match writeln!(out, "{}", clean_line(&line)) {
            // Stdout was closed, as by `| head`: not an error.
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            written => written.map_err(|e| e.to_string())?,
        }
    }
    Ok(())
}

fn run_in(
    (envs, secrets): (&Envs, &FileSecrets),
    id: &str,
    yes: bool,
    provider: Option<&str>,
) -> Result<(), String> {
    let ready = envs.ready(id).map_err(said)?;
    let key = ready.model.key.as_ref();
    has_key(key.map(|key| &*key.secret), secrets)?;
    tell(&ready, provider);
    if !yes && !agreed("Run it?")? {
        println!("Nothing was run, and no model was asked.");
        return Ok(());
    }
    let run = envs.run(&ready).map_err(said)?;
    let report = run.report;
    let why = report.why.as_deref().map(|why| format!(": {}", clean(why)));
    let why = why.unwrap_or_default();
    for (name, passed) in report.grade.iter().flat_map(|grade| &grade.checks) {
        let how = if *passed { "passed" } else { "failed" };
        println!("{}: {how}", clean_line(name));
    }
    match (&report.grade, report.end) {
        _ if report.outage => println!("The model gave no reply at the end, so it says little."),
        (_, RunEnd::SetupFailed) => return Err(format!("it could not be set up{why}")),
        (Some(grade), _) if grade.passed => println!("The agent passed."),
        (Some(_), _) => println!("The agent failed{why}."),
        (None, RunEnd::Ungraded) => {}
        (None, _) => println!("The agent is done. There is no grade: it has no tests."),
    }
    for says in run.workspace.iter().flat_map(|workspace| workspace.says()) {
        println!("Its workspace had {says}.");
    }
    if report.end == RunEnd::Limit {
        println!("It was stopped at a limit.");
    }
    let time = took(Duration::from_millis(report.wall_ms));
    match report.uncounted {
        true => println!("It took {time}. The model's server does not say how many tokens."),
        false => println!("It took {} tokens and {time}.", report.tokens),
    }
    if let Some(run) = &report.trajectory {
        let store = ready.store(run);
        println!(
            "What it did: axolet log show {} --store '{}'",
            run.0,
            store.display()
        );
    }
    match report.end {
        RunEnd::Ungraded => Err(format!("there is no grade{why}")),
        _ => Ok(()),
    }
}

/// What a run may take, before anything is sent.
fn tell(ready: &Ready, provider: Option<&str>) {
    let version = &ready.version.0;
    println!("version  {}", &version[..version.len().min(12)]);
    let (model, server) = (clean_line(&ready.model.name), clean_line(&ready.server));
    println!("model    {model} at {server}");
    let tokens = match ready.tokens {
        Some(tokens) => format!("{tokens} tokens, which the last call can go over"),
        None => "no limit of tokens".into(),
    };
    let (calls, seconds) = (ready.calls, ready.seconds);
    println!("at most  {calls} calls of the model, {tokens}, {seconds} s");
    let allow = ready.allow.name();
    let place = provider.map_or("a container".into(), |name| format!("`{name}`"));
    println!("allowed  {allow}, in {place} with no network");
    println!(
        "grade    {}",
        match ready.graded() {
            true => "by its tests",
            false => "none: it has no tests",
        }
    );
}
