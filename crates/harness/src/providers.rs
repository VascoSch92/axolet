//! The providers that you installed: programs that open the workspaces of a run
//! somewhere else, for `axolet env` (docs/14).
//!
//! Each is a copy in `~/.axolet/providers/<name>`, with its hash and the names
//! of the secrets that it gets. It is started only while it is what was
//! installed. Nothing but [`Offered::install`] and [`uninstall`] changes one,
//! and no tool of the agent reads or writes there.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use gateway::{External, Provider, Secret, Secrets, clear_left, digest, workspaces};
use serde::{Deserialize, Serialize};
use train::ProviderName;

use crate::fresh::runs;
use crate::{Error, FileSecrets, agent_store, default_secrets, default_source};

const PROGRAM: &str = "program";
const RECORD: &str = "provider.toml";
/// Where one is until it has said that it can do what it has to: no name of one.
const NEW: &str = ".new";

/// A program that could be installed, as it was read.
pub struct Offered {
    pub path: PathBuf,
    pub digest: String,
    pub program: Vec<u8>,
}

/// One that is.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    #[serde(skip)]
    pub name: String,
    pub digest: String,
    /// The names of those that it gets.
    pub secrets: Vec<String>,
}

fn no<T>(why: impl Into<String>) -> Result<T, Error> {
    Err(Error::Environment(why.into()))
}

fn at(path: &Path, e: impl std::fmt::Display) -> Error {
    Error::Environment(format!("{}: {e}", path.display()))
}

fn home() -> Result<PathBuf, Error> {
    let source = default_source().map(|source| source.with_file_name("providers"));
    source.ok_or_else(|| Error::Environment("HOME is not set".into()))
}

/// Refuses what others could change.
fn yours(path: &Path) -> Result<(), Error> {
    let is = fs::metadata(path).map_err(|e| at(path, e))?;
    // SAFETY: it takes no pointer and can't fail.
    let you = unsafe { libc::geteuid() };
    if ![you, 0].contains(&is.uid()) || is.mode() & 0o022 != 0 {
        let why = "others can write there, and so choose what runs. Fix it with `chmod go-w`, or \
                   put the program in a directory of your own";
        return Err(at(path, why));
    }
    Ok(())
}

/// Where the workspaces of the provider `name` are, for the runs of `store`.
fn root(store: &Path, name: &str) -> PathBuf {
    runs(store.into()).join("workspaces").join(name)
}

impl Offered {
    pub fn read(path: &Path) -> Result<Offered, Error> {
        let path = fs::canonicalize(path).map_err(|e| at(path, e))?;
        if !path.is_file() {
            return Err(at(&path, "it is no file"));
        }
        yours(&path)?;
        yours(path.parent().unwrap_or(&path))?;
        let program = fs::read(&path).map_err(|e| at(&path, e))?;
        Ok(Offered {
            digest: digest(&program),
            path,
            program,
        })
    }

    /// Installs it as `name`, in the place of one that is called so, once it
    /// said that it can hold a run. Returns its version.
    pub fn install(&self, name: &str, secrets: &[String]) -> Result<String, Error> {
        check(name)?;
        if let Some(secret) = secrets.iter().find(|name| !FileSecrets::is_name(name)) {
            return no(format!("`{secret}` is no name of a secret"));
        }
        // What an axolet left that was stopped, the new one removes.
        idle(name)?;
        let own = FileSecrets::open(&default_secrets().unwrap_or_default())?;
        for of in secrets {
            own.resolve(of).map_or(Ok(()), |s| long(name, of, &s))?;
        }
        let home = home()?;
        let record = Installed {
            name: name.into(),
            digest: self.digest.clone(),
            secrets: secrets.into(),
        };
        let new = home.join(NEW);
        gone(&new)?;
        let made = || {
            let mut dir = DirBuilder::new();
            dir.recursive(true).mode(0o700).create(&new)?;
            let text = toml::to_string(&record).expect("a record is TOML");
            for (file, mode, data) in [
                (PROGRAM, 0o500, &self.program[..]),
                (RECORD, 0o400, text.as_bytes()),
            ] {
                let mut to = OpenOptions::new();
                let to = to.write(true).create_new(true).mode(mode);
                to.open(new.join(file))?.write_all(data)?;
            }
            Ok(())
        };
        made().map_err(|e: std::io::Error| at(&new, e))?;
        let version = record.external(&new, PathBuf::new(), vec![]).version();
        let version = version.map_err(|e| {
            let _ = gone(&new);
            Error::Environment(format!("it was not installed: {e}"))
        })?;
        let old = home.join(name);
        gone(&old)?;
        fs::rename(&new, &old).map_err(|e| at(&old, e))?;
        Ok(version)
    }
}

impl Installed {
    fn read(name: &str) -> Result<Installed, Error> {
        check(name)?;
        let home = home()?;
        let dir = home.join(name);
        let text = match fs::read_to_string(dir.join(RECORD)) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return no(format!(
                    "there is no provider `{name}`: see `axolet provider list`"
                ));
            }
            text => text.map_err(|e| at(&dir, e))?,
        };
        for path in [&home, &dir, &dir.join(RECORD)] {
            yours(path)?;
        }
        let record: Installed = toml::from_str(&text).map_err(|e| at(&dir.join(RECORD), e))?;
        let name = name.into();
        Ok(Installed { name, ..record })
    }

    fn external(&self, dir: &Path, root: PathBuf, secrets: Vec<(String, Secret)>) -> External {
        let (program, digest) = (dir.join(PROGRAM), self.digest.clone());
        External::new(&self.name, program, digest, secrets, root)
    }
}

/// Refuses a secret that could be a word: it is masked in what a test prints, so
/// it would change what the test compares.
fn long(name: &str, of: &str, secret: &Secret) -> Result<(), Error> {
    if secret.expose().len() < Secret::SHORTEST {
        let least = Secret::SHORTEST;
        return no(format!(
            "the secret `{of}` is too short for the provider `{name}`: it needs {least} bytes, \
             since axolet masks it in what the tests print"
        ));
    }
    Ok(())
}

/// The provider `name`, for the runs of the agent whose store is `store`.
pub(crate) fn find(name: &str, store: &Path, secrets: &dyn Secrets) -> Result<External, Error> {
    let own = Installed::read(name)?;
    let secret = |of: &String| match secrets.resolve(of) {
        Some(secret) => long(name, of, &secret).map(|()| (of.clone(), secret)),
        None => no(format!(
            "the provider `{name}` needs the secret `{of}`: axolet secret set {of}"
        )),
    };
    let told = own.secrets.iter().map(secret).collect::<Result<_, _>>()?;
    Ok(own.external(&home()?.join(name), root(store, name), told))
}

/// Removes what a stopped axolet left with the providers that you installed, of
/// the runs of `store`: the files here in any case, and the workspaces of those
/// that `asks` names. Returns an error for each that it can't, also if it then
/// gave up some.
pub(crate) fn clean(store: &Path, asks: &dyn Fn(&str) -> bool) -> Vec<String> {
    let all = fs::read_dir(root(store, ""))
        .into_iter()
        .flatten()
        .flatten();
    let names = all.filter_map(|e| e.file_name().into_string().ok());
    let own = names.filter(|name| check(name).is_ok());
    let clean = |name: String| -> Result<(), Error> {
        let root = root(store, &name);
        clear_left(&root, false)?;
        let none = || matches!(workspaces(&root), Ok([_, 0]));
        if !asks(&name) || none() {
            return Ok(());
        }
        let path = default_secrets().unwrap_or_default();
        let own = FileSecrets::open(&path).and_then(|secrets| find(&name, store, &secrets));
        let Err(e) = own.and_then(|own| Ok(own.clean()?)) else {
            return Ok(());
        };
        let names = clear_left(&root, true)?;
        if names.is_empty() {
            return Err(e);
        }
        no(format!(
            "{e}. Given up, since their time is over: {}. Look at the service of `{name}` \
             yourself: they may still be there",
            names.join(", ")
        ))
    };
    own.filter_map(|name| clean(name).err())
        .map(|e| e.to_string())
        .collect()
}

/// All of them, by name.
pub fn installed() -> Result<Vec<Installed>, Error> {
    let entries = match fs::read_dir(home()?) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        entries => entries.map_err(|e| at(&home().unwrap_or_default(), e))?,
    };
    let names = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok());
    let mut names: Vec<_> = names.filter(|name| check(name).is_ok()).collect();
    names.sort();
    names.iter().map(|name| Installed::read(name)).collect()
}

/// Removes the provider `name`, if none of its workspaces is left. Returns what
/// to say of those that were given up.
pub fn uninstall(name: &str) -> Result<Option<String>, Error> {
    Installed::read(name)?;
    let store = idle(name)?;
    let root = root(&store, name);
    let there = || workspaces(&root).map_err(|e| at(&root, e));
    let mut left = String::new();
    if there()? != [0, 0] {
        left = clean(&store, &|of| of == name).join("; ");
        if there()? != [0, 0] {
            return no(format!(
                "`{name}` stays, since what it opened could not be removed: {left}"
            ));
        }
    }
    // Where they were, and the link to it.
    if let Ok(to) = fs::read_link(&root) {
        gone(&to)?;
        fs::remove_file(&root).map_err(|e| at(&root, e))?;
    }
    gone(&home()?.join(name))?;
    Ok(Some(left).filter(|left| !left.is_empty()))
}

/// Fails if a workspace of `name` is open. Returns the store of your agent.
fn idle(name: &str) -> Result<PathBuf, Error> {
    let source = default_source().unwrap_or_default();
    let store = agent_store(&source)?;
    match workspaces(&root(&store, name)).map_err(|e| at(&store, e))? {
        [0, _] => Ok(store),
        _ => no(format!("a run with `{name}` goes on: wait for it")),
    }
}

/// Whether one may be called so.
fn check(name: &str) -> Result<(), Error> {
    if ProviderName::ALL.iter().any(|own| own.name() == name) {
        return no(format!("`{name}` is a provider that axolet has itself"));
    }
    // Some file systems tell no `a` from `A`.
    if name != name.to_lowercase() || !FileSecrets::is_name(name) || name.starts_with('.') {
        return no(format!(
            "`{name}` is no name of a provider: use small letters, digits, `-`, `_` and `.`"
        ));
    }
    Ok(())
}

fn gone(dir: &Path) -> Result<(), Error> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(at(dir, e)),
        _ => Ok(()),
    }
}
