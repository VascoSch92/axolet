//! Operator selections and the policy that governs the selected code.
//!
//! HEAD selects behavior. The accepted head supplies the trusted settings,
//! model endpoints and policy components, even during a rollback. The Git
//! repository and its metadata must be private to the operator.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};

use serde::{Deserialize, Serialize};
use types::{Commit, Timestamp};

use crate::gate::{MAIN, said};
use crate::{Error, Manifest, Versions};

/// A snapshot taken under the same lock as promotion and rollback.
/// Both IDs name immutable Git objects, never moving reference names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    /// The revision supplying messages, projections and tools.
    pub selected: Commit,
    /// The accepted revision supplying settings and policy artifacts.
    pub policy: Commit,
}

/// One operator decision in the selection journal. Each attempt starts
/// with a durable intent; a crash may leave an intent without a result.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRecord {
    pub at: Timestamp,
    pub actor: String,
    pub requested: String,
    pub before: Selection,
    pub after: Selection,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
enum Journal {
    Intent {
        at: Timestamp,
        actor: String,
        requested: String,
        before: Selection,
    },
    Result(SelectionRecord),
}

fn journal_error(e: impl std::fmt::Display) -> Error {
    Error::Ledger(format!("selection journal: {e}"))
}

fn append(journal: &mut File, line: &Journal) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec(line).map_err(journal_error)?;
    bytes.push(b'\n');
    journal.write_all(&bytes).map_err(journal_error)?;
    journal.sync_all().map_err(journal_error)
}

#[cfg(unix)]
fn actor() -> String {
    // SAFETY: geteuid has no preconditions. Neither the Git author nor
    // the environment is an authenticated identity.
    format!("uid:{}", unsafe { libc::geteuid() })
}

#[cfg(not(unix))]
fn actor() -> String {
    // No per-user attribution on this platform.
    "local-operator".into()
}

impl Versions {
    /// Serialize changes made by axolet. Direct Git writers must be
    /// excluded by the host while it is changing the source.
    pub(crate) fn selection_lock(&self) -> Result<File, Error> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.git_dir.join("axolet-selection.lock"))
            .map_err(journal_error)?;
        lock.lock().map_err(journal_error)?;
        Ok(lock)
    }

    fn current(&self) -> Result<Selection, Error> {
        Ok(Selection {
            selected: self.head()?,
            policy: self.resolve(MAIN)?,
        })
    }

    /// The selected behavior and its currently governing policy.
    pub fn selection(&self) -> Result<Selection, Error> {
        let _lock = self.selection_lock()?;
        self.current()
    }

    /// The configuration to run. A rollback cannot revive a removed
    /// tool binding or replace the current model adapter with an old one.
    /// Settings such as the store, default permissions, MCP endpoints
    /// and approval timeout come from the governing revision.
    pub fn selected_manifest(&self, selection: &Selection) -> Result<Manifest, Error> {
        let mut current = self.manifest(&selection.policy)?;
        if selection.selected != selection.policy {
            let earlier = self.manifest(&selection.selected)?;
            for name in &earlier.plugins.tools {
                if !current.plugins.tools.contains(name) {
                    return Err(Error::Manifest(format!(
                        "selected version needs tool {name} disabled by the current policy"
                    )));
                }
            }
            if earlier.model.adapter != current.model.adapter
                || earlier
                    .plugins
                    .models
                    .iter()
                    .any(|name| !current.plugins.models.contains(name))
            {
                return Err(Error::Manifest(
                    "selected version needs a different model adapter".into(),
                ));
            }
            current.plugins.models = earlier.plugins.models;
            current.plugins.messages = earlier.plugins.messages;
            current.plugins.context = earlier.plugins.context;
            current.plugins.tools = earlier.plugins.tools;
        }
        Ok(current)
    }

    /// A failed upgrade can fall back to the last running loop only
    /// when it still obeys the accepted policy. Compare the policy
    /// sources and their shared build inputs as well as the bindings.
    pub fn preserves_policy(&self, running: &Selection, policy: &Commit) -> Result<bool, Error> {
        // Loading can take long enough for another promotion to land.
        // Check the accepted head even if the attempted reload only
        // changed the selected behavior under the same policy.
        let _lock = self.selection_lock()?;
        if self.resolve(MAIN)? != *policy {
            return Ok(false);
        }
        if running.policy == *policy {
            return Ok(true);
        }
        let old = self.selected_manifest(running)?;
        let current = self.manifest(policy)?;
        if old.allow != current.allow
            || old.ask_ms != current.ask_ms
            || old.plugins.policies != current.plugins.policies
            || old.model != current.model
            || old.budget != current.budget
            || old.store != current.store
            || old
                .plugins
                .models
                .iter()
                .any(|name| !current.plugins.models.contains(name))
            || old
                .plugins
                .tools
                .iter()
                .any(|t| !current.plugins.tools.contains(t))
            || old.mcp != current.mcp
        {
            return Ok(false);
        }
        let unchanged = |path: &str| -> Result<bool, Error> {
            Ok(self.at(&running.policy, path)?.map(|o| o.id)
                == self.at(policy, path)?.map(|o| o.id))
        };
        for name in old.plugins.policies.into_iter().chain(old.plugins.models) {
            if !unchanged(&format!("plugins/{name}"))?
                || !unchanged(&format!("plugins/{name}.wasm"))?
            {
                return Ok(false);
            }
        }
        Ok(unchanged("wit")? && unchanged("rust-toolchain.toml")?)
    }

    /// Completed selection attempts in order. An incomplete or malformed
    /// record must be investigated rather than inferred from today's HEAD.
    pub fn selections(&self) -> Result<Vec<SelectionRecord>, Error> {
        let _lock = self.selection_lock()?;
        let file = match File::open(self.git_dir.join("axolet-selections.jsonl")) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(journal_error(e)),
        };
        let mut records = vec![];
        let mut pending = false;
        for line in BufReader::new(file).lines() {
            let entry =
                serde_json::from_str(&line.map_err(journal_error)?).map_err(journal_error)?;
            match entry {
                Journal::Intent { .. } if !pending => pending = true,
                Journal::Result(record) if pending => {
                    pending = false;
                    records.push(record);
                }
                _ => return Err(journal_error("unpaired entry")),
            }
        }
        if pending {
            return Err(journal_error("interrupted selection"));
        }
        Ok(records)
    }

    /// Selects an accepted revision without moving main or reverting its
    /// policy. A checkout takes effect on the next selected harness load.
    pub fn rollback(&self, rev: &str) -> Result<Commit, Error> {
        let _lock = self.selection_lock()?;
        let before = self.current()?;
        let mut journal = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.git_dir.join("axolet-selections.jsonl"))
            .map_err(journal_error)?;
        let at = crate::ledger::now();
        let actor = actor();
        append(
            &mut journal,
            &Journal::Intent {
                at,
                actor: actor.clone(),
                requested: rev.into(),
                before: before.clone(),
            },
        )?;
        let result = self.select(rev, &before.policy);
        let after = self.current()?;
        append(
            &mut journal,
            &Journal::Result(SelectionRecord {
                at,
                actor,
                requested: rev.into(),
                before,
                after,
                error: result.as_ref().err().map(ToString::to_string),
            }),
        )?;
        result
    }

    fn select(&self, rev: &str, main: &Commit) -> Result<Commit, Error> {
        let to = self.resolve(rev)?;
        if !self.before(&to, main)? {
            return Err(Error::Source(format!("{rev} is no commit that main has")));
        }
        self.selected_manifest(&Selection {
            selected: to.clone(),
            policy: main.clone(),
        })?;
        let mut checkout = self.tree();
        checkout.args(["checkout", "-q"]);
        if &to == main {
            checkout.arg("main");
        } else {
            checkout.args(["--detach", &to.0]);
        }
        said(checkout, "checkout")?;
        Ok(to)
    }
}
