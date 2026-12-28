//! What there is to see of the environments: only to look, so nothing is
//! written, no container is asked for and no agent reads any of it.

use gateway::Secret;
use types::{RunEnded, Timestamp};

use super::*;
use crate::fresh::{Ran, logs};

/// An environment that was made of a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Env {
    pub id: String,
    pub conversation: ConversationId,
    /// `None` while training holds it back, for the gate or the test.
    pub is: Option<Is>,
}

/// What one is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Is {
    /// The task: what the agent gets.
    pub prompt: String,
    /// The image, with its digest.
    pub image: String,
    pub seconds: u64,
    pub memory_mb: u64,
    /// The files and directories that a run does not get.
    pub leave_out: Vec<String>,
    /// Private, as their answers are: they are for you alone. With none, a run
    /// gets no grade.
    pub tests: Vec<Check>,
    /// The latest first.
    pub runs: Vec<RanIn>,
}

/// A test: a command, and what it prints if the program is right.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub command: String,
    pub prints: String,
}

/// A run of the agent in one. Its grade is not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RanIn {
    pub began: Timestamp,
    /// The version of the agent.
    pub version: Commit,
    /// The one that you installed, if it was not here.
    pub provider: Option<String>,
    /// `None` of one that goes on, or that was stopped with its axolet.
    pub ended: Option<RunEnded>,
}

/// Looks for no secret: nothing is written.
struct NoSecrets;

impl Secrets for NoSecrets {
    fn resolve(&self, _: &str) -> Option<Secret> {
        None
    }

    fn any_in(&self, _: &[u8]) -> bool {
        false
    }
}

/// The environments of the agent at `source`, the last that was made first.
/// While training is at work it is not known which it holds back, so none is
/// shown.
pub fn envs(source: &Path) -> Result<Vec<Env>, Error> {
    let root = agent_store(source)?;
    if !JsonlStore::registry(&root).exists(&ConversationId(event_log::REGISTRY.into()))? {
        return Ok(Vec::new());
    }
    // To wait for it takes long.
    if JsonlStore::gate(&root).held(&ConversationId(event_log::GATE.into()))? {
        return no("training is at work: they are shown once it is done");
    }
    let secrets: Arc<dyn Secrets> = Arc::new(NoSecrets);
    let envs = Envs {
        source: source.into(),
        registry: Registry::open(&root),
        contents: Arc::new(Contents::open(source, secrets.clone())?),
        root,
        secrets,
        installed: None,
    };
    let (_, access) = envs.placed()?;
    let mut runs = envs.ran()?;
    let shown = |made: Made| {
        let Some(from) = &made.from else {
            return Ok(None);
        };
        let from = envs.registry.get(&access, from)?.manifest.recorded;
        let Some(from) = from else {
            return Ok(None);
        };
        let of = runs.remove(&made.environment.digest).unwrap_or_default();
        let is = match made.window {
            Window::Gate | Window::Test => None,
            Window::Train | Window::Dev => Some(envs.is(&access, &made, of)?),
        };
        Ok(Some(Env {
            id: id(&made.environment),
            conversation: from.conversation,
            is,
        }))
    };
    let all = envs.all(&access)?.into_iter().rev().map(shown);
    all.filter_map(Result::transpose).collect()
}

/// The files that a conversation started from, each with its size, by its
/// snapshot in the store at `root`.
pub fn files(root: &Path, commit: &Commit) -> Result<Vec<(String, u64)>, String> {
    let all = snapshot::list(root, commit)?;
    Ok(all.into_iter().map(|f| (f.path, f.size)).collect())
}

/// Whether a run does not get the file at `path`, as `leave_out` says: files,
/// and directories with all that is in them.
pub fn left_out(leave_out: &[String], path: &str) -> bool {
    let within = |out: &String| {
        let rest = path.strip_prefix(out.as_str());
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    leave_out.iter().any(within)
}

impl Envs {
    fn is(&self, access: &Access, made: &Made, mut runs: Vec<RanIn>) -> Result<Is, Error> {
        let body = |r: &ArtifactRef| -> Result<Value, Error> {
            let body = self.registry.get(access, r)?.body;
            Ok(serde_json::from_str(&body).unwrap_or_default())
        };
        let (environment, task) = (body(&made.environment)?, body(&made.task)?);
        let check = made.verifier.as_ref().map(body).transpose()?;
        let check = check.unwrap_or_default();
        let list = |of: &Value| of.as_array().cloned().unwrap_or_default();
        let text = |of: &Value| of.as_str().unwrap_or_default().to_string();
        let texts = |of: &Value| list(of).iter().map(text).collect::<Vec<_>>();
        let test = |(argv, prints): (&Value, &Value)| Check {
            command: match &texts(argv)[..] {
                // As `shell` made it of what you said.
                [sh, c, command] if sh == "sh" && c == "-c" => command.clone(),
                argv => argv.join(" "),
            },
            prints: text(prints),
        };
        let (commands, prints) = (list(&check["commands"]), list(&check["prints"]));
        runs.sort_by_key(|run| std::cmp::Reverse(run.began));
        let image = made.runtime.strip_prefix("oci:").unwrap_or_default();
        Ok(Is {
            prompt: text(&task["prompt"]),
            image: image.into(),
            seconds: environment["limits"]["seconds"].as_u64().unwrap_or(0),
            memory_mb: environment["limits"]["memory_mb"].as_u64().unwrap_or(0),
            leave_out: texts(&environment["leave_out"]),
            tests: commands.iter().zip(&prints).map(test).collect(),
            runs,
        })
    }

    /// The runs, by the environment that each is of.
    fn ran(&self) -> Result<HashMap<types::Digest, Vec<RanIn>>, Error> {
        let mut all: HashMap<_, Vec<RanIn>> = HashMap::new();
        for ran in Ran::all(&self.root)? {
            // One that is deleted meanwhile, or damaged, says nothing.
            let events = ran.log.read(&ran.id, 1, u32::MAX).unwrap_or_default();
            let began = events.iter().find_map(|e| match &e.body {
                Body::RunStarted(run) => Some((e.ts, run.commit.clone(), &run.plan.blob)),
                _ => None,
            });
            let provider = began.as_ref().and_then(|(.., plan)| {
                let blobs = LocalBlobStore::new(logs(self.root.clone()).join(&ran.id.0));
                let Ok(Content::Present(plan)) = blobs.get(plan) else {
                    return None;
                };
                let plan: ExecutionPlan = serde_json::from_slice(&plan).ok()?;
                plan.provider.digest.map(|_| plan.provider.name)
            });
            let ended = events.iter().rev().find_map(|e| match &e.body {
                Body::RunEnded(ended) => Some(ended.clone()),
                _ => None,
            });
            let [_, of] = ran.of;
            all.entry(of)
                .or_default()
                .extend(began.map(|(began, version, _)| RanIn {
                    began,
                    version,
                    provider,
                    ended,
                }));
        }
        Ok(all)
    }
}
