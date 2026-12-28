//! How `--help` looks: in the colours of axolet's screen, also in what is
//! written after the options. Where there is no terminal, or `NO_COLOR` is
//! set, it is plain text.

use std::fmt::Write;

use clap::Command;
use clap::builder::styling::{Ansi256Color, RgbColor, Style, Styles};
use tui::Colors;
use tui::draw::{gradient, indexed};

/// The widest a line is.
pub const WIDTH: usize = 100;

/// The headings in what is written after the options.
const HEADINGS: [&str; 3] = ["Example:", "Examples:", "Exit codes:"];

/// The pinks of the axolotl's gills, for the headings, and of its eyelids,
/// for what you can type.
const HEADING: tui::Style = tui::Style::Rgb(214, 84, 128);
const LITERAL: tui::Style = tui::Style::Rgb(226, 136, 164);

/// `style` as clap takes it, in the colours the terminal has.
fn look(style: tui::Style) -> Style {
    let color = style.rgb().map(|(r, g, b)| match Colors::from_env() {
        Colors::True => RgbColor(r, g, b).into(),
        _ => Ansi256Color(indexed(r, g, b)).into(),
    });
    Style::new().fg_color(color)
}

pub fn styles() -> Styles {
    let (heading, literal) = (look(HEADING).bold(), look(LITERAL).bold());
    Styles::plain()
        .header(heading)
        .usage(heading)
        .literal(literal)
        .placeholder(look(tui::Style::Dim))
        .error(look(tui::Style::Error).bold())
        .valid(literal)
        .invalid(look(tui::Style::Ask))
}

/// `axolet`, with its name as on its screen, and colours in what comes after
/// the options of each command.
pub fn colored(command: Command) -> Command {
    let mut about = String::new();
    for (style, letter) in gradient("axolet") {
        let style = look(style).bold();
        about.push_str(&format!("{style}{letter}{style:#}"));
    }
    if let Some(what) = command.get_about() {
        about.push_str(&format!(": {what}"));
    }
    after(command.about(about))
}

/// `command`, and those under it, with colours in what comes after their
/// options.
fn after(command: Command) -> Command {
    let text = command
        .get_after_help()
        .map(|text| color(&text.to_string()));
    let command = match text {
        Some(text) => command.after_help(text),
        None => command,
    };
    command.mut_subcommands(after)
}

/// Colours the headings, the examples, the exit codes and what is in
/// backticks.
fn color(text: &str) -> String {
    let (heading, literal) = (look(HEADING).bold(), look(LITERAL).bold());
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
                write!(out, "  {literal}{code}{literal:#}  {}", quoted(means))
            }
            (Some(example), None) => write!(out, "  {literal}{example}{literal:#}"),
            (None, _) if HEADINGS.contains(&line) => {
                write!(out, "{heading}{line}{heading:#}")
            }
            (None, _) => write!(out, "{}", quoted(line)),
        };
    }
    out
}

/// Colours what is in backticks, which stay: without colours they are all
/// that sets it apart.
fn quoted(line: &str) -> String {
    let literal = look(LITERAL).bold();
    let mut out = String::new();
    for (k, part) in line.split('`').enumerate() {
        if k > 0 {
            out.push('`');
        }
        // Writing to a string never fails.
        let _ = match k % 2 {
            1 => write!(out, "{literal}{part}{literal:#}"),
            _ => write!(out, "{part}"),
        };
    }
    out
}
