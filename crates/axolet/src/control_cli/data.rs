//! The page of data: a column for each kind, made from the one before it.

use harness::env::{Env, Is};
use tui::buffer::{look, spans};
use tui::draw::one_row;
use tui::ratatui::buffer::Buffer;
use tui::ratatui::layout::{Constraint, Layout, Rect};
use tui::ratatui::style::{Modifier, Style as Look};
use tui::ratatui::text::Line;
use tui::ratatui::widgets::{Paragraph, Widget};
use tui::{Spans, Style};

use super::env::image;
use super::home::middle;
use super::list::{Item, List, count, day, framed, in_sight, scrollbar, wrapped};
use super::talks::{place, task};
use super::{Control, Page};
use crate::list_cli::words;
use crate::overview::Talk;
use crate::story::thousands;
use crate::text::clean_line;

/// From this width on the page of data has its columns side by side, and how
/// much is between two.
const COLUMNS: u16 = 72;
const BETWEEN: u16 = 3;

/// The rows of the window under them.
const WINDOW: u16 = 8;

/// The name of an env that training holds back.
pub(super) const HELD: &str = "Held back by training";

/// The columns of the page of data. Each is made from the one before it.
pub(super) const DATA: [&str; 3] = ["Trajectories", "Envs", "RL envs"];
pub(super) const TRAJECTORIES: usize = 0;
pub(super) const ENVS: usize = 1;
pub(super) const RL_ENVS: usize = 2;

/// One in a column of the page of data: a conversation, and what was made of it
/// if something was.
#[derive(Clone, Copy)]
pub(super) struct Datum<'a> {
    pub(super) talk: &'a Talk,
    pub(super) env: Option<&'a Env>,
}

impl<'a> Datum<'a> {
    pub(super) fn id(&self) -> &'a str {
        self.env.map_or(&self.talk.id, |env| &env.id)
    }

    /// What the env is, if it was made and training does not hold it back.
    pub(super) fn is(&self) -> Option<&'a Is> {
        self.env.and_then(|env| env.is.as_ref())
    }

    /// Whether training holds it back: nothing in it is shown.
    pub(super) fn held(&self) -> bool {
        self.env.is_some_and(|env| env.is.is_none())
    }
}

impl Control {
    /// What is in a column of the page of data, the latest conversation first.
    /// All of them are in the first, so that each can be deleted: also those
    /// with nothing sent, which give no data.
    pub(super) fn column(&self, column: usize) -> Vec<Datum<'_>> {
        let alone = |talk| Datum { talk, env: None };
        if column == TRAJECTORIES {
            return self.seen.conversations.iter().map(alone).collect();
        }
        let made = self.seen.envs.as_deref().unwrap_or_default();
        let envs = self
            .trajectories()
            .filter(|t| t.files().is_ok())
            .flat_map(|talk| {
                let of = made.iter().filter(|env| env.conversation.0 == talk.id);
                let of: Vec<_> = of
                    .map(|env| Datum {
                        talk,
                        env: Some(env),
                    })
                    .collect();
                if of.is_empty() { vec![alone(talk)] } else { of }
            });
        match column {
            ENVS => envs.collect(),
            _ => envs
                .filter(|d| d.is().is_some_and(|is| !is.tests.is_empty()))
                .collect(),
        }
    }

    /// The conversations with something sent: the others are no trajectory.
    pub(super) fn trajectories(&self) -> impl Iterator<Item = &Talk> {
        let all = self.seen.conversations.iter();
        all.filter(|t| !t.said.is_empty())
    }

    /// Where the chosen conversation is in another column, if it is there.
    fn related(&self, column: usize) -> Option<usize> {
        let of = self.column(self.column);
        let of = of.get(self.chosen[Page::Data as usize])?;
        let same = |d: &Datum| d.talk.id == of.talk.id && !d.held() && !of.held();
        self.column(column).iter().position(same)
    }

    /// The keys go to `column`, to the same conversation if it is there.
    pub(super) fn go_to_column(&mut self, column: usize) {
        if column != self.column {
            self.chosen[Page::Data as usize] = self.related(column).unwrap_or(0);
            self.column = column;
            self.open = None;
        }
    }

    /// What a column of the page of data shows, and what it is.
    pub(super) fn data(&self, column: usize) -> List {
        let all = self.column(column);
        let what = match column {
            TRAJECTORIES => "What the agent did, step by step.",
            ENVS => "The files a conversation started from, to do its task again.",
            _ => "An env with tests: a run of it is graded.",
        };
        let name = |d: &Datum| match d.held() {
            true => HELD.into(),
            false => task(d.talk),
        };
        List {
            title: {
                let n = match column {
                    TRAJECTORIES => self.trajectories().count(),
                    _ => all.len(),
                };
                format!("{} {n}", DATA[column])
            },
            note: Some(match &self.seen.envs {
                Err(e) if column != TRAJECTORIES => (Style::Error, clean_line(e)),
                _ => (Style::Dim, what.into()),
            }),
            items: all.iter().map(|d| Item::new(name(d), Vec::new())).collect(),
        }
    }

    /// What the chosen one is, in a few rows.
    fn about_datum(&self) -> Vec<Spans> {
        let plain = |text: String| vec![(Style::Plain, text)];
        let dim = |text: String| vec![(Style::Dim, text)];
        let all = self.column(self.column);
        let Some(d) = all.get(self.chosen[Page::Data as usize]) else {
            return vec![dim(match self.column {
                RL_ENVS => "None yet: `axolet env make` takes tests.".into(),
                _ => "None yet.".into(),
            })];
        };
        let t = d.talk;
        let from = dim(format!("{} · {}", day(t.last), place(t)));
        if self.column == TRAJECTORIES {
            let did = [
                count(t.calls, "call"),
                count(t.allowed + t.denied, "answer"),
                format!("{} tokens", thousands(t.tokens)),
            ];
            let mut first = plain(did.join(" · "));
            if self.pins.has(&t.id) {
                first.insert(0, (Style::You, "pinned · ".into()));
            }
            let state = words(&t.state);
            if state != "idle" {
                first.insert(0, (Style::Ask, format!("{state} · ")));
            }
            let mut out = vec![first, from];
            if t.said.is_empty() {
                out.push(dim("No env: nothing was sent".into()));
            } else if let Err(why) = t.files() {
                out.push(dim(format!("No env: {}", clean_line(why))));
            }
            return out;
        }
        match d.is() {
            _ if d.held() => vec![dim(d.id().into())],
            Some(is) => {
                let has = [
                    image(is).into(),
                    count(is.tests.len(), "test"),
                    count(is.runs.len(), "run"),
                ];
                vec![plain(has.join(" · ")), from]
            }
            None if self.seen.envs.is_err() => vec![from],
            None => vec![plain("Not made yet".into()), from],
        }
    }

    /// The columns of the page of data, each with an arrow to the next, or
    /// only the one that the keys go to if there is no room; and under them a
    /// window with what the chosen one is.
    pub(super) fn draw_data(&mut self, buffer: &mut Buffer) {
        let [name, rest, keys] = middle(buffer.area);
        self.bar(name, buffer);
        let window = WINDOW.min(rest.height / 2);
        let [area, pane] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(window)]).areas(rest);
        let mut at = [Rect::ZERO; 3];
        if area.width >= COLUMNS {
            at = Layout::horizontal([Constraint::Fill(1); 3])
                .spacing(BETWEEN)
                .areas(area);
            for column in &at[1..] {
                let y = area.y + area.height / 2;
                buffer.set_string(column.x - 2, y, "→", look(Style::Dim));
            }
        } else {
            at[self.column] = area;
        }
        self.frames = at;
        for (k, area) in at.into_iter().enumerate() {
            let chosen = match k == self.column {
                true => Some(self.chosen[Page::Data as usize]),
                false => self.related(k),
            };
            self.columns[k] = self.draw_column(k, chosen, area, buffer);
        }

        let List { note, items, .. } = self.items();
        let item = items.into_iter().nth(self.chosen[Page::Data as usize]);
        let title = item.map_or(DATA[self.column].into(), |item| item.name);
        let inner = framed(&title, false, pane, buffer);
        let mut lines: Vec<Spans> = note.into_iter().map(|note| vec![note]).collect();
        lines.push(Vec::new());
        lines.extend(self.about_datum());
        let rows: Vec<Line> = lines.iter().flat_map(|l| wrapped(l, inner.width)).collect();
        Paragraph::new(rows).render(inner, buffer);
        self.keys(keys, buffer);
    }

    /// A column, with a circle at the chosen one, or at the same conversation
    /// as the one chosen in another. Says where its rows are, and the first one
    /// it shows.
    fn draw_column(
        &self,
        column: usize,
        chosen: Option<usize>,
        area: Rect,
        buffer: &mut Buffer,
    ) -> (Rect, usize) {
        let List { title, items, .. } = self.data(column);
        let on = column == self.column;
        let inner = framed(&title, on, area, buffer);
        if inner.is_empty() {
            return (inner, 0);
        }
        let (top, fit) = in_sight(chosen, self.columns[column].1, items.len(), 1, inner);
        let width = usize::from(inner.width).saturating_sub(4);
        let of = self.column(column);
        for ((k, item), y) in items.iter().enumerate().skip(top).zip(inner.rows()) {
            let talk = of[k].talk;
            let style = match talk.said.is_empty() {
                true => Style::Dim,
                false => Style::Plain,
            };
            let mut name = Line::from(spans(&one_row(&vec![(style, item.name.clone())], width)));
            if chosen == Some(k) {
                let mark = if on { Style::You } else { Style::Dim };
                buffer.set_string(y.x + 1, y.y, "◉", look(mark));
                if on {
                    name = name.style(Look::new().add_modifier(Modifier::BOLD));
                }
            }
            if on && let Some(renaming) = self.renaming(&talk.id, width) {
                name = renaming;
            }
            buffer.set_line(y.x + 3, y.y, &name, width as u16);
        }
        scrollbar(area, items.len(), top, fit, buffer);
        (inner, top)
    }
}
