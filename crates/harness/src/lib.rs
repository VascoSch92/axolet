//! The agent, without a UI: [`Harness`] and [`Conversation`].
//!
//! A [`Harness`] is one version of the agent: the plugins and settings that
//! its source, a git repo, holds at one commit. [`Harness::start`] and
//! [`Harness::resume`] give a [`Conversation`], a handle on one log: you
//! send it messages, answer its asks, stop it and watch it, and a worker
//! thread runs its turns with the built-in loop.
//!
//! # The source
//!
//! The source is `~/.axolet/source/` by default ([`default_source`]), as
//! `axolet init` makes it. Its plugins are crates, each at `plugins/<name>/`
//! and built into a WebAssembly component when a commit that binds it is
//! first loaded. A default plugin that is still as axolet ships it is not
//! built: axolet has its component ([`shipped`]). A plugin may also be a
//! component built beforehand and committed as `plugins/<name>.wasm`.
//! `axolet.toml`, at its root, names them and holds the settings:
//!
//! ```toml
//! ask_ms = 300000                # how long an ask waits for you; 5 minutes if left out
//! allow = "edits"                # what a new conversation does without asking you:
//!                                # ask (nothing, if left out), edits or all
//! store = "/home/me/logs"        # the log store; ~/.axolet/store if left out,
//!                                # and relative to the source if relative
//!
//! [plugins]                      # each name is the crate plugins/<name>/
//! messages = "context-basic"     # builds the messages the model sees
//! context = ["context-agents-md"]  # each adds text to the system prompt
//! policies = ["policy-base"]
//! tools = ["tool-fs", "tool-shell", "tool-fetch"]
//! models = ["model-http"]        # or "model-responses", OpenAI's Responses API
//!
//! [model]
//! adapter = "model-http"         # one of plugins.models
//! name = "gpt-oss:20b"           # the model's name at the provider
//! url = "http://localhost:11434/v1/chat/completions"  # optional: a server with the same API
//! max_tokens = 4096
//! context_tokens = 32000         # the token budget of the messages
//! effort = "high"                # optional: how hard the model reasons, by the provider's name
//!                                # (at OpenAI, use model-responses with it)
//! stream = false                 # optional: wait for each reply whole. By default a reply
//!                                # is asked for as a stream, and shown as it is written
//! key = { secret = "openai", header = "authorization", prefix = "Bearer " }  # optional
//!
//! [budget]                       # what one turn may spend
//! model_calls = 50
//! tokens = 200000                # optional, unlimited if left out
//! wall_ms = 600000               # optional, unlimited if left out
//!
//! [mcp.github]                   # optional: a remote MCP server, for the plugin tool-mcp
//! url = "https://api.githubcopilot.com/mcp/readonly"
//! about = "issues and pull requests"  # optional: when the agent should use it
//! key = "github"                 # optional: a secret, sent as "authorization: Bearer …",
//!                                # or { secret, header, prefix } as the model's
//! ```
//!
//! The model's key names a secret, never its value: the gateway resolves it
//! from the [`Secrets`](gateway::Secrets) given to [`Harness::load`], such
//! as [`FileSecrets`], which reads `~/.axolet/secrets.toml`. With no key, as
//! for a server on this machine, no header is added and no secret is read.
//! Everything is read from one commit of the source with the `git`
//! command, its `HEAD` unless [`Harness::load`] is given another, so
//! [`Harness::version`] names exactly what runs; a source that is not a
//! git repo is refused.

#[cfg(unix)]
mod compare;
mod contents;
mod conversation;
#[cfg(unix)]
pub mod env;
#[cfg(unix)]
mod fresh;
mod harness;
#[cfg(unix)]
mod index;
mod makers;
mod mcp;
#[cfg(unix)]
pub mod providers;
#[cfg(unix)]
mod sealed;
#[cfg(unix)]
mod secrets;
pub mod shipped;
mod skills;
mod snapshot;
mod trainer;

use std::fmt;
use std::io;
use std::path::PathBuf;

use types::{CallId, CandId, ConversationId};

pub use agent_loop::{Model, UserAnswer};
pub use contents::Contents;
pub use conversation::{Chunk, Conversation, Watch};
#[cfg(unix)]
pub use fresh::{
    Admission, Agent, Case, ExecutionPlan, Input, Limits, ProviderVersion, Report, Run, Runs,
};
pub use gateway::Pipe;
pub use harness::{
    ASK_MS, ConversationSpec, Harness, Vault, agent_store, answer, bump, default_source, delete,
    ledger, review, submit, tidy, unmatched_params, windows,
};
#[cfg(unix)]
pub use index::{Index, Sampler};
pub use kernel::{Exclusion, Grade};
pub use makers::Makers;
pub use mcp::mcp_tools;
#[cfg(unix)]
pub use sealed::{Cases, MAKING, gate_cases};
#[cfg(unix)]
pub use secrets::{FileSecrets, default_secrets};
pub use skills::{Skill, skills};
pub use trainer::{Tell, Trained, Tried, train};

#[derive(Debug)]
pub enum Error {
    /// The source can't be read: it is not a git repo, a name is no commit
    /// of it, or git failed.
    Source(String),
    /// `axolet.toml` is not valid.
    Manifest(String),
    /// `train.toml` is not valid.
    Recipe(String),
    /// The engine plugins run on could not start.
    Host(String),
    /// The plugin with this name failed to load.
    Plugin(String, host::LoadError),
    /// The plugin with this name is a crate, and it was not built.
    Build(String, String),
    /// The gate did not pass a candidate: which, and why.
    Rejected(CandId, versions::Rejected),
    /// The plugin with this name, which trains the agent, crashed.
    Trainer(String, String),
    /// The plugin with this name, which makes training artifacts, made
    /// nothing: why.
    Makes(String, String),
    /// The plugin with this name, which chooses what a search looks at, chose
    /// nothing that axolet takes: why.
    Samples(String, String),
    /// The model did not answer what trains the agent: why.
    Unanswered(String),
    /// This system has no sandbox for the build of what a search writes.
    Unconfined,
    /// The sandbox that axolet has for this system can't hold a build here:
    /// why.
    Sandbox(String),
    /// A fresh run may not start: which requirement is not met, or what
    /// does not fit. Nothing was opened.
    Refused(String),
    /// A fresh run goes on of the conversation that is to be deleted.
    Running,
    /// The conversation is deleted, but the workspace of a run that was
    /// stopped is still there: which, and why.
    Left(String),
    /// The ledger can't be read or written, or it refused a step.
    Ledger(String),
    /// A conversation makes no environment, or one that there is can't be
    /// run: why, and what to do.
    Environment(String),
    /// Another axolet is at the gate of training.
    GateBusy,
    /// The gate of training can't read a conversation of the store.
    GateUnread,
    /// The gate's cases or fresh runs failed. The words can have some of what is
    /// held back: they are for the owner alone, and not to be stored.
    Gate(Box<Error>),
    Log(event_log::Error),
    Loop(agent_loop::Error),
    Gateway(gateway::GatewayError),
    /// Another writer holds the conversation's lease.
    Leased,
    /// No conversation has this id.
    NotFound(ConversationId),
    /// Only a call that is asking takes an answer (V1).
    NotAsking(CallId),
    /// The arguments of this call are no longer kept, so it can't be
    /// decided again.
    ArgsGone(CallId),
    /// The workspace is not a directory.
    Workspace(PathBuf, io::Error),
    /// The files kept for a conversation can't be deleted.
    Snapshot(String),
    /// What was made from a conversation to train on can't be deleted.
    Artifacts(String),
    /// The secrets file can't be used. Never names a value.
    Secrets(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Source(why) => write!(f, "the source: {why}"),
            Error::Manifest(why) => write!(f, "axolet.toml: {why}"),
            Error::Recipe(why) => write!(f, "train.toml: {why}"),
            Error::Host(why) => write!(f, "the plugin host: {why}"),
            Error::Plugin(name, e) => {
                write!(f, "plugin `{name}`: {e}")?;
                let fresh = format!(
                    "put this axolet's plugins/{name}/ in the source in its place, as `axolet init` \
                     writes it, and commit"
                );
                match e {
                    host::LoadError::Export(x) if x == "build" => write!(
                        f,
                        "; it builds the messages: name it in plugins.messages, not plugins.context"
                    ),
                    host::LoadError::Export(x) if x == "files" || x == "view" => write!(
                        f,
                        "; it is a context plugin, or a build from before axolet built messages: \
                         name it in plugins.context, or {fresh}"
                    ),
                    host::LoadError::Import(_)
                    | host::LoadError::Export(_)
                    | host::LoadError::Mismatch(_) => {
                        write!(f, "; if it was built for another axolet, {fresh}")
                    }
                    _ => Ok(()),
                }
            }
            Error::Build(name, why) => write!(f, "plugin `{name}` was not built: {why}"),
            Error::Rejected(id, why) => write!(f, "candidate `{}`: {why}", id.0),
            Error::Trainer(name, why) => write!(f, "the plugin `{name}` crashed: {why}"),
            Error::Makes(name, why) => write!(f, "the plugin `{name}` made nothing: {why}"),
            Error::Samples(name, why) => write!(f, "the plugin `{name}` chose nothing: {why}"),
            Error::Unanswered(why) => write!(f, "the model did not answer: {why}"),
            Error::Unconfined => f.write_str(
                "training builds code that no one looked at, and axolet has no sandbox for a \
                 build on this system yet",
            ),
            Error::Sandbox(why) => write!(f, "nothing can be built here: {why}"),
            Error::Refused(why) => write!(f, "the run was refused: {why}"),
            Error::Running => {
                f.write_str("a fresh run of it still goes on; try again when it has ended")
            }
            Error::Left(why) => write!(
                f,
                "a workspace that a run left can't be removed, so remove it yourself: {why}"
            ),
            Error::Ledger(why) => write!(f, "the ledger: {why}"),
            Error::Environment(why) => f.write_str(why),
            Error::GateBusy => write!(f, "{}", train::Error::Busy),
            Error::GateUnread => write!(f, "{}", train::Error::Unread),
            Error::Gate(e) => write!(f, "{e}"),
            Error::Log(e) => write!(f, "log: {e}"),
            Error::Loop(e) => write!(f, "the loop: {e}"),
            Error::Gateway(e) => write!(f, "the gateway: {e}"),
            Error::Leased => f.write_str("the conversation is leased by another writer"),
            Error::NotFound(id) => write!(f, "no conversation `{}`", id.0),
            Error::NotAsking(call) => write!(f, "call `{}` is not asking", call.0),
            Error::ArgsGone(call) => {
                let id = &call.0;
                write!(
                    f,
                    "call `{id}` can't be decided again: its arguments are gone"
                )
            }
            Error::Workspace(path, e) => write!(f, "workspace {}: {e}", path.display()),
            Error::Snapshot(why) => write!(f, "the files it started from: {why}"),
            Error::Artifacts(why) => write!(f, "what was made from it to train on: {why}"),
            Error::Secrets(why) => write!(f, "secrets: {why}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Plugin(_, e) => Some(e),
            Error::Gate(e) => Some(e),
            Error::Log(e) => Some(e),
            Error::Loop(e) => Some(e),
            Error::Gateway(e) => Some(e),
            Error::Workspace(_, e) => Some(e),
            _ => None,
        }
    }
}

impl Error {
    /// The same, said of what is held back. The two that never tell any of it
    /// stay as they are.
    pub(crate) fn of_gate(self) -> Error {
        match self {
            e @ (Error::GateBusy | Error::GateUnread) => e,
            e => Error::Gate(Box::new(e)),
        }
    }
}

impl From<train::ArtifactError> for Error {
    fn from(e: train::ArtifactError) -> Self {
        Error::Artifacts(e.to_string())
    }
}

impl From<event_log::Error> for Error {
    fn from(e: event_log::Error) -> Self {
        match e {
            event_log::Error::Leased => Error::Leased,
            e => Error::Log(e),
        }
    }
}

impl From<agent_loop::Error> for Error {
    fn from(e: agent_loop::Error) -> Self {
        match e {
            agent_loop::Error::Log(e) => e.into(),
            e => Error::Loop(e),
        }
    }
}

impl From<versions::Error> for Error {
    fn from(e: versions::Error) -> Self {
        match e {
            versions::Error::Source(why) => Error::Source(why),
            versions::Error::Manifest(why) => Error::Manifest(why),
            versions::Error::Plugin(name, e) => Error::Plugin(name, e),
            versions::Error::Build(name, why) => Error::Build(name, why),
            versions::Error::Rejected(id, why) => Error::Rejected(id, why),
            versions::Error::Ledger(why) => Error::Ledger(why),
        }
    }
}

impl From<train::Error> for Error {
    fn from(e: train::Error) -> Self {
        match e {
            train::Error::Store(e) => e.into(),
            train::Error::Recipe(why) => Error::Recipe(why),
            train::Error::Args(call) => Error::ArgsGone(call),
            train::Error::Busy => Error::GateBusy,
            train::Error::Unread => Error::GateUnread,
        }
    }
}

impl From<gateway::GatewayError> for Error {
    fn from(e: gateway::GatewayError) -> Self {
        Error::Gateway(e)
    }
}
