//! `axolet provider`: the programs that open the workspaces of `axolet env`
//! somewhere else.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use harness::providers::{Offered, installed, uninstall};

use crate::cand_cli::done;
use crate::env_cli::{agreed, said};
use crate::text::clean_line;

#[derive(Args)]
#[command(after_help = concat!(
    "Examples:\n",
    "  axolet provider install mine ./my-provider --secret my-service\n",
    "  axolet provider list\n",
    "  axolet provider rm mine\n\n",
    "A provider is a program that runs `axolet env` somewhere else than in Docker, as\n",
    "at a service. Name it there with --provider. Training uses none yet.",
))]
pub struct ProviderArgs {
    #[command(subcommand)]
    command: ProviderCommand,
}

#[derive(Subcommand)]
enum ProviderCommand {
    /// Install a program as a provider. It shows what it is, and asks you at
    /// the terminal. A program that changed has to be installed again.
    Install {
        /// What you call it.
        name: String,
        /// The program: one file, which is copied.
        program: PathBuf,
        /// A secret that it gets, by its name: see `axolet secret`.
        #[arg(long, value_name = "NAME")]
        secret: Vec<String>,
    },
    /// List the providers that you installed: name, digest and secrets.
    List,
    /// Remove one.
    Rm {
        /// The provider's name.
        name: String,
    },
}

pub fn run(args: ProviderArgs) -> ExitCode {
    done(match args.command {
        ProviderCommand::Install {
            name,
            program,
            secret,
        } => install(&name, &program, &secret),
        ProviderCommand::List => list(),
        ProviderCommand::Rm { name } => uninstall(&name).map_err(said).map(|left| {
            if let Some(left) = left {
                eprintln!("axolet: {left}");
            }
        }),
    })
}

/// Only what you type at a terminal is a yes: no flag is, and no pipe.
pub fn only_you(question: &str) -> Result<bool, String> {
    if !io::stdin().is_terminal() {
        return Err(format!("{question} Only you can say so, at a terminal"));
    }
    agreed(question)
}

fn install(name: &str, program: &Path, secrets: &[String]) -> Result<(), String> {
    let offered = Offered::read(program).map_err(said)?;
    let secrets_shown = match secrets {
        [] => "none".into(),
        all => all.join(", "),
    };
    println!("program  {}", clean_line(&offered.path.to_string_lossy()));
    println!("size     {} bytes", offered.program.len());
    println!("digest   {}", offered.digest);
    println!("secrets  {}", clean_line(&secrets_shown));
    println!(
        "It runs as you, with no sandbox, and can do all that you can. It gets the files of each\n\
         environment that you run with it. Install only what you trust."
    );
    if offered.program.starts_with(b"#!") {
        println!("It is a script, and the digest does not cover the program that runs it.");
    }
    println!(
        "The agent's file tools can't change it. A shell command that you allow could, as it could\n\
         your secrets.toml."
    );
    if !only_you(&format!("Install it as `{}`?", clean_line(name)))? {
        println!("Nothing was installed.");
        return Ok(());
    }
    let version = offered.install(name, secrets).map_err(said)?;
    println!("Installed {name} {version}. Use it: axolet env run <ID> --provider {name}");
    Ok(())
}

/// A closed stdout, as by `| head`, ends it quietly.
fn list() -> Result<(), String> {
    let mut out = io::stdout().lock();
    for own in installed().map_err(said)? {
        let secrets = own.secrets.join(" ");
        let line = clean_line(&format!("{}  {}  {secrets}", own.name, own.digest));
        match writeln!(out, "{}", line.trim_end()) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            written => written.map_err(|e| e.to_string())?,
        }
    }
    Ok(())
}
