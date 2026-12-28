//! What `--help` says for each command, as a snapshot: a change to a
//! command's flags or words shows up in review.

use std::process::Command;

#[test]
fn the_help_of_each_command() {
    let commands: [&[&str]; 35] = [
        &[],
        &["bump"],
        &["cand"],
        &["cand", "new"],
        &["cand", "list"],
        &["cand", "submit"],
        &["cand", "show"],
        &["cand", "gate"],
        &["cand", "review"],
        &["cand", "drop"],
        &["env"],
        &["env", "make"],
        &["env", "run"],
        &["env", "list"],
        &["init"],
        &["list"],
        &["log"],
        &["log", "show"],
        &["log", "verify"],
        &["log", "tail"],
        &["mcp"],
        &["mcp", "add"],
        &["mcp", "list"],
        &["mcp", "rm"],
        &["provider"],
        &["provider", "install"],
        &["provider", "list"],
        &["provider", "rm"],
        &["rollback"],
        &["run"],
        &["secret"],
        &["secret", "set"],
        &["secret", "list"],
        &["secret", "rm"],
        &["train"],
    ];
    let mut all = Vec::new();
    for args in commands {
        let out = Command::new(env!("CARGO_BIN_EXE_axolet"))
            .args(args)
            .arg("--help")
            .env_remove("COLUMNS")
            .env_remove("CLICOLOR_FORCE")
            .output()
            .unwrap();
        let line = ["axolet"]
            .iter()
            .chain(args.iter())
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(out.status.code(), Some(0), "{line:?}: {out:?}");
        assert!(out.stderr.is_empty(), "{line:?}: {out:?}");
        let help = String::from_utf8(out.stdout).unwrap();
        // Each command it lists is one of these too, so none is left out.
        let listed = help
            .lines()
            .skip_while(|l| *l != "Commands:")
            .skip(1)
            .take_while(|l| !l.is_empty())
            // What it does may go on in the next line, further in.
            .filter(|l| !l.starts_with("   "))
            .filter_map(|l| l.split_whitespace().next())
            .filter(|name| *name != "help");
        for name in listed {
            let sub: Vec<&str> = args.iter().copied().chain([name]).collect();
            assert!(commands.contains(&&sub[..]), "{sub:?} has no help here");
        }
        all.push(format!(
            "── {} --help ──\n{}",
            line.join(" "),
            help.trim_end()
        ));
    }
    insta::assert_snapshot!(all.join("\n\n"));
}

/// With colours, as in a terminal: those of axolet's screen, also in the text
/// after the options, with 24 bits where the terminal has them.
#[test]
fn the_help_has_colours() {
    for (colorterm, dark, light) in [
        ("truecolor", "38;2;214;84;128", "38;2;226;136;164"),
        ("", "38;5;168", "38;5;175"),
    ] {
        let help = |args: &[&str]| {
            let out = Command::new(env!("CARGO_BIN_EXE_axolet"))
                .args(args)
                .env("CLICOLOR_FORCE", "1")
                .env("COLORTERM", colorterm)
                .env_remove("NO_COLOR")
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let heading = |text: &str| format!("\x1b[1m\x1b[{dark}m{text}\x1b[0m");
        let literal = |text: &str| format!("\x1b[1m\x1b[{light}m{text}\x1b[0m");
        let shown = help(&["--help"]);
        for text in [
            // The first letter of its name.
            heading("a"),
            heading("Commands:"),
            heading("Examples:"),
            heading("Exit codes:"),
            literal("bump"),
            literal("axolet run 'Why does the build fail?'"),
            format!("  {}  usage error", literal("2")),
            format!("`{}`", literal("axolet help <command>")),
        ] {
            assert!(shown.contains(&text), "{text:?} is not in {shown:?}");
        }
        // A command's own help too, and a sentence that ends in a colon is
        // text.
        let shown = help(&["cand", "--help"]);
        assert!(shown.contains(&heading("Examples:")), "{shown:?}");
        assert!(shown.contains("only with your yes:\n"), "{shown:?}");
    }
}
