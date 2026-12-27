//! How `--help` looks: the colours of ruff and cargo, also in what is written
//! after the options. Where there is no terminal, or `NO_COLOR` is set, it
//! is plain text.

use std::fmt::Write;

use clap::Command;
use clap::builder::styling::{AnsiColor, Style, Styles};

/// The widest a line is.
pub const WIDTH: usize = 100;

/// The headings in what is written after the options.
const HEADINGS: [&str; 3] = ["Example:", "Examples:", "Exit codes:"];

const HEADING: Style = AnsiColor::Green.on_default().bold();
const LITERAL: Style = AnsiColor::Cyan.on_default().bold();

pub const STYLES: Styles = Styles::styled()
    .header(HEADING)
    .usage(HEADING)
    .literal(LITERAL)
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().bold())
    .valid(LITERAL)
    .invalid(AnsiColor::Yellow.on_default());

/// `command`, and those under it, with colours in what comes after their
/// options.
pub fn colored(command: Command) -> Command {
    let after = command
        .get_after_help()
        .map(|text| color(&text.to_string()));
    let command = match after {
        Some(text) => command.after_help(text),
        None => command,
    };
    command.mut_subcommands(colored)
}

/// Colours the headings, the examples, the exit codes and what is in
/// backticks.
fn color(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if !out.is_empty() {
            out.push('\n');
        }
        let indented = line.strip_prefix("  ");
        let code = indented.and_then(|l| l.split_once("  "));
        // Writing to a string never fails.
        let _ = match (indented, code) {
            (Some(_), Some((code, means))) => {
                write!(out, "  {LITERAL}{code}{LITERAL:#}  {}", quoted(means))
            }
            (Some(example), None) => write!(out, "  {LITERAL}{example}{LITERAL:#}"),
            (None, _) if HEADINGS.contains(&line) => {
                write!(out, "{HEADING}{line}{HEADING:#}")
            }
            (None, _) => write!(out, "{}", quoted(line)),
        };
    }
    out
}

/// Colours what is in backticks, which stay: without colours they are all
/// that sets it apart.
fn quoted(line: &str) -> String {
    let mut out = String::new();
    for (k, part) in line.split('`').enumerate() {
        if k > 0 {
            out.push('`');
        }
        // Writing to a string never fails.
        let _ = match k % 2 {
            1 => write!(out, "{LITERAL}{part}{LITERAL:#}"),
            _ => write!(out, "{part}"),
        };
    }
    out
}
