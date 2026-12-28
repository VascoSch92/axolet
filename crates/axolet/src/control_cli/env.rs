//! An env of the page of data, in parts: each on the left with what it is in
//! short, and all of the chosen one in a window on the right.

use std::time::Duration;

use harness::env::{Is, files, left_out};
use tui::buffer::spans;
use tui::draw::one_row;
use tui::keys::Key;
use tui::ratatui::buffer::Buffer;
use tui::ratatui::layout::Rect;
use tui::ratatui::style::Modifier;
use tui::ratatui::text::Line;
use tui::{Spans, Style};
use types::RunEnd;

use super::archive::task;
use super::data::{Datum, HELD};
use super::home::halves;
use super::list::{command, count, day, field, framed, short, title};
use super::{Control, Open, Page};
use crate::graph::ROWS;
use crate::overview::envs;
use crate::story::thousands;
use crate::text::{clean_line, home_short, took};

/// The most files that are listed.
const FILES: usize = 1000;

/// A part of an env.
pub(super) struct Part {
    pub(super) name: &'static str,
    /// What it is, in a few words.
    pub(super) short: String,
    pub(super) lines: Vec<Spans>,
}

/// An env, and which part of it is chosen.
pub(super) struct Parts {
    /// Its task, in a row.
    pub(super) name: String,
    /// There is one at least.
    pub(super) parts: Vec<Part>,
    pub(super) at: usize,
    /// The keys go to the window.
    pub(super) reading: bool,
    /// How many rows in the window are scrolled away.
    pub(super) top: usize,
}

impl Parts {
    pub(super) fn new(name: String, parts: Vec<Part>) -> Parts {
        Parts {
            name,
            parts,
            at: 0,
            reading: false,
            top: 0,
        }
    }

    pub(super) fn part(&self) -> &Part {
        &self.parts[self.at]
    }

    pub(super) fn choose(&mut self, k: usize) {
        if k < self.parts.len() {
            (self.at, self.top, self.reading) = (k, 0, false);
        }
    }

    pub(super) fn step(&mut self, down: bool) {
        match down {
            true => self.choose(self.at + 1),
            false => self.choose(self.at.saturating_sub(1)),
        }
    }

    /// Whether the key was for the parts: else it scrolls, or goes back.
    pub(super) fn key(&mut self, key: &Key) -> bool {
        match key {
            Key::Escape | Key::Backspace | Key::Left if self.reading => self.reading = false,
            Key::Enter | Key::Right => self.reading = true,
            Key::Up | Key::Down if !self.reading => self.step(*key == Key::Down),
            _ => return false,
        }
        true
    }
}

impl Control {
    /// The env that is open, if one is.
    pub(super) fn parts(&self) -> Option<&Parts> {
        match &self.open {
            Some((Page::Data, _, Open::Env(parts))) if self.page == Page::Data && self.inside() => {
                Some(parts)
            }
            _ => None,
        }
    }

    pub(super) fn parts_mut(&mut self) -> Option<&mut Parts> {
        self.parts()?;
        match &mut self.open {
            Some((.., Open::Env(parts))) => Some(parts),
            _ => None,
        }
    }

    /// What is in an env. Of one that was made it is read now: training may
    /// hold it back since the list was.
    pub(super) fn parts_of(&self, datum: Datum) -> Parts {
        let Some(env) = datum.env else {
            return self.all_parts(datum);
        };
        let now = match &self.source {
            Some(source) => envs(source, &self.store),
            None => Ok(Vec::new()),
        };
        let now = now.map(|all| all.into_iter().find(|e| e.id == env.id));
        match now {
            Ok(Some(env)) => self.all_parts(Datum {
                env: Some(&env),
                ..datum
            }),
            Ok(None) => only("It is not there any more: `r` reads the data again."),
            Err(e) => only(&e),
        }
    }

    pub(super) fn all_parts(&self, datum: Datum) -> Parts {
        if datum.held() {
            return only(
                "Training holds it back now, to measure the agent on it: once you worked with \
                 what is in it, it measures nothing. It is shown when newer conversations have \
                 taken its place.",
            );
        }
        let Datum { talk, env } = datum;
        let is = datum.is();
        let unknown = self.seen.envs.as_ref().err().filter(|_| env.is_none());
        let make = format!("axolet env make {}", talk.id);
        let dim = |text: &str| vec![(Style::Dim, text.to_string())];
        let part = |name, short: String, lines| Part { name, short, lines };

        let prompt = is.map_or(talk.said.first(), |is| Some(&is.prompt));
        let lines = prompt.into_iter().flat_map(|prompt| prompt.trim().lines());
        let lines = lines.map(|l| vec![(Style::Plain, clean_line(l))]);
        let mut parts = vec![part("Task", task(talk), lines.collect())];

        let made_from = field("made from", &talk.id);
        parts.push(match (env, is) {
            (Some(env), Some(is)) => {
                // As much of it as tells it apart.
                let (_, digest) = is.image.split_once('@').unwrap_or_default();
                let left_out = match is.leave_out.join(", ") {
                    none if none.is_empty() => "nothing".into(),
                    all => all,
                };
                let lines = vec![
                    field("id", &env.id),
                    made_from,
                    Vec::new(),
                    field("image", image(is)),
                    field("digest", digest.get(..19).unwrap_or(digest)),
                    field("network", "none"),
                    field("time limit", &took(Duration::from_secs(is.seconds))),
                    field("memory limit", &format!("{} MiB", is.memory_mb)),
                    field("left out", &left_out),
                    field("known fix", if is.tests.is_empty() { "no" } else { "yes" }),
                ];
                part("Spec", image(is).into(), lines)
            }
            _ if unknown.is_some() => {
                let why = unknown.map(|e| dim(&clean_line(e)));
                part(
                    "Spec",
                    "can't be told now".into(),
                    why.into_iter().collect(),
                )
            }
            _ => {
                let lines = vec![
                    dim("Not made yet: it has files and a task, and no image or limits."),
                    Vec::new(),
                    title("To make it"),
                    command(&make),
                    Vec::new(),
                    made_from,
                ];
                part("Spec", "not made yet".into(), lines)
            }
        });

        let (short, lines) = self.files(datum);
        parts.push(part("Files", short, lines));

        let tests = is.map_or(&[][..], |is| &is.tests);
        let mut lines: Vec<Spans> = Vec::new();
        for (k, test) in tests.iter().enumerate() {
            lines.push(title(&format!("Test {}", k + 1)));
            let of = |style, text: &str| -> Vec<Spans> {
                let rows = text.lines().map(|l| vec![(style, clean_line(l))]);
                rows.collect()
            };
            lines.extend(of(Style::Code, &test.command));
            lines.push(dim("prints"));
            lines.extend(of(Style::Plain, &test.prints));
            lines.push(Vec::new());
        }
        if tests.is_empty() {
            lines = vec![
                dim("None, so a run gets no grade. They need a known fix."),
                Vec::new(),
                title("To make one with tests"),
                command(&format!("{make} --test COMMAND")),
            ];
        }
        parts.push(part("Tests", some(tests.len()), lines));

        let runs = is.map_or(&[][..], |is| &is.runs);
        let mut lines: Vec<Spans> = Vec::new();
        for run in runs {
            let how = match run.ended.as_ref().map(|ended| ended.end) {
                Some(RunEnd::Finished) => "done",
                Some(RunEnd::Ungraded) => "broke off",
                Some(_) => "stopped at a limit",
                None => "not done",
            };
            let mut about = vec![format!("version {}", self::short(&run.version))];
            about.extend(
                run.provider
                    .as_ref()
                    .map(|own| format!("on {}", clean_line(own))),
            );
            if let Some(ended) = &run.ended {
                about.push(format!("{} tokens", thousands(ended.tokens)));
                about.push(took(Duration::from_millis(ended.wall_ms)));
            }
            lines.push(vec![
                (Style::Plain, day(run.began)),
                (Style::Dim, format!(" · {how}")),
            ]);
            lines.push(dim(&about.join(" · ")));
            lines.push(Vec::new());
        }
        lines.extend(match (env, runs.is_empty()) {
            (None, _) => vec![dim(match unknown {
                Some(_) => "It can't be told now.",
                None => "None: it has to be made first.",
            })],
            (Some(env), none) => {
                let run = [
                    title("To run it"),
                    command(&format!("axolet env run {}", env.id)),
                ];
                let before = match (none, tests.is_empty()) {
                    (true, _) => vec![dim("None yet."), Vec::new()],
                    (_, false) => vec![
                        dim("Whether one passed is said when it ends, and not kept."),
                        Vec::new(),
                    ],
                    _ => Vec::new(),
                };
                before.into_iter().chain(run).collect()
            }
        });
        parts.push(part("Runs", some(runs.len()), lines));
        Parts::new(task(talk), parts)
    }

    /// The files that a run of it starts from.
    fn files(&self, datum: Datum) -> (String, Vec<Spans>) {
        let error = |e: &str| {
            (
                String::from("can't be read"),
                vec![vec![(Style::Error, clean_line(e))]],
            )
        };
        let commit = match datum.talk.files() {
            Ok(commit) => commit,
            Err(e) => return error(e),
        };
        let mut all = match files(&self.store, commit) {
            Ok(all) => all,
            Err(e) => return error(&e),
        };
        let was = all.len();
        if let Some(is) = datum.is() {
            all.retain(|(path, _)| !left_out(&is.leave_out, path));
        }
        let snapshot = datum.talk.snapshot.as_ref();
        let out = (was - all.len()) as u64 + snapshot.map_or(0, |s| s.left_out);
        let mut about = count(all.len(), "file");
        if out > 0 {
            about.push_str(&format!(", {} left out", thousands(out)));
        }
        if all.is_empty() {
            let why = "None: it starts from an empty directory.";
            return (about, vec![vec![(Style::Dim, why.into())]]);
        }
        let bytes = all.iter().map(|(_, size)| size).sum();
        let repo = self.store.join("snapshots.git").display().to_string();
        let mut lines = vec![
            vec![(Style::Dim, format!("{about} · {}", size(bytes)))],
            Vec::new(),
        ];
        let row = |(path, bytes): &(String, u64)| {
            let bytes = format!("{:>9}  ", size(*bytes));
            vec![(Style::Dim, bytes), (Style::Plain, clean_line(path))]
        };
        lines.extend(all.iter().take(FILES).map(row));
        if all.len() > FILES {
            let more = format!("… {} more", all.len() - FILES);
            lines.push(vec![(Style::Dim, more)]);
        }
        lines.push(Vec::new());
        lines.push(title("To put them in a new directory"));
        lines.push(command(&format!(
            "mkdir env && git --git-dir {} archive {} | tar -x -C env",
            home_short(&repo),
            short(commit)
        )));
        (about, lines)
    }

    /// The env that is open: its parts, and the chosen one in the window.
    pub(super) fn draw_env(&mut self, buffer: &mut Buffer) {
        let [name, list, pane, keys] = halves(buffer.area);
        self.bar(name, buffer);
        if let Some(parts) = self.parts() {
            self.list = parts.draw(list, buffer);
        }
        self.draw_pane(pane, buffer);
        self.keys(keys, buffer);
    }
}

impl Parts {
    /// Draws the parts, and says where their rows are.
    fn draw(&self, area: Rect, buffer: &mut Buffer) -> Rect {
        let inner = framed(&self.name, !self.reading, area, buffer);
        let width = usize::from(inner.width).saturating_sub(2);
        // The chosen one is in sight.
        let fit = usize::from(inner.height).div_ceil(ROWS).max(1);
        let top = (self.at + 1).saturating_sub(fit);
        for (k, part) in self.parts.iter().enumerate().skip(top).take(fit) {
            let y = inner.y + ((k - top) * ROWS) as u16;
            if y >= inner.bottom() {
                break;
            }
            let on = k == self.at;
            let mark = if on { "◉ " } else { "  " };
            let name = if on { Style::Bold } else { Style::Plain };
            let row = vec![
                (Style::You, mark.into()),
                (name, format!("{:<7}", part.name)),
                (Style::Dim, part.short.clone()),
            ];
            let mut row = spans(&one_row(&row, width));
            if on {
                for span in &mut row {
                    span.style = span.style.add_modifier(Modifier::BOLD);
                }
            }
            buffer.set_line(inner.x + 1, y, &Line::from(row), width as u16);
        }
        inner
    }
}

/// One that shows nothing but why.
fn only(why: &str) -> Parts {
    let part = Part {
        name: "Env",
        short: String::new(),
        lines: vec![vec![(Style::Dim, clean_line(why))]],
    };
    Parts::new(HELD.into(), vec![part])
}

/// The image of an env, without its digest and where all images are.
pub(super) fn image(is: &Is) -> &str {
    let (name, _) = is.image.split_once('@').unwrap_or((&is.image, ""));
    name.strip_prefix("docker.io/library/").unwrap_or(name)
}

fn some(n: usize) -> String {
    if n == 0 { "none".into() } else { n.to_string() }
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1000.0;
    let mut unit = 0;
    while size >= 999.95 && unit + 1 < UNITS.len() {
        size /= 1000.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}
