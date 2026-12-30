//! Environments: a conversation made into a task that a version of the agent
//! can do again, with tests and a known fix if you give them (docs/17).
//!
//! [`Envs::start`] says what stands in the way, [`Envs::draft`] and
//! [`Draft::fix`] take your answers, [`Draft::tries`] shows what each test
//! prints, and [`Envs::make`] has the generators make the artifacts. Nothing
//! is written before that, and no model is asked. [`Envs::ready`] says what a
//! run may take, and [`Envs::run`] is the run.
//!
//! The tests, what they print and the fix are in the settings and the files of
//! the verifier alone. No run and no search reads either. It has all to be
//! looked at for secrets before it is written: no plugin and no registry looks
//! at settings.
//!
//! Without a `train.toml` the plugins are those that axolet ships, from the
//! source, and what runs is Docker, or Podman where that does not answer.

mod shown;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind::{NotADirectory, NotFound};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use event_log::{BlobStore, Content, JsonlStore, LocalBlobStore, LogStore};
use gateway::{Engine, External, File, Provider, Secrets};
use host::{CommandReport, GradingCommand};
use kernel::{Exclusion, Grade, Window};
use serde_json::{Value, json};
use train::{Access, Placed, ProviderName, Recipe, Record, Registry};
use types::{Allow, ArtifactKind, ArtifactRef, Body, Commit, ConversationId, Seq};
use versions::Versions;

use crate::Error;
use crate::contents::Contents;
use crate::fresh::{
    Agent, Case, ExecutionPlan, FilesFrom, Input, Limits, On, Run, Runs, clean, counts, git_in,
    may_hold_secret, provider, runs, try_check,
};
use crate::harness::{agent_store, now_ms, windows};
use crate::makers::Makers;
use crate::snapshot;
use crate::trainer::Asks;

pub use shown::{Check, Env, Is, RanIn, envs, files, left_out};

/// The generators that axolet ships and that take what you say here, with
/// what each makes.
const SHIPPED: [(ArtifactKind, &str); 3] = [
    (ArtifactKind::Environment, "env-snapshot"),
    (ArtifactKind::Task, "task-original"),
    (ArtifactKind::Verifier, "verify-tests"),
];

/// The most that a fix changes, with the tests' files, in bytes: a generator
/// has it in its memory.
const FIX: usize = 4 << 20;

/// How many digits an id has.
const ID: usize = 12;

/// The environments of the agent at a source.
pub struct Envs {
    source: PathBuf,
    root: PathBuf,
    secrets: Arc<dyn Secrets>,
    contents: Arc<Contents>,
    registry: Registry,
    /// The provider that you chose, in the place of Docker.
    installed: Option<External>,
}

/// A conversation that can become one.
pub struct Start {
    conversation: ConversationId,
    head: Seq,
    /// Its first message: the task.
    pub prompt: String,
    /// The directory it worked in.
    pub workspace: PathBuf,
    /// How many files or directories were not kept when it began.
    pub not_kept: u64,
    /// The files that a run can't have, each with why: leave them out.
    pub unfit: Vec<(String, String)>,
    files: Vec<File>,
    provider: ProviderName,
}

/// What an environment is made of, by your answers so far.
pub struct Draft {
    start: Start,
    leave_out: Vec<String>,
    /// The image, with its digest.
    pub runtime: String,
    limits: Limits,
    runs: Runs,
    fix: Option<Fix>,
    contents: Arc<Contents>,
}

struct Fix {
    patch: String,
    /// The files with it.
    fixed: Vec<File>,
    tests: Vec<File>,
}

/// A test: a command, and what it did on the files at the start and on those
/// of the fix.
pub struct Test {
    pub command: String,
    pub start: CommandReport,
    pub fixed: CommandReport,
}

/// An environment that there is.
pub struct Listed {
    pub id: String,
    /// `None` of one that is held back now, for the gate or the test.
    pub shown: Option<Shown>,
}

pub struct Shown {
    pub conversation: String,
    pub prompt: String,
    pub image: String,
    pub graded: bool,
    pub runs: usize,
}

/// One that can be run now, and what a run of it may take.
pub struct Ready {
    id: String,
    pub version: Commit,
    pub model: versions::ModelEntry,
    pub server: String,
    pub calls: u64,
    /// `None` is no limit.
    pub tokens: Option<u64>,
    pub seconds: u32,
    pub allow: Allow,
    runs: Runs,
    agent: Agent,
    what: What,
}

enum What {
    Graded(Box<Case>),
    /// With the task and the environment.
    Plain(Box<ExecutionPlan>, Input, Input),
}

/// An environment with what was made with it, by the same seed.
struct Made {
    window: Window,
    environment: ArtifactRef,
    task: ArtifactRef,
    verifier: Option<ArtifactRef>,
    runtime: String,
    from: Option<ArtifactRef>,
}

fn no<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Environment(why.into()))
}

fn held_back<T>(id: &str) -> Result<T, Error> {
    no(format!(
        "training holds `{id}` back now, to measure the agent on it: once you worked with what is \
         in it, it measures nothing. It can be used when newer conversations have taken its place"
    ))
}

fn id(environment: &ArtifactRef) -> String {
    let digest = &environment.digest.0;
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    format!("env_{}", &hex[..hex.len().min(ID)])
}

/// The runtime that an environment requires by its name, with a digest. One
/// that is made for training alone requires what a recipe calls something.
fn runtime(body: &Value) -> Option<String> {
    let mut requires = body["requires"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str);
    let runtime = requires.find(|name| name.starts_with("oci:"));
    runtime.map(str::to_string)
}

impl Envs {
    /// Those of the agent at `source`. `provider` is the name of one that you
    /// installed.
    pub fn open(
        source: &Path,
        secrets: Arc<dyn Secrets>,
        provider: Option<&str>,
    ) -> Result<Envs, Error> {
        let root = agent_store(source)?;
        let installed = provider.map(|name| crate::providers::find(name, &root, &*secrets));
        Ok(Envs {
            installed: installed.transpose()?,
            source: source.into(),
            registry: Registry::open(&root),
            root,
            contents: Arc::new(Contents::open(source, secrets.clone())?),
            secrets,
        })
    }

    /// Removes what an axolet left that was stopped, with the known fix that may
    /// be in it, and what this one could not. The error says what stays: the next
    /// workspace that is opened tries again. Of the providers that you installed
    /// only the one of these is asked.
    pub fn clean(&self) -> Result<(), Error> {
        let own = self.installed.as_ref().and_then(Provider::installed);
        clean(&self.root, &|name| own.is_some_and(|(own, _)| own == name))
    }

    /// The recipe as `main` has it now: you may commit one while axolet waits
    /// for an answer.
    fn recipe(&self) -> Result<Option<Recipe>, Error> {
        let versions = Versions::open(&self.source)?;
        let main = versions.resolve("refs/heads/main")?;
        let recipe = versions.recipe_text(&main)?;
        Ok(recipe.map(|text| Recipe::parse(&text)).transpose()?)
    }

    /// Where each conversation is now, and what may be read of them. Without a
    /// recipe nothing is held back.
    fn placed(&self) -> Result<(Vec<Placed>, Access), Error> {
        let record = Record::open(&self.root);
        let held = record.hold()?;
        let placed = match self.recipe()? {
            Some(_) => windows(&self.source)?,
            None => {
                let log = JsonlStore::new(&self.root);
                let mut all = Vec::new();
                for id in log.conversations()? {
                    let began = log.read(&id, 1, 1)?.first().map(|first| first.ts);
                    all.extend(began.map(|began| Placed {
                        id,
                        counts: false,
                        window: Window::Train,
                        began,
                    }));
                }
                all
            }
        };
        let access = Access::host(&held, &placed)?;
        Ok((placed, access))
    }

    /// Fails if training holds the conversation back now, or if there is none.
    fn may_use(&self, id: &ConversationId) -> Result<Access, Error> {
        let (placed, access) = self.placed()?;
        let placed = placed.iter().find(|p| p.id == *id);
        match placed.ok_or_else(|| Error::NotFound(id.clone()))?.window {
            Window::Train | Window::Dev => Ok(access),
            Window::Gate | Window::Test => held_back(&id.0),
        }
    }

    /// The generators that take what you say here: those of the recipe first.
    fn makers(&self) -> Result<Makers, Error> {
        let versions = Versions::open(&self.source)?;
        let main = versions.resolve("refs/heads/main")?;
        let old = |name: &str| {
            let why = format!(
                "the plugin `{name}` in your agent's source is of an axolet from before `axolet \
                 env`, and takes no settings. Run `axolet bump` once, which brings the new one"
            );
            Error::Environment(why)
        };
        let there = versions.installed(&main)?;
        let plugins = self.recipe()?.and_then(|r| r.plugins);
        let mut names = plugins.map_or(vec![], |plugins| plugins.generators);
        for (_, name) in SHIPPED {
            if !there.iter().any(|plugin| plugin.name == name) {
                return Err(old(name));
            }
            if !names.iter().any(|n| n == name) {
                names.push(name.into());
            }
        }
        // Never the model: they are told the answers.
        let secrets = Box::new(self.secrets.clone());
        let asks = Asks::of(&self.source, &versions, &main, secrets, 0)?;
        let all = [&[][..], &names];
        let contents = self.contents.clone();
        let makers = Makers::named(
            &self.source,
            Arc::new(asks),
            contents,
            all,
            &BTreeMap::new(),
        )?;
        match SHIPPED
            .iter()
            .find(|(kind, _)| makers.told(*kind).is_none())
        {
            None => Ok(makers),
            Some((_, name)) => Err(old(name)),
        }
    }

    /// What runs the containers: what the recipe says, or the first that
    /// answers.
    fn provider(&self) -> Result<ProviderName, Error> {
        if let Some(own) = &self.installed {
            own.version()?;
            return Ok(ProviderName::Installed);
        }
        let version = |name| provider(name, &runs(self.root.clone()), &self.source).version();
        if let Some(fresh) = self.recipe()?.and_then(|r| r.fresh) {
            version(fresh.provider)?;
            return Ok(fresh.provider);
        }
        let Err(docker) = version(ProviderName::Container) else {
            return Ok(ProviderName::Container);
        };
        let Err(podman) = version(ProviderName::Podman) else {
            return Ok(ProviderName::Podman);
        };
        no(format!(
            "an environment runs in containers, and neither Docker nor Podman answers: start one \
             of them. Docker: {docker}. Podman: {podman}"
        ))
    }

    /// What runs a task on `runtime`, as the recipe says if there is one. The
    /// agent may do all without a question where there is no recipe: it is in
    /// a container with no network.
    fn runs(&self, provider: ProviderName, runtime: &str) -> Result<Runs, Error> {
        let recipe = self.recipe()?;
        let recipe = recipe.as_ref();
        let fresh = recipe.and_then(|r| r.fresh.as_ref());
        let plugins = recipe.and_then(|r| r.plugins.as_ref());
        let fresh = train::Fresh {
            provider,
            hosts: vec![],
            secret_files: fresh.map_or(vec![], |f| f.secret_files.clone()),
            allow: fresh.map_or(Allow::All, |f| f.allow),
            runtimes: BTreeMap::from([(runtime.into(), vec![runtime.into()])]),
        };
        let resolver = plugins.and_then(|p| p.resolver.clone());
        let grader = plugins.and_then(|p| p.task_verifier.clone());
        Runs::with(
            &self.source,
            fresh,
            resolver.unwrap_or_else(|| "resolve-first".into()),
            Some(grader.unwrap_or_else(|| "grade-tests".into())),
            recipe.map_or(1, |r| r.gate.reproduce.get()),
            self.installed.clone(),
        )
    }

    /// The conversation `id`, if an environment can be made of it.
    pub fn start(&self, id: &ConversationId) -> Result<Start, Error> {
        self.may_use(id)?;
        self.makers()?;
        let log = JsonlStore::new(&self.root);
        let events = log.read(id, 1, u32::MAX)?;
        let other = |why: &str| no(format!("{why}. Take another conversation"));
        let Some(Body::ConversationStarted(began)) = events.first().map(|e| &e.body) else {
            return other("the log does not say how the conversation started");
        };
        let snapshot = began.snapshot.clone().unwrap_or_default();
        let Some(commit) = snapshot.commit else {
            let why = snapshot.error.unwrap_or("nothing says why".into());
            return other(&format!(
                "axolet did not keep the files that the conversation started from: {why}"
            ));
        };
        let message = events.iter().find_map(|e| match &e.body {
            Body::InputUser(input) => Some(&input.message.blob),
            _ => None,
        });
        let blobs = LocalBlobStore::new(&self.root);
        let prompt = match message.map(|message| blobs.get(message)).transpose()? {
            Some(Content::Present(text)) => String::from_utf8_lossy(&text).into_owned(),
            _ => String::new(),
        };
        if prompt.trim().is_empty() {
            return other("the conversation has no first message, or an empty one");
        }
        if let Some(what) = self.contents.text(&prompt) {
            return other(&format!("its first message has {what} in it"));
        }
        let gone = |e: snapshot::Lost| Error::Environment(e.into());
        let kept = snapshot::list(&self.root, &commit).map_err(gone)?;
        let data = snapshot::read(&self.root, &kept.iter().collect::<Vec<_>>()).map_err(gone)?;
        let (mut files, mut unfit) = (Vec::new(), Vec::new());
        for (kept, data) in kept.into_iter().zip(data) {
            let file = File {
                path: kept.path,
                data,
                executable: kept.executable,
                modified: None,
            };
            let why = self.unfit(&file, kept.link)?;
            unfit.extend(why.map(|why| (file.path.clone(), why)));
            files.push(file);
        }
        Ok(Start {
            conversation: id.clone(),
            head: events.len() as Seq,
            prompt,
            workspace: began.workspace.clone().into(),
            not_kept: snapshot.left_out,
            unfit,
            files,
            provider: self.provider()?,
        })
    }

    /// Why a file goes into no workspace and into no artifact, if so.
    fn unfit(&self, file: &File, link: bool) -> Result<Option<String>, Error> {
        let File { path, data, .. } = file;
        Ok(if link {
            Some(format!("`{path}` is a link, which a run can't have"))
        } else if may_hold_secret(path, self.contents.allowed()) {
            Some(format!("the name of `{path}` often holds secrets"))
        } else if self.registry.was_redacted(data)? {
            Some(format!("`{path}` was redacted"))
        } else {
            self.contents.file(path, data)
        })
    }

    /// An environment from `start` without the files in `leave_out`, on an
    /// image that is fetched if it is not here.
    pub fn draft(
        &self,
        mut start: Start,
        image: &str,
        [seconds, memory_mb]: [NonZeroU32; 2],
        leave_out: Vec<String>,
    ) -> Result<Draft, Error> {
        let settings = json!({"leave_out": leave_out}).to_string();
        let out = FilesFrom::of(&settings).map_err(Error::Environment)?;
        if let Some((_, why)) = start.unfit.iter().find(|(path, _)| !out.leaves(path)) {
            return no(format!("{why}. Leave it out"));
        }
        start.files.retain(|f| !out.leaves(&f.path));
        let runtime = match start.provider {
            ProviderName::Container => Engine::Docker.pin(image)?,
            ProviderName::Podman => Engine::Podman.pin(image)?,
            ProviderName::Fixture => {
                return no("train.toml has the provider `fixture`, which runs no program");
            }
            ProviderName::Installed => format!("oci:{image}"),
        };
        if self
            .installed
            .as_ref()
            .is_some_and(|own| !own.takes(&runtime))
        {
            return no(format!(
                "the image `{image}` has no digest, which a provider that you installed needs: \
                 name it as `<image>@sha256:<digest>`"
            ));
        }
        Ok(Draft {
            runs: self.runs(start.provider, &runtime)?,
            start,
            leave_out,
            runtime,
            limits: Limits { seconds, memory_mb },
            fix: None,
            contents: self.contents.clone(),
        })
    }

    /// Takes what is in `dir` as the known fix, and `tests` from there: files
    /// that a run may not change to pass. Returns what differs from the start,
    /// each path after `+`, `-` or `~`, and how many files are left out by
    /// their names or since they are none.
    pub fn fix(
        &self,
        draft: &mut Draft,
        dir: &Path,
        tests: &[String],
    ) -> Result<(Vec<String>, u64), Error> {
        let at = |why: String| Error::Environment(format!("{}: {why}", dir.display()));
        let dir = fs::canonicalize(dir).map_err(|e| at(e.to_string()))?;
        let out = FilesFrom::of(&json!({"leave_out": draft.leave_out}).to_string());
        let out = out.map_err(Error::Environment)?;
        let now = snapshot::now(&self.root, &dir, &|path| out.leaves(path));
        let (now, left_out) = now.map_err(at)?;
        let now: BTreeMap<_, _> = now
            .into_iter()
            .map(|(file, link)| (file.path.clone(), (file, link)))
            .collect();
        let before: HashMap<_, _> = draft.start.files.iter().map(|f| (&*f.path, f)).collect();

        let (mut changed, mut sides, mut size) = (Vec::new(), Vec::new(), 0);
        let mut side = |under: &str, file: &File| {
            size += file.data.len();
            sides.push(File {
                path: format!("{under}/{}", file.path),
                ..file.clone()
            });
        };
        for (path, (file, link)) in &now {
            let old = before.get(&**path);
            if old.is_some_and(|old| *old == file) {
                continue;
            }
            // Of what is kept back: nothing of it was written yet.
            if let Some(why) = self.unfit(file, *link)? {
                return no(format!("the fix: {why}. Leave it out"));
            }
            changed.push(format!("{} {path}", if old.is_some() { '~' } else { '+' }));
            side("b", file);
            old.into_iter().for_each(|old| side("a", old));
        }
        for file in draft
            .start
            .files
            .iter()
            .filter(|f| !now.contains_key(&f.path))
        {
            // It is not gone if git ignores it now, or can't read a directory.
            let there = fs::symlink_metadata(dir.join(&file.path)).map_err(|e| e.kind());
            if !matches!(there, Err(NotFound | NotADirectory)) {
                return no(format!(
                    "the fix: `{}` is there, and git ignores it or it can't be read. Leave it out",
                    file.path
                ));
            }
            changed.push(format!("- {}", file.path));
            side("a", file);
        }
        if changed.is_empty() {
            return no(format!(
                "{} is as the conversation started, so there is no fix in it. Name a directory \
                 with one, or make the environment without tests",
                dir.display()
            ));
        }
        let mut kept = Vec::new();
        for path in tests {
            // It was looked at above, or as a file of the start.
            let Some((file, _)) = now.get(path) else {
                return no(format!("there is no file `{path}` in {}", dir.display()));
            };
            if std::str::from_utf8(&file.data).is_err() {
                return no(format!("the test's file `{path}` is not UTF-8 text"));
            }
            size += file.data.len();
            kept.push(file.clone());
        }
        if size > FIX {
            return no(format!(
                "the fix changes more than {} MiB: leave out what is no part of it",
                FIX >> 20
            ));
        }

        let patch = draft.diff(&sides)?;
        let fixed = draft
            .runs
            .patched(draft.on(), &draft.start.files, patch.as_bytes());
        let fixed = fixed.map_err(|e| Error::Environment(format!("the fix: {e}")))?;
        draft.fix = Some(Fix {
            patch,
            fixed,
            tests: kept,
        });
        Ok((changed, left_out))
    }

    /// Makes it, with `tests` if there are any, and returns its id. They are
    /// tried as those of any case are, and all that is written is looked at for
    /// secrets, before the first of it is.
    pub fn make(&self, draft: Draft, tests: &[Test]) -> Result<String, Error> {
        let start = &draft.start;
        let settings = json!({
            "requires": [draft.runtime], "limits": draft.limits, "leave_out": draft.leave_out,
            "accept_omissions": true,
        });
        let mut check = None;
        if let (Some(fix), false) = (&draft.fix, tests.is_empty()) {
            let commands: Vec<_> = tests.iter().map(|test| test.command.clone()).collect();
            let prints: Vec<_> = tests.iter().map(prints).collect::<Result<_, Error>>()?;
            let grade = |files: &[File]| {
                let ran = draft.reports(files, &fix.tests, &commands)?;
                let right = |(i, ran): (usize, &CommandReport)| {
                    let same = ran.stdout == prints[i].as_bytes();
                    (name(i), ran.exit_code == Some(0) && same)
                };
                let checks: Vec<_> = ran.iter().enumerate().map(right).collect();
                let passed = checks.iter().all(|check| check.1);
                Ok(Grade { passed, checks })
            };
            let fixed = |patch: &[u8]| draft.runs.patched(draft.on(), &start.files, patch);
            let known = ("fix".into(), fix.patch.as_bytes());
            try_check(&start.files, known, &[], 2, &fixed, &grade).map_err(|e| {
                Error::Environment(format!(
                    "{e}. Each test has to print the same each time, one at least has to change \
                     with the fix, and one to stay"
                ))
            })?;
            let test = |(i, prints): (usize, &String)| {
                let argv = shell(&commands[i]);
                json!({"name": name(i), "argv": argv, "prints": prints})
            };
            let files = fix.tests.iter().map(|f| {
                let text = String::from_utf8_lossy(&f.data).into_owned();
                (f.path.clone(), Value::from(text))
            });
            check = Some(json!({
                "tests": prints.iter().enumerate().map(test).collect::<Vec<_>>(),
                "files": files.collect::<serde_json::Map<_, _>>(),
                "reference": fix.patch,
            }));
        }
        // Of the body that is made of them, which has the names of its fields too.
        let size = check.as_ref().map_or(0, |c| c["tests"].to_string().len());
        if size + 1024 > train::BODIES {
            return no(format!(
                "the tests print more than {} MiB together: have each print one answer",
                train::BODIES >> 20
            ));
        }
        for settings in [Some(&settings), check.as_ref()].into_iter().flatten() {
            if let (_, Some(what)) = self.contents.body(settings.to_string()) {
                return no(format!(
                    "{what} is in a test, in what one prints, in a path or in the fix, so nothing \
                     was made"
                ));
            }
        }

        // The conversation may be held back by now, or gone.
        let access = self.may_use(&start.conversation)?;
        let mut makers = self.makers()?;
        let from = self.registry.record(&start.conversation, 1, start.head)?;
        // It says which of them belong together, and that this is another one.
        // The environment is last: without it the others are never shown.
        let seed = now_ms();
        let needs = (ArtifactKind::Task, json!({"needs": []}));
        let task = makers.tell(&access, needs, &from, seed)?;
        if let Some(mut check) = check {
            let body = self.registry.get(&access, &task)?.body;
            let body: Value = serde_json::from_str(&body).unwrap_or_default();
            check["prompt"] = body["prompt"].clone();
            makers.tell(&access, (ArtifactKind::Verifier, check), &task, seed)?;
        }
        let settings = (ArtifactKind::Environment, settings);
        Ok(id(&makers.tell(&access, settings, &from, seed)?))
    }

    /// The environment with its task, and with its check if it has one: it is
    /// tried first.
    fn what(
        &self,
        access: &Access,
        runs: &Runs,
        [environment, task]: [&ArtifactRef; 2],
        verifier: Option<&ArtifactRef>,
    ) -> Result<What, Error> {
        let read = |r: &ArtifactRef| Input::stored(&self.registry, access, r);
        let (environment, task) = (read(environment)?, read(task)?);
        let plan = runs.plan(&environment)?;
        let Some(verifier) = verifier else {
            return Ok(What::Plain(plan.into(), task, environment));
        };
        let admission = runs.admit(&plan, &task, &environment, &read(verifier)?)?;
        let case = admission.case;
        let case = case.map_err(|e| Error::Environment(format!("its tests show nothing: {e}")))?;
        Ok(What::Graded(Box::new(case)))
    }

    /// All that there are, in the order that they were made in each window.
    fn all(&self, access: &Access) -> Result<Vec<Made>, Error> {
        use Window::*;
        let now = self.registry.now()?;
        let mut all = Vec::new();
        for window in [Train, Dev, Gate, Test] {
            for family in now.families(access, window) {
                let read = |r: ArtifactRef| {
                    let artifact = now.get(access, &r)?;
                    let seed = artifact.manifest.maker.as_ref().map(|maker| maker.seed);
                    Ok((r, seed, artifact))
                };
                let family = family.into_iter().map(read);
                let family = family.collect::<Result<Vec<_>, train::ArtifactError>>()?;
                for (environment, seed, artifact) in &family {
                    let body = serde_json::from_str(&artifact.body).unwrap_or_default();
                    let with = |kind| {
                        let mut of = family.iter().rev();
                        let with = of.find(|(r, of, _)| r.kind == kind && of == seed);
                        with.map(|(r, ..)| r.clone())
                    };
                    let runtime = runtime(&body).filter(|_| {
                        environment.kind == ArtifactKind::Environment && seed.is_some()
                    });
                    if let (Some(runtime), Some(task)) = (runtime, with(ArtifactKind::Task)) {
                        let mut parents = artifact.manifest.parents.iter();
                        all.push(Made {
                            window,
                            environment: environment.clone(),
                            task,
                            verifier: with(ArtifactKind::Verifier),
                            runtime,
                            from: parents.next().map(|p| p.artifact.clone()),
                        });
                    }
                }
            }
        }
        Ok(all)
    }

    pub fn list(&self) -> Result<Vec<Listed>, Error> {
        let (_, access) = self.placed()?;
        let counts = counts(&self.root)?;
        let listed = |made: Made| {
            let id = id(&made.environment);
            if made.window >= Window::Gate {
                return Ok(Listed { id, shown: None });
            }
            let task = self.registry.get(&access, &made.task)?.body;
            let task: Value = serde_json::from_str(&task).unwrap_or_default();
            let from = made.from.map(|from| self.registry.get(&access, &from));
            let from = from.transpose()?.and_then(|from| from.manifest.recorded);
            let image = made.runtime.strip_prefix("oci:").unwrap_or_default();
            let shown = Shown {
                conversation: from.map(|span| span.conversation.0).unwrap_or_default(),
                prompt: task["prompt"].as_str().unwrap_or_default().into(),
                image: image.into(),
                graded: made.verifier.is_some(),
                runs: counts.get(&made.environment.digest).copied().unwrap_or(0),
            };
            let shown = Some(shown);
            Ok(Listed { id, shown })
        };
        self.all(&access)?.into_iter().map(listed).collect()
    }

    /// The environment `named`, by the start of its id, if training does not
    /// hold it back now.
    fn made(&self, named: &str) -> Result<(Access, Made), Error> {
        let (_, access) = self.placed()?;
        let mut all = self.all(&access)?;
        all.retain(|made| id(&made.environment).starts_with(named));
        match (all.pop(), all.is_empty()) {
            (Some(made), true) if made.window >= Window::Gate => held_back(named),
            (Some(made), true) => Ok((access, made)),
            (None, _) => no(format!(
                "there is no environment `{named}`: see `axolet env list`"
            )),
            _ => no(format!("more than one environment starts with `{named}`")),
        }
    }

    /// The environment `named`, and what a run of the agent in it may take.
    /// Its tests are tried first. No model is asked.
    pub fn ready(&self, named: &str) -> Result<Ready, Error> {
        let (access, made) = self.made(named)?;
        let runs = self.runs(self.provider()?, &made.runtime)?;
        let agent = runs.agent(None, self.secrets.clone())?;
        let versions = Versions::open(&self.source)?;
        // Display the provider and budget of this exact prepared run.
        // HEAD may be pinned or may have moved since loading the agent.
        let version = agent.selection.selected.clone();
        let policy = &agent.selection.policy;
        let manifest = versions.manifest(policy)?;
        let secrets = Box::new(self.secrets.clone());
        let asks = Asks::of(&self.source, &versions, policy, secrets, 0)?;
        let of = [&made.environment, &made.task];
        let what = self.what(&access, &runs, of, made.verifier.as_ref())?;
        let seconds = match &what {
            What::Graded(case) => case.seconds() as u32,
            What::Plain(plan, ..) => plan.limits.seconds.get(),
        };
        Ok(Ready {
            id: id(&made.environment),
            version,
            server: asks.server().map_err(Error::Unanswered)?,
            model: manifest.model,
            calls: manifest.budget.model_calls,
            tokens: manifest.budget.tokens,
            seconds,
            allow: runs.allow(),
            runs,
            agent,
            what,
        })
    }
}

impl Envs {
    /// Runs the agent once, if training did not take the conversation since.
    /// The model is asked. What it did is in the store [`Ready::store`] names.
    pub fn run(&self, ready: &Ready) -> Result<Run, Error> {
        self.made(&ready.id)?;
        let Ready { runs, agent, .. } = ready;
        match &ready.what {
            What::Graded(case) => runs.measure(agent, case),
            What::Plain(plan, task, environment) => runs.run(agent, plan, task, environment),
        }
    }
}

impl Draft {
    fn on(&self) -> On<'_> {
        On {
            runtime: &self.runtime,
            limits: self.limits,
        }
    }

    /// The patch between the files below `a/` and those below `b/`.
    fn diff(&self, sides: &[File]) -> Result<String, Error> {
        let failed = |why: String| Error::Environment(format!("the fix: {why}"));
        let workspace = self.runs.here(&gateway::WorkspaceSpec {
            files: sides,
            ..self.on().spec()
        })?;
        let dir = Path::new(workspace.dir());
        for side in ["a", "b"] {
            fs::create_dir_all(dir.join(side)).map_err(|e| failed(e.to_string()))?;
        }
        let mut git = git_in(dir);
        git.args(["diff", "--no-index", "--no-prefix", "--no-renames"]);
        let out = git.args(["--binary", "--no-ext-diff", "a", "b"]).output();
        let out = out.map_err(|e| failed(format!("git: {e}")))?;
        // It is 1 if they differ.
        if out.status.code() != Some(1) {
            return Err(failed(String::from_utf8_lossy(&out.stderr).into_owned()));
        }
        String::from_utf8(out.stdout)
            .map_err(|_| failed("a file in it is not UTF-8 text: leave it out".into()))
    }

    /// What `commands` do, one after the other, on the files at the start and
    /// on those of the fix, each time in a new workspace.
    pub fn tries(&self, commands: &[String]) -> Result<Vec<Test>, Error> {
        let Some(fix) = &self.fix else {
            return no("tests need a known fix, to show that they can pass");
        };
        // Before they are sent anywhere.
        if let Some(what) = commands.iter().find_map(|c| self.contents.text(c)) {
            return no(format!("{what} is in a test, so nothing was made"));
        }
        let ran = |files: &[File]| {
            let ran = self.reports(files, &fix.tests, commands);
            ran.map_err(|e| Error::Environment(e.to_string()))
        };
        let both = ran(&self.start.files)?.into_iter().zip(ran(&fix.fixed)?);
        let test = |(command, (start, fixed)): (&String, _)| Test {
            command: command.clone(),
            start,
            fixed,
        };
        Ok(commands.iter().zip(both).map(test).collect())
    }

    fn reports(
        &self,
        files: &[File],
        tests: &[File],
        commands: &[String],
    ) -> Result<Vec<CommandReport>, Exclusion> {
        let command = |command: &String| GradingCommand {
            argv: shell(command),
            timeout_ms: u32::MAX,
        };
        let commands = commands.iter().map(command).collect();
        self.runs.reports(self.on(), tests, Some(files), commands)
    }
}

fn shell(command: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), command.into()]
}

/// A search sees the name of a test, so it says nothing of it.
fn name(i: usize) -> String {
    format!("test {}", i + 1)
}

/// What a test prints with the fix, if that can be an answer.
fn prints(test: &Test) -> Result<String, Error> {
    match String::from_utf8(test.fixed.stdout.clone()) {
        Ok(text) if !text.trim().is_empty() => Ok(text),
        _ => no(format!(
            "`{}` prints no text with the known fix: have it print what the program computes",
            test.command
        )),
    }
}

impl Ready {
    pub fn graded(&self) -> bool {
        matches!(self.what, What::Graded(_))
    }

    /// Where the log of the run `id` is.
    pub fn store(&self, id: &ConversationId) -> PathBuf {
        self.runs.store(id)
    }
}
