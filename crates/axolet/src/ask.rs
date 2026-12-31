//! What an ask says of its call: as a question in the box, and as lines.

use std::path::{Component, Path};

use tui::{Question, Spans, Style};
use types::Allow;

use crate::call::{Action, Call, File, claims, command_line};
use crate::text::{clean, clean_line, home_short};

/// What an ask shows of a file's new content, at most.
const SHOWN_LINES: usize = 40;
const SHOWN_CHARS: usize = 4000;
/// The same in the box, which scrolls.
const BOX_LINES: usize = 1000;
const BOX_CHARS: usize = 100_000;

/// How much of a command its name shows, at most.
const NAMED_CHARS: usize = 60;

/// How many unchanged lines are shown around an edit.
const AROUND: usize = 3;

const ADDED: Style = Style::Rgb(152, 195, 121);
const REMOVED: Style = Style::Error;

/// What the box asks about `call`, of a conversation in `workspace`:
/// yes, yes to this and more from now on as `more` says, or no.
pub(crate) fn question(call: &Call, workspace: &str, more: Allow) -> Question {
    let short_path = |path: &str| clean_line(&short(path, workspace));
    let plain = |text: &str| lines(text, "", Style::Plain);
    let with_claims = |text: &str| {
        let mut about = plain(text);
        if let Some(c) = &call.claims {
            about.push(said(&claims(c)));
        }
        about
    };
    let fallback = || {
        let tool = clean_line(call.tool());
        let title = match call.action() {
            Action::Invalid => format!("Run {tool} with invalid arguments?"),
            _ => format!("Run {tool} with these arguments?"),
        };
        (title, with_claims(&call.shown_args()))
    };
    let mut place = workspace;
    let (title, mut about) = match call.action() {
        Action::Shell(s) => {
            place = &s.cwd;
            ("Run this command?".into(), plain(&clean(&s.command)))
        }
        Action::File(File::Write {
            path,
            content,
            version,
        }) => {
            let content = clean(content);
            let (what, mut about) = match version {
                None => ("Create", lines(&content, "+ ", ADDED)),
                Some(_) => {
                    let mut about = vec![said("All of it becomes:")];
                    about.extend(plain(&content));
                    ("Replace", about)
                }
            };
            if content.is_empty() {
                about = vec![said("An empty file.")];
            }
            (format!("{what} {}?", short_path(path)), about)
        }
        Action::File(File::Edit {
            path,
            old_text,
            new_text,
        }) => {
            let about = diff(&clean(old_text), &clean(new_text));
            (format!("Edit {}?", short_path(path)), about)
        }
        Action::File(File::Read { path, .. }) => {
            (format!("Read {}?", short_path(path)), Vec::new())
        }
        Action::File(File::ListDir { path }) => (format!("List {}?", short_path(path)), Vec::new()),
        Action::File(File::SearchText { path, text }) => (
            format!("Search {} for this text?", short_path(path)),
            plain(&clean_line(text)),
        ),
        // The whole URL: what it carries goes to that host. The host is the
        // one claimed, which the gateway holds the call to.
        Action::Fetch(f) => match host(call) {
            Some(host) => (
                format!("Fetch this from {}?", clean_line(host)),
                plain(&clean_line(&f.url)),
            ),
            None => fallback(),
        },
        Action::Delegate(d) => (
            "Give this task to a sub-agent?".into(),
            with_claims(&clean(&d.task)),
        ),
        Action::Unknown | Action::Invalid => fallback(),
    };
    if call.claims.is_none() {
        let text = "It does not say what it touches: it may be anything.";
        about.push(vec![(Style::Error, text.into())]);
    }
    let all = match more {
        Allow::Edits => "Yes, and don't ask again for files in this workspace",
        _ => "Yes, and run everything without asking",
    };
    Question {
        title,
        about,
        place: clean_line(&home_short(place)),
        choices: vec![
            (Some('y'), "Yes".into()),
            (None, all.into()),
            (Some('n'), "No".into()),
        ],
    }
}

/// The one host that `call` claims to read, if it claims nothing else.
fn host(call: &Call) -> Option<&str> {
    let claims = call.claims.as_ref()?;
    match &claims.reads[..] {
        [key] if claims.writes.is_empty() => key.strip_prefix("host:"),
        _ => None,
    }
}

/// `call` in a few words, once its question is gone.
pub(crate) fn named(call: &Call) -> String {
    match call.action() {
        Action::Shell(s) => command_line(&s.command, NAMED_CHARS),
        _ => call.summary(),
    }
}

/// `path` from `workspace` on, if it is surely in it.
fn short(path: &str, workspace: &str) -> String {
    let below = Path::new(path).strip_prefix(workspace).ok();
    let below = below.filter(|p| {
        let mut parts = p.components();
        !p.as_os_str().is_empty() && parts.all(|c| matches!(c, Component::Normal(_)))
    });
    below.map_or_else(|| home_short(path), |p| p.display().to_string())
}

/// What axolet says itself, and is not of the call.
fn said(text: &str) -> Spans {
    vec![(Style::Dim, text.into())]
}

/// Each line of `text` after `mark`.
fn lines(text: &str, mark: &str, style: Style) -> Vec<Spans> {
    let line = |line: &str| vec![(style, format!("{mark}{line}"))];
    shorten(text, BOX_LINES, BOX_CHARS)
        .lines()
        .map(line)
        .collect()
}

/// The lines of `old` that go and those of `new` that come, with a few of
/// those around them that stay.
fn diff(old: &str, new: &str) -> Vec<Spans> {
    // A line end added or taken away at the end is a line too.
    let split = |text: &str| -> Vec<String> {
        match text {
            "" => Vec::new(),
            text => text.split('\n').map(String::from).collect(),
        }
    };
    // With nothing on the other side, it ends no line.
    let (old, new) = match (old, new) {
        ("", new) => (Vec::new(), split(new.strip_suffix('\n').unwrap_or(new))),
        (old, "") => (split(old.strip_suffix('\n').unwrap_or(old)), Vec::new()),
        (old, new) => (split(old), split(new)),
    };
    let same = |(a, b): &(&String, &String)| a == b;
    let before = old.iter().zip(&new).take_while(same).count();
    let (old_rest, new_rest) = (&old[before..], &new[before..]);
    let both = old_rest.iter().rev().zip(new_rest.iter().rev());
    let after = both.take_while(same).count();
    let stays = |lines: &[String]| -> Vec<Spans> {
        lines
            .iter()
            .map(|line| said(&format!("  {line}")))
            .collect()
    };
    let changed = |lines: &[String], mark, style| match lines {
        [] => Vec::new(),
        lines => {
            // An empty line is one too.
            let line = |line: &String| vec![(style, format!("{mark}{line}"))];
            let mut out: Vec<Spans> = lines.iter().take(BOX_LINES).map(line).collect();
            if lines.len() > BOX_LINES {
                let left = lines.len() - BOX_LINES;
                out.push(vec![(style, format!("[cut here: {left} more lines]"))]);
            }
            out
        }
    };
    let mut out = stays(&old[before.saturating_sub(AROUND)..before]);
    out.extend(changed(&old_rest[..old_rest.len() - after], "- ", REMOVED));
    out.extend(changed(&new_rest[..new_rest.len() - after], "+ ", ADDED));
    let end = &old_rest[old_rest.len() - after..];
    // What comes after the last line end is no line.
    let end = end.strip_suffix(&[String::new()]).unwrap_or(end);
    out.extend(stays(&end[..end.len().min(AROUND)]));
    out
}

/// What an ask shows with lines: what would happen, in enough detail to
/// decide.
pub(crate) fn describe(call: &Call) -> String {
    let shorten = |text: &str| shorten(text, SHOWN_LINES, SHOWN_CHARS);
    let tool = clean_line(call.tool());
    let mut text = match call.action() {
        Action::Shell(s) => {
            format!(
                "ask: {tool} would run this command, in {}:\n{}",
                clean_line(&s.cwd),
                indent(&clean(&s.command))
            )
        }
        Action::File(File::Write {
            path,
            content,
            version,
        }) => {
            let over = match version {
                Some(version) => format!("replacing version {version}"),
                None => "a new file".into(),
            };
            format!(
                "ask: {tool} would write {}, {over}, {} bytes:\n{}",
                clean_line(path),
                content.len(),
                indent(&shorten(&clean(content)))
            )
        }
        Action::File(File::Edit {
            path,
            old_text,
            new_text,
        }) => {
            let text = |t: &str, what: &str| match t {
                "" => format!("{what} nothing\n"),
                t => format!("{what}:\n{}", indent(&shorten(&clean(t)))),
            };
            format!(
                "ask: {tool} would edit {}, {}{}",
                clean_line(path),
                text(old_text, "replacing"),
                text(new_text, "  with")
            )
        }
        Action::File(File::Read { path, .. }) => {
            format!("ask: {tool} would read {}\n", clean_line(path))
        }
        Action::File(File::ListDir { path }) => {
            format!("ask: {tool} would list {}\n", clean_line(path))
        }
        Action::File(File::SearchText { path, text }) => {
            format!(
                "ask: {tool} would search {} for this text:\n{}",
                clean_line(path),
                indent(&shorten(&clean_line(text)))
            )
        }
        Action::Fetch(f) => format!("ask: {tool} would fetch {}\n", clean_line(&f.url)),
        Action::Delegate(d) => format!(
            "ask: {tool} would give this task to a sub-agent:\n{}",
            indent(&shorten(&clean(&d.task)))
        ),
        Action::Unknown => format!(
            "ask: {tool} would run with these arguments:\n{}",
            indent(&shorten(&call.shown_args()))
        ),
        Action::Invalid => format!(
            "ask: {tool} has invalid arguments:\n{}",
            indent(&shorten(&call.shown_args()))
        ),
    };
    text.push_str(&match &call.claims {
        Some(c) => format!("  claims: {}\n", claims(c)),
        None => "  claims: none declared, so it may touch anything\n".into(),
    });
    text
}

/// Each line of `text`, indented, as untrusted text is shown.
fn indent(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        out.push_str("    ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// `text`, cut after a number of lines or characters, with a mark that says
/// how much was left out.
fn shorten(text: &str, most_lines: usize, most_chars: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = String::new();
    let mut shown = 0;
    for line in &lines {
        if shown == most_lines || kept.len() + line.len() > most_chars {
            break;
        }
        kept.push_str(line);
        kept.push('\n');
        shown += 1;
    }
    if shown < lines.len() {
        let left = text.len() - kept.len().min(text.len());
        kept.push_str(&format!(
            "[cut here: {} more lines, {left} more bytes, not shown]\n",
            lines.len() - shown
        ));
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_each_kind_of_ask_says() {
        use serde_json::{Value, json};
        use types::{Claims, Risk};
        let call = |tool: &str, args: String, claims: Option<Claims>| {
            let mut call = Call::new(tool, args);
            call.claims = claims;
            call
        };
        let fs = |args: Value| call("fs", args.to_string(), None);
        let long: String = (0..60).map(|k| format!("line {k}\n")).collect();
        let claimed = Claims {
            reads: vec!["fs:/app/a.txt".into()],
            writes: vec!["fs:/app/b.txt".into(), "net:\nexample.com".into()],
            risk: Risk::Reversible,
        };
        let cases = [
            (
                "shell",
                call(
                    "shell",
                    json!({"command": "ls -la\nwc -l a.txt", "cwd": "/app"}).to_string(),
                    None,
                ),
            ),
            (
                "a write of a new file",
                fs(json!({"op": "write_file", "path": "notes.md", "content": "# Notes\nfirst\n"})),
            ),
            (
                "a write replacing a version",
                fs(json!({"op": "write_file", "path": "notes.md", "content": "new", "version": 3})),
            ),
            (
                "a write with an invalid version",
                fs(json!({"op":"write_file", "path":"notes.md", "content":"new", "version":"3"})),
            ),
            (
                "a delegation",
                call("agent", json!({"task":"Check this."}).to_string(), Some(Claims {
                    reads: vec!["dir:/app/".into()],
                    writes: vec![],
                    risk: Risk::ReadOnly,
                })),
            ),
            (
                "an edit",
                fs(json!({"op": "edit_file", "path": "a.rs", "old_text": "let a = 1;", "new_text": "let a = 2;\nlet b = 3;"})),
            ),
            (
                "an edit with no old text",
                fs(json!({"op": "edit_file", "path": "a.rs", "old_text": "", "new_text": "fn main() {}"})),
            ),
            (
                "an edit with no new text",
                fs(json!({"op": "edit_file", "path": "a.rs", "old_text": "fn main() {}", "new_text": ""})),
            ),
            ("a read", fs(json!({"op": "read_file", "path": "src/main.rs"}))),
            ("a list", fs(json!({"op": "list_dir", "path": "src"}))),
            (
                "a search",
                fs(json!({"op": "search_text", "path": "src", "text": "fn main"})),
            ),
            (
                "a fetch",
                call(
                    "fetch",
                    json!({"url": "https://docs.rs/serde?q=a\nYes", "question": "How do I derive Serialize?"}).to_string(),
                    Some(Claims {
                        reads: vec!["host:docs.rs".into()],
                        writes: vec![],
                        risk: Risk::ReadOnly,
                    }),
                ),
            ),
            (
                "a fetch that claims more than its host",
                call(
                    "fetch",
                    json!({"url": "https://docs.rs/", "question": "What is here?"}).to_string(),
                    Some(Claims {
                        reads: vec!["host:docs.rs".into()],
                        writes: vec!["*".into()],
                        risk: Risk::ReadOnly,
                    }),
                ),
            ),
            (
                "an unknown tool",
                call("web", json!({"url": "https://example.com", "depth": 2}).to_string(), None),
            ),
            ("args that are not JSON", call("fs", "not json {".into(), None)),
            (
                "with claims",
                call("fs", json!({"op": "read_file", "path": "a.txt"}).to_string(), Some(claimed)),
            ),
            (
                "text that tries to take over the terminal",
                call(
                    "shell",
                    json!({"command": "printf '\x1b[2J\x1b]0;owned\x07'", "cwd": "/app\nask: fs would read x"}).to_string(),
                    None,
                ),
            ),
            (
                "a tool whose name takes over the terminal",
                call("web\x1b[2J", "{}".into(), None),
            ),
            (
                "a path with a newline and bidi characters",
                fs(json!({"op": "read_file", "path": "a\nask: fs would read b\u{202e}txt.exe"})),
            ),
            (
                "text long enough to be cut",
                fs(json!({"op": "write_file", "path": "long.txt", "content": long})),
            ),
        ];
        let all: Vec<String> = cases
            .iter()
            .map(|(name, call)| format!("── {name} ──\n{}", describe(call)))
            .collect();
        insta::assert_snapshot!(all.join("\n"));
        // The same calls in the box, its text by style.
        let all: Vec<String> = cases
            .iter()
            .map(|(name, call)| {
                let q = question(call, "/app", Allow::All);
                let mut out = format!("── {name} ──\n{} · in {}\n", q.title, q.place);
                for line in &q.about {
                    let text: String = line.iter().map(|(_, text)| text.as_str()).collect();
                    let style = line.first().map(|(style, _)| *style);
                    out.push_str(&format!("{text}    ({style:?})\n"));
                }
                out
            })
            .collect();
        insta::assert_snapshot!("what_the_box_asks", all.join("\n"));
    }

    #[test]
    fn an_edit_is_shown_as_what_changes_and_a_little_around_it() {
        let shown = |old: &str, new: &str| -> Vec<String> {
            let text = |line: &Spans| line.iter().map(|(_, t)| t.as_str()).collect();
            diff(old, new).iter().map(text).collect()
        };
        let old = "1\n2\n3\n4\nold\n5\n6\n7\n8\n";
        let new = "1\n2\n3\n4\nnew\nmore\n5\n6\n7\n8\n";
        let want = [
            "  2", "  3", "  4", "- old", "+ new", "+ more", "  5", "  6", "  7",
        ];
        assert_eq!(shown(old, new), want);
        // A line end alone is a change, and an empty line one that is seen.
        assert_eq!(shown("a", "a\n"), ["  a", "+ "]);
        assert_eq!(shown("a\n", "a\n\n"), ["  a", "  ", "+ "]);
        // All new, all gone, and the same line twice.
        assert_eq!(shown("", "a\nb"), ["+ a", "+ b"]);
        assert_eq!(shown("a\n", ""), ["- a"]);
        assert_eq!(shown("a\na\n", "a\n"), ["  a", "- a"]);
    }

    #[test]
    fn a_path_is_short_only_when_it_is_surely_in_the_workspace() {
        for (path, want) in [
            ("/app/src/main.rs", "src/main.rs"),
            ("src/main.rs", "src/main.rs"),
            ("/app/../etc/passwd", "/app/../etc/passwd"),
            ("/apple/a", "/apple/a"),
            ("/app", "/app"),
        ] {
            assert_eq!(short(path, "/app"), want);
        }
    }

    #[test]
    fn shorten_marks_what_it_leaves_out() {
        let long: String = (0..100).map(|k| format!("line {k}\n")).collect();
        let shorten = |text: &str| shorten(text, SHOWN_LINES, SHOWN_CHARS);
        let short = shorten(&long);
        assert_eq!(short.lines().count(), SHOWN_LINES + 1);
        assert!(
            short.ends_with("[cut here: 60 more lines, 480 more bytes, not shown]\n"),
            "{short}"
        );
        assert_eq!(shorten("a\nb\n"), "a\nb\n");
    }
}
