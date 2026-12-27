//! The page of versions: the graph of the commits and the candidates.

use std::collections::BTreeMap;

use tui::buffer::spans;
use tui::draw::one_row;
use tui::ratatui::buffer::Buffer;
use tui::ratatui::layout::{Constraint, Layout, Rect};
use tui::ratatui::style::Modifier;
use tui::ratatui::text::Line;
use tui::{Spans, Style};
use versions::{FileChange, Version, Versions};

use super::home::{HIGH, HOME};
use super::list::{
    Item, List, command, count, day, framed, in_sight, line, noted, scrollbar, short, title,
    wrapped,
};
use super::{Control, Focus, Page};
use crate::graph;
use crate::graph::{Node, ROWS};
use crate::overview::{Agent, Candidate, Changes};
use crate::text::{clean_line, home_short};

/// The rows of the window with what the chosen one changed.
const WINDOW: u16 = 8;

/// What is in the graph of the versions, from the top.
pub(super) enum Shown<'a> {
    Commit(&'a Version),
    Changes(&'a Changes),
}

/// The colours of the lines of the graph: that of `main`, then the forks.
const LINES: [Style; 5] = [
    Style::Rgb(97, 175, 239),
    Style::Ask,
    Style::Code,
    Style::You,
    Style::Math,
];

impl Control {
    /// The commits of the agent, each beside its place in the graph.
    pub(super) fn graph(&self, agent: &Agent) -> Vec<Item> {
        let shown = shown(agent);
        let dirs: Vec<String> = agent.changes.iter().map(Changes::id).collect();
        let mut dirs = dirs.iter();
        let nodes: Vec<Node> = shown
            .iter()
            .map(|shown| match shown {
                Shown::Commit(v) => Node {
                    id: &v.commit.0,
                    parents: v.parents.iter().map(|p| p.0.as_str()).collect(),
                    open: false,
                },
                Shown::Changes(c) => Node {
                    id: dirs.next().map_or("", String::as_str),
                    parents: vec![&c.on.0],
                    open: true,
                },
            })
            .collect();
        let main = agent.versions.first().map_or("", |v| &v.commit.0);
        let drawn = graph::draw(&nodes, main);
        let items = shown.iter().zip(drawn);
        let item = |(shown, drawn): (&Shown, [Vec<graph::Piece>; ROWS])| {
            let mut item = match shown {
                Shown::Commit(v) => self.commit(agent, v),
                Shown::Changes(c) => {
                    let of = |cand: &&Candidate| cand.dir.as_ref() == Some(&c.dir);
                    let on = match agent.candidates.iter().find(of) {
                        Some(cand) => format!("cand/{}", cand.id),
                        None => "the source".into(),
                    };
                    let name = format!("Not committed in {}", clean_line(&on));
                    Item::new(name, Vec::new())
                }
            };
            item.graph = drawn.map(|row| {
                let piece = |(lane, c): (usize, char)| (LINES[lane % LINES.len()], c.into());
                row.into_iter().map(piece).collect()
            });
            item
        };
        items.map(item).collect()
    }

    /// A commit in the graph: its message, and the branches it is the last of.
    fn commit(&self, agent: &Agent, v: &Version) -> Item {
        let mut about: Spans = Vec::new();
        let mut say = |style, text: String| {
            about.push((
                Style::Dim,
                if about.is_empty() { "  " } else { " · " }.into(),
            ));
            about.push((style, text));
        };
        if v.commit == agent.live {
            say(Style::Math, "live".into());
        }
        for branch in &v.branches {
            match agent.candidate(branch) {
                None if branch == "main" => say(LINES[0], "main".into()),
                None => say(Style::Ask, clean_line(branch)),
                Some(c) => {
                    let style = match c.rejected {
                        Some(_) => Style::Error,
                        None => Style::Ask,
                    };
                    say(style, format!("{} {}", clean_line(branch), c.state));
                }
            }
        }
        Item::new(clean_line(&v.subject), about)
    }

    /// The graph, and under it a small window with what the chosen one
    /// changed, in the middle of the screen, and the keys in its last row.
    pub(super) fn draw_versions(&mut self, buffer: &mut Buffer) {
        self.choose(|n| n);
        self.load();
        if self.open.is_none() {
            self.focus = Focus::Page;
        }
        let all = buffer.area;
        let width = all.width.min(HOME);
        let x = all.x + (all.width - width) / 2;
        let [body, keys] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)])
            .areas(Rect::new(x, all.y, width, all.height));
        let list = self.items();
        let note = list.note.clone().map_or(0, |note| {
            1 + wrapped(&vec![note], width.saturating_sub(2)).len()
        });
        // The name and an empty row, the graph in its frame, and the window: no
        // higher than the home page.
        let room = body.height.min(HIGH).saturating_sub(2);
        let window = WINDOW.min(room / 2);
        let high = (2 + note + (list.items.len() * ROWS).saturating_sub(1)).max(3);
        let high = (room - window).min(high.try_into().unwrap_or(u16::MAX));
        let above = body.height.saturating_sub(2 + high + window) / 2;
        let [_, name, _, graph, pane, _] = Layout::vertical([
            Constraint::Length(above),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(high),
            Constraint::Length(window),
            Constraint::Min(0),
        ])
        .areas(body);
        self.bar(name, buffer);
        self.draw_graph(list, graph, buffer);
        self.draw_pane(pane, buffer);
        self.keys(Rect::new(all.x, keys.y, all.width, keys.height), buffer);
    }

    /// The commits, each beside its place in the graph, with a circle around
    /// that of the chosen one.
    fn draw_graph(&mut self, list: List, area: Rect, buffer: &mut Buffer) {
        let List { title, note, items } = list;
        let inner = framed(&title, !self.inside(), area, buffer);
        let inner = noted(note, inner, buffer);
        let chosen = self.chosen[Page::Versions as usize];
        let (top, fit) = in_sight(Some(chosen), self.top, items.len(), ROWS, inner);
        (self.list, self.top) = (inner, top);
        let width = usize::from(inner.width).saturating_sub(2);
        for (k, item) in items.iter().enumerate().skip(top).take(fit) {
            let y = inner.y + ((k - top) * ROWS) as u16;
            let mut graph = item.graph.clone();
            if k == chosen {
                for piece in &mut graph[0] {
                    match piece.1.as_str() {
                        "●" => *piece = (Style::You, "◉".into()),
                        "○" => *piece = (Style::You, "◎".into()),
                        _ => {}
                    }
                }
            }
            // At least half of the room is for the message.
            let graph = graph.map(|row| Line::from(line(&row)));
            let far = graph[0].width().min(width / 2);
            for (row, y) in graph.iter().zip(y..inner.bottom()) {
                buffer.set_line(inner.x + 1, y, row, far as u16);
            }
            if y >= inner.bottom() {
                break;
            }
            // Where the branches are is in sight, however long the message.
            let width = width - far;
            let about = one_row(&item.about, width / 2);
            let about = Line::from(spans(&about));
            let room = width.saturating_sub(about.width());
            let mut row = spans(&one_row(&vec![(Style::Plain, item.name.clone())], room));
            if k == chosen {
                for span in &mut row {
                    span.style = span.style.add_modifier(Modifier::BOLD);
                }
            }
            row.extend(about.spans);
            buffer.set_line(inner.x + 1 + far as u16, y, &Line::from(row), width as u16);
        }
        scrollbar(area, items.len(), top, fit, buffer);
    }

    /// What a commit changed, and what to do with it.
    pub(super) fn about_version(&self, agent: &Agent, v: &Version) -> Vec<Spans> {
        let mut facts = vec![short(&v.commit), day(v.at)];
        facts.extend(v.tags.iter().map(|tag| clean_line(tag)));
        match self.seen.ran_on(&v.commit).count() {
            0 => {}
            n => facts.push(format!("ran {}", count(n, "time"))),
        }
        for branch in v.branches.iter().filter(|b| *b != "main") {
            let (ahead, behind) = agent.apart(v);
            facts.push(format!(
                "{}: {ahead} ahead of main, {behind} behind",
                clean_line(branch)
            ));
        }
        let mut out = vec![vec![(Style::Dim, facts.join(" · "))]];
        let cands: Vec<&Candidate> = v
            .branches
            .iter()
            .filter_map(|b| agent.candidate(b))
            .collect();
        for why in cands.iter().filter_map(|c| c.rejected.as_ref()) {
            out.push(vec![(
                Style::Error,
                format!("rejected: {}", clean_line(why)),
            )]);
        }
        out.push(Vec::new());
        let source = self.source.as_deref().ok_or("HOME is not set".to_string());
        let changes = source.and_then(|source| {
            let changes = Versions::open(source).and_then(|s| s.changed_by(&v.commit));
            changes.map_err(|e| e.to_string())
        });
        match changes {
            Ok(files) if files.is_empty() => {
                out.push(vec![(Style::Dim, "No file changed.".into())])
            }
            Ok(files) => out.extend(changed(&files)),
            Err(e) => out.push(vec![(Style::Error, clean_line(&e))]),
        }
        out.push(Vec::new());
        out.push(command(&format!("eft run --version {}", short(&v.commit))));
        // Only a commit of main can be gone back to.
        if agent.versions.iter().any(|m| m.commit == v.commit) {
            out.push(command(&format!("eft rollback {}", short(&v.commit))));
        }
        for c in cands {
            out.push(command(&format!("eft cand submit {}", c.id)));
        }
        out
    }
}

/// What was changed, in the order of its names: a plugin is one, whatever its
/// files, and so is any other directory at the top.
pub(super) fn changed(files: &[FileChange]) -> Vec<Spans> {
    let mut all: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for file in files {
        let parts: Vec<&str> = file.path.split('/').collect();
        let what = match parts[..] {
            ["plugins", _] => file.path.clone(),
            ["plugins", plugin, _, ..] => format!("plugins/{plugin}"),
            [dir, _, ..] => dir.into(),
            _ => file.path.clone(),
        };
        let (n, added, removed) = all.entry(what).or_default();
        *n += 1;
        *added += file.added;
        *removed += file.removed;
    }
    let wide = |of: fn(&(usize, usize, usize)) -> usize| {
        let wide = all.values().map(|c| of(c).to_string().len() + 1);
        wide.max().unwrap_or(0)
    };
    let (adds, removes) = (wide(|c| c.1), wide(|c| c.2));
    let row = |(what, (n, added, removed)): (&String, &(usize, usize, usize))| {
        let mut row = vec![
            (Style::Math, format!("{:>adds$} ", format!("+{added}"))),
            (
                Style::Error,
                format!("{:>removes$}  ", format!("-{removed}")),
            ),
            (Style::Plain, clean_line(what)),
        ];
        if *n > 1 {
            row.push((Style::Dim, format!("  {}", count(*n, "file"))));
        }
        row
    };
    all.iter().map(row).collect()
}

impl Changes {
    /// A name of its own in the graph, which no commit has.
    pub(super) fn id(&self) -> String {
        format!("in {}", self.dir.display())
    }
}

impl Agent {
    /// The branches beside `main`.
    pub(super) fn forks(&self) -> impl Iterator<Item = &String> {
        let all = self.graph.iter().flat_map(|v| &v.branches);
        all.filter(|branch| *branch != "main")
    }

    /// The candidate whose branch this is.
    fn candidate(&self, branch: &str) -> Option<&Candidate> {
        let id = branch.strip_prefix("cand/")?;
        self.candidates.iter().find(|c| c.id == id)
    }

    /// How many commits `v` has that `main` does not, and the other way.
    fn apart(&self, v: &Version) -> (usize, usize) {
        let made_from =
            |v: &'_ Version| -> Vec<String> { v.parents.iter().map(|p| p.0.clone()).collect() };
        let all: Vec<(String, Vec<String>)> = self
            .graph
            .iter()
            .map(|v| (v.commit.0.clone(), made_from(v)))
            .collect();
        let parents = all
            .iter()
            .map(|(id, from)| (id.as_str(), from.iter().map(String::as_str).collect()))
            .collect();
        let main = self.versions.first().map_or("", |v| &v.commit.0);
        graph::apart(&parents, &v.commit.0, main)
    }
}

/// The commits of `agent`, the latest first, and what is not committed just
/// before the commit it was changed from.
pub(super) fn shown(agent: &Agent) -> Vec<Shown<'_>> {
    let mut all = Vec::new();
    for v in &agent.graph {
        let on = agent.changes.iter().filter(|c| c.on == v.commit);
        all.extend(on.map(Shown::Changes));
        all.push(Shown::Commit(v));
    }
    all
}

/// What changes that are not committed open on.
pub(super) fn about_changes(c: &Changes) -> Vec<Spans> {
    const FILES: usize = 30;
    let dir = home_short(&c.dir.display().to_string());
    let from = format!("on {} · in {dir}", short(&c.on));
    let mut out = vec![vec![(Style::Dim, from)], Vec::new()];
    let files = c.files.iter().take(FILES);
    out.extend(files.map(|file| vec![(Style::Plain, clean_line(file))]));
    if c.files.len() > FILES {
        let more = format!("… {} more", c.files.len() - FILES);
        out.push(vec![(Style::Dim, more)]);
    }
    out.push(Vec::new());
    out.push(title("To make a version of them"));
    out.push(command(&format!("cd {dir} && git add -A && git commit")));
    out
}
