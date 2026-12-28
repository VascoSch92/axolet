//! The `axolet` command-line interface.

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

#[cfg(unix)]
mod ask;
#[cfg(unix)]
mod axolotl;
#[cfg(unix)]
mod call;
mod cand_cli;
#[cfg(unix)]
mod control_cli;
#[cfg(unix)]
mod copy;
#[cfg(unix)]
mod ctrl_c;
#[cfg(unix)]
mod env_cli;
#[cfg(unix)]
mod graph;
mod help;
mod init;
#[cfg(unix)]
mod latex;
#[cfg(unix)]
mod lines;
mod list_cli;
mod log_cli;
#[cfg(unix)]
mod markdown;
#[cfg(unix)]
mod mcp_cli;
#[cfg(unix)]
mod names;
#[cfg(unix)]
mod overview;
#[cfg(unix)]
mod provider_cli;
#[cfg(unix)]
mod recent;
#[cfg(unix)]
mod rename;
#[cfg(unix)]
mod run_cli;
#[cfg(unix)]
mod secret_cli;
#[cfg(unix)]
mod settings;

mod skill;
#[cfg(unix)]
mod start;
#[cfg(unix)]
mod stats;
#[cfg(unix)]
mod story;
#[cfg(unix)]
mod stream;
#[cfg(unix)]
mod text;
#[cfg(unix)]
mod train_cli;
#[cfg(unix)]
mod view;

/// A plugin-based agent harness.
#[derive(Parser)]
#[command(
    name = "axolet",
    version,
    args_conflicts_with_subcommands = true,
    styles = help::styles(),
    max_term_width = help::WIDTH,
    after_help = "\
Examples:
  axolet
  axolet run 'Why does the build fail?'
  axolet log show conv_01JE7Q --inline-blobs

With no command, `axolet` opens its screen: your conversations, the data they
give, the versions of the agent and its plugins. The last row there says what
the keys do.

Exit codes:
  0  ok
  1  error
  2  usage error
  3  stopped by you: Ctrl-C left `axolet run`
  4  `axolet log verify` found the log broken

For help with a specific command, see: `axolet help <command>`."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// With no command: the store to show [default: ~/.axolet/store].
    #[arg(long, value_name = "DIR")]
    store: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Take what this axolet ships into the agent's source.
    Bump(cand_cli::BumpArgs),
    /// Make, check and remove candidates: changes to the agent.
    Cand(cand_cli::CandArgs),
    /// Make environments of conversations, and run the agent in them.
    #[cfg(unix)]
    Env(env_cli::EnvArgs),
    /// Make the agent's source, ~/.axolet/source, and the store.
    Init(init::InitArgs),
    /// List the conversations.
    List(list_cli::ListArgs),
    /// Show, verify and tail conversation logs.
    Log(log_cli::LogArgs),
    /// Add, list and remove MCP servers, whose tools the agent uses.
    #[cfg(unix)]
    Mcp(mcp_cli::McpArgs),
    /// Install, list and remove the programs that run environments elsewhere.
    #[cfg(unix)]
    Provider(provider_cli::ProviderArgs),
    /// Run an earlier version of the agent, or the latest again.
    Rollback(cand_cli::RollbackArgs),
    /// Chat with the agent in the terminal.
    #[cfg(unix)]
    Run(run_cli::RunArgs),
    /// Set, list and delete secrets.
    #[cfg(unix)]
    Secret(secret_cli::SecretArgs),
    /// Have the agent change itself, from what you allowed and denied.
    #[cfg(unix)]
    Train(train_cli::TrainArgs),
}

fn main() -> ExitCode {
    let matches = help::colored(Cli::command()).get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    // These two read a store that you name, and nothing in your home.
    let elsewhere = match &cli.command {
        Some(Command::List(args)) => args.store.is_some(),
        Some(Command::Log(args)) => args.store.is_some(),
        _ => false,
    };
    if let Some(why) = old_home().filter(|_| !elsewhere) {
        eprintln!("axolet: {why}");
        return ExitCode::FAILURE;
    }
    let Some(command) = cli.command else {
        return alone(cli.store);
    };
    match command {
        Command::Bump(args) => cand_cli::bump(args),
        Command::Cand(args) => cand_cli::run(args),
        #[cfg(unix)]
        Command::Env(args) => env_cli::run(args),
        Command::Init(args) => init::run(args),
        Command::List(args) => list_cli::run(args),
        Command::Log(args) => log_cli::run(args),
        #[cfg(unix)]
        Command::Mcp(args) => mcp_cli::run(args),
        #[cfg(unix)]
        Command::Provider(args) => provider_cli::run(args),
        Command::Rollback(args) => cand_cli::rollback(args),
        #[cfg(unix)]
        Command::Run(args) => run_cli::run(args),
        #[cfg(unix)]
        Command::Secret(args) => secret_cli::run(args),
        #[cfg(unix)]
        Command::Train(args) => train_cli::run(args),
    }
}

/// Why axolet does not start while there is a `~/.eft`. That is what its home
/// was called before, and nothing guards the keys there any more.
fn old_home() -> Option<&'static str> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let there = |name: &str| home.join(name).symlink_metadata().is_ok();
    match (there(".eft"), there(".axolet")) {
        (false, _) => None,
        (true, false) => Some(
            "eft is called axolet now, and your agent, its conversations and your keys are \
             still in ~/.eft. Close every eft that runs, and then move them:\n  \
             mv ~/.eft ~/.axolet",
        ),
        (true, true) => Some(
            "there is a ~/.axolet and a ~/.eft, which is what it was called before, and \
             axolet does not choose between two agents. Nothing was changed. Keep the one \
             that you want as ~/.axolet, and remove the other once you need nothing of it: \
             axolet no longer keeps the agent away from the keys in ~/.eft",
        ),
    }
}

/// `axolet` with no command: its screen, or its help where there is no
/// terminal to show it on.
fn alone(store: Option<PathBuf>) -> ExitCode {
    #[cfg(unix)]
    if store.is_some() || io::stdin().is_terminal() && io::stdout().is_terminal() {
        return control_cli::run(store);
    }
    let _ = store;
    eprint!("{}", Cli::command().render_help());
    ExitCode::from(2)
}
