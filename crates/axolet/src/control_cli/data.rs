//! The page of data: a column for each kind, made from the one before it.

use harness::env::{Env, Is};
use tui::Style;
use tui::buffer::look;
use tui::ratatui::buffer::Buffer;
use tui::ratatui::layout::{Constraint, Layout, Rect};

use super::archive::{place, task};
use super::env::image;
use super::list::{Item, List, count};
use super::{Control, Page};
use crate::overview::Talk;
use crate::text::clean_line;

/// From this width on the page of data has its columns side by side, and how
/// much is between two.
const COLUMNS: u16 = 78;
const BETWEEN: u16 = 3;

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
    pub(super) fn column(&self, column: usize) -> Vec<Datum<'_>> {
        let all = self.seen.conversations.iter();
        let trajectories = all.filter(|t| !t.said.is_empty());
        let alone = |talk| Datum { talk, env: None };
        if column == TRAJECTORIES {
            return trajectories.map(alone).collect();
        }
        let made = self.seen.envs.as_deref().unwrap_or_default();
        let envs = trajectories.filter(|t| t.files().is_ok()).flat_map(|talk| {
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

    /// What a column of the page of data shows.
    pub(super) fn data(&self, column: usize) -> List {
        let all = self.column(column);
        let mut note = String::from(match column {
            TRAJECTORIES => "What the agent did, step by step.",
            ENVS => "The files a conversation started from.",
            _ => "An env with tests: a run of it is graded.",
        });
        if column == RL_ENVS && all.is_empty() {
            note.push_str("\n\nNone yet: `axolet env make` takes tests.");
        }
        if column == ENVS {
            // Why, the most common first.
            let mut whys: Vec<(usize, &str)> = Vec::new();
            for why in self
                .column(TRAJECTORIES)
                .iter()
                .filter_map(|d| d.talk.files().err())
            {
                match whys.iter_mut().find(|(_, w)| *w == why) {
                    Some((n, _)) => *n += 1,
                    None => whys.push((1, why)),
                }
            }
            let none: usize = whys.iter().map(|(n, _)| n).sum();
            if none > 0 {
                note.push_str(&format!("\n\n{none} have none:"));
            }
            whys.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
            for (n, why) in whys {
                note.push_str(&format!("\n{n}: {}", clean_line(why)));
            }
        }
        let item = |d: Datum| {
            let t = d.talk;
            let about = match (column, d.is()) {
                (TRAJECTORIES, _) => format!(
                    "{} · {}",
                    count(t.calls, "call"),
                    count(t.allowed + t.denied, "answer")
                ),
                _ if d.held() => return Item::new(HELD.into(), vec![(Style::Dim, d.id().into())]),
                (_, None) if self.seen.envs.is_err() => place(t),
                (_, None) => format!("not made yet · {}", place(t)),
                (_, Some(is)) => [
                    image(is).into(),
                    count(is.tests.len(), "test"),
                    count(is.runs.len(), "run"),
                ]
                .join(" · "),
            };
            Item::new(task(t), vec![(Style::Dim, about)])
        };
        List {
            title: format!("{} {}", DATA[column], all.len()),
            note: Some(match &self.seen.envs {
                Err(e) if column != TRAJECTORIES => (Style::Error, clean_line(e)),
                _ => (Style::Dim, note),
            }),
            items: all.into_iter().map(item).collect(),
        }
    }

    /// The columns of the page of data, each with an arrow to the next, or
    /// only the one that the keys go to if there is no room.
    pub(super) fn draw_columns(&mut self, area: Rect, buffer: &mut Buffer) {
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
            let on = k == self.column;
            let (list, chosen) = if on {
                (self.items(), Some(self.chosen[self.at()]))
            } else {
                (self.data(k), self.related(k))
            };
            self.columns[k] = self.draw_list(list, chosen, on, self.columns[k].1, area, buffer);
        }
    }
}
