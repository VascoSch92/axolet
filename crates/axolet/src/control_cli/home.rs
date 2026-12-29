//! The home page: a card for each page, and the conversations under the box.

use tui::buffer::{look, spans};
use tui::draw::one_row;
use tui::ratatui::buffer::Buffer;
use tui::ratatui::layout::{Constraint, Layout, Rect};
use tui::ratatui::style::{Modifier, Style as Look};
use tui::ratatui::text::Line;
use tui::{Spans, Style};
use versions::SKILLS;

use super::data::{ENVS, RL_ENVS};
use super::list::{count, framed, short};
use super::talks::task;
use super::{Control, Focus, PAGES, Page};
use crate::overview::Talk;
use crate::text::clean_line;
use crate::{axolotl, recent};

/// The widest the cards and the box under them are: on a larger screen they
/// are in the middle of it.
pub(super) const HOME: u16 = 88;

/// From this width on the cards are two by two, and the lists under the box
/// side by side. On a narrower screen a card is a row, and the lists are one.
/// How high a card is.
pub(super) const TWO_BY_TWO: u16 = 56;
const CARD: u16 = 5;

/// The most rows each of the lists under the box has.
pub(super) const LISTED: usize = 5;

/// The most rows of all that without the keys: the name, the cards two by two,
/// the box and the lists, each with an empty row before the next.
pub(super) const HIGH: u16 = 2 + 2 * CARD + 1 + 3 + 2 + LISTED as u16;

/// From this width on the halves of a page are side by side, and else one is
/// under the other.
const BESIDE: u16 = 72;

/// What opens the docs, above the cards.
pub(super) const DOCS: &str = "[docs]";

/// The version that the card shows. A fixed one in the tests, so a release
/// moves no snapshot.
const VERSION: &str = if cfg!(test) {
    "0.1.0"
} else {
    env!("CARGO_PKG_VERSION")
};

/// A page in the middle of the screen, as wide and high as the home page is at
/// most, so that nothing moves from one to the next: where its name, the rest
/// of it and the keys are.
pub(super) fn middle(all: Rect) -> [Rect; 3] {
    let width = all.width.min(HOME);
    let x = all.x + (all.width - width) / 2;
    let [body, keys] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)])
        .areas(Rect::new(x, all.y, width, all.height));
    let high = body.height.min(HIGH);
    let above = (body.height - high) / 2;
    let [_, name, _, rest, _] = Layout::vertical([
        Constraint::Length(above),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(high.saturating_sub(2)),
        Constraint::Min(0),
    ])
    .areas(body);
    let keys = Rect::new(all.x, keys.y, all.width, keys.height);
    [name, rest, keys]
}

/// The same of two halves, a list and a window on the chosen one: where the
/// name, the halves and the keys are.
pub(super) fn halves(all: Rect) -> [Rect; 4] {
    let [name, rest, keys] = middle(all);
    let half = [Constraint::Fill(1); 2];
    let [list, pane] = match rest.width >= BESIDE {
        true => Layout::horizontal(half).areas(rest),
        false => Layout::vertical(half).areas(rest),
    };
    [name, list, pane, keys]
}

/// The rows of a list under the others: its name and all of it, if any.
fn rows_of(list: &[&Talk]) -> u16 {
    match list.len() {
        0 => 0,
        n => 1 + n as u16,
    }
}

impl Control {
    /// The conversations under the box.
    pub(super) fn sections(&self) -> [Vec<&Talk>; 3] {
        recent::sections(&self.seen.conversations, &self.pins, self.now)
    }

    /// In which list the chosen one is, and where in it.
    pub(super) fn place(&self) -> Option<(usize, usize)> {
        let Focus::Listed(id) = &self.focus else {
            return None;
        };
        let all = self.sections();
        let at = |list: &Vec<&Talk>| list.iter().position(|t| t.id == *id);
        (0..all.len()).find_map(|k| Some((k, at(&all[k])?)))
    }

    /// What opens the docs, at the end of the row just above the cards, or of
    /// the row of the name if there is no other: over the corner of the last
    /// card in their first row, as far inside it as the name is on the left.
    fn draw_docs(&mut self, row: Rect, buffer: &mut Buffer) {
        let wide = DOCS.len() as u16;
        // It covers nothing in a row with no room, nor the name.
        if row.height == 0 || row.width < 3 * wide {
            return;
        }
        self.docs = Rect::new(row.right() - wide - 1, row.y, wide, 1);
        buffer.set_string(self.docs.x, row.y, DOCS, look(Style::Dim));
    }

    /// The name, the cards and the box, in the middle of the screen, and the
    /// keys in its last row.
    pub(super) fn draw_home(&mut self, buffer: &mut Buffer) {
        let all = buffer.area;
        let width = all.width.min(HOME);
        self.across = if width >= TWO_BY_TWO { 2 } else { 1 };
        let x = all.x + (all.width - width) / 2;
        let [body, keys] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)])
            .areas(Rect::new(x, all.y, width, all.height));
        // The name, the cards, and a box of one row, each with an empty row
        // before the next. A longer message grows the box down, so that
        // nothing moves while you type.
        let cards = self.high() * (PAGES.len() / self.across) as u16;
        let sections = self.sections();
        // Under it the lists, each with its name, if there is room.
        let lists = 1 + match self.across {
            1 => sections.iter().map(|l| rows_of(l)).sum(),
            _ => {
                let most = sections.iter().map(Vec::len).max().unwrap_or(0);
                1 + most.clamp(1, LISTED) as u16
            }
        };
        let high = 1 + 1 + cards + 1 + 3;
        let high = (high + lists).min(body.height.max(high));
        let above = body.height.saturating_sub(high) / 2;
        let gap = u16::from(body.height >= high);
        let [_, name, under, rest] = Layout::vertical([
            Constraint::Length(above),
            Constraint::Length(1),
            Constraint::Length(gap),
            Constraint::Min(0),
        ])
        .areas(body);
        self.bar(name, buffer);
        self.draw_docs(if gap > 0 { under } else { name }, buffer);
        self.draw_cards(rest, buffer);
        self.keys(keys, buffer);
    }

    /// How high a card is.
    fn high(&self) -> u16 {
        if self.across == 1 { 1 } else { CARD }
    }

    /// A card for each page, and the box that starts a conversation.
    fn draw_cards(&mut self, area: Rect, buffer: &mut Buffer) {
        // The box first, and the cards in the room above it.
        let high = self.start.height(area.width).min(area.height);
        let whole = area;
        let mut area = area;
        area.height -= high;
        let count = PAGES.len() / self.across;
        let rows = vec![Constraint::Max(self.high()); count];
        let rows = Layout::vertical(rows).split(area);
        let columns = Layout::horizontal(vec![Constraint::Fill(1); self.across]);
        let cards = rows.iter().flat_map(|row| columns.split(*row).to_vec());
        for (card, at) in self.cards.iter_mut().zip(cards) {
            *card = at;
        }
        for (k, (page, name)) in PAGES.into_iter().enumerate() {
            let lit = page == self.page && self.focus == Focus::Cards;
            if self.across == 1 {
                self.draw_card_row(k, lit, buffer);
                continue;
            }
            let inner = framed(name, lit, self.cards[k], buffer);
            let width = usize::from(inner.width).saturating_sub(2);
            let mut about = self.about(page);
            // With no room for all, what needs you is the last to go.
            let needs = matches!(page, Page::Versions | Page::Plugins);
            if inner.height < 3 && needs && !about[2].is_empty() {
                about.swap(1, 2);
            }
            for (row, y) in about.iter().zip(inner.top()..inner.bottom()) {
                let line = Line::from(spans(&one_row(row, width)));
                buffer.set_line(inner.x + 1, y, &line, width as u16);
            }
        }
        let cards = self.cards[0].union(self.cards[PAGES.len() - 1]);
        axolotl::draw(cards, self.pose, buffer);
        // Under the cards, with an empty row if there is one.
        let cards = (self.high() * count as u16 + 1).min(area.height);
        let place = Rect::new(area.x, area.y + cards, area.width, high);
        self.start.draw(place, self.focus == Focus::Start, buffer);
        let under = (self.start.bottom() + 1).min(whole.bottom());
        let lists = Rect::new(area.x, under, area.width, whole.bottom() - under);
        self.draw_lists(lists, buffer);
        self.start.draw_picker(whole, self.now, buffer);
    }

    /// The card of a page as a row: its name, how many there are, and what
    /// needs you.
    fn draw_card_row(&self, k: usize, lit: bool, buffer: &mut Buffer) {
        let (page, name) = PAGES[k];
        let at = self.cards[k];
        if at.is_empty() {
            return;
        }
        let [mut row, _, needs] = self.about(page);
        if matches!(page, Page::Versions | Page::Plugins) && !needs.is_empty() {
            row.push((Style::Dim, " · ".into()));
            row.extend(needs);
        }
        let style = if lit { Style::Bold } else { Style::Dim };
        row.insert(0, (style, format!("{name:<10}")));
        if lit {
            buffer.set_string(at.x, at.y, "▌", look(Style::You));
        }
        let room = at.width.saturating_sub(2);
        let line = Line::from(spans(&one_row(&row, room.into())));
        buffer.set_line(at.x + 2, at.y, &line, room);
    }

    /// The conversations under the box, in three lists side by side, each
    /// with its name above it. On a narrow screen one is under the other.
    fn draw_lists(&mut self, area: Rect, buffer: &mut Buffer) {
        self.fits = area.height >= 2;
        if !self.fits {
            return;
        }
        if self.across == 1 {
            return self.draw_one_list(area, buffer);
        }
        let place = self.place();
        let columns: [Rect; 3] = Layout::horizontal([Constraint::Fill(1); 3])
            .spacing(2)
            .areas(area);
        for (k, column) in columns.into_iter().enumerate() {
            self.draw_list_name(k, column, buffer);
            let rows = Rect::new(
                column.x,
                column.y + 1,
                column.width,
                (column.height - 1).min(LISTED as u16),
            );
            let chosen = place.filter(|(list, _)| *list == k).map(|(_, row)| row);
            // The chosen one is in sight.
            let top = chosen.map_or(0, |c| (c + 1).saturating_sub(rows.height.into()));
            self.draw_talks(k, rows, top, buffer);
        }
    }

    /// The lists under each other, without those that are empty. They scroll
    /// as one, so that the chosen one is in sight.
    fn draw_one_list(&mut self, area: Rect, buffer: &mut Buffer) {
        let lens = self.sections().map(|list| list.len());
        // The row of each name, with its list under it.
        let mut names = [0; 3];
        for k in 1..names.len() {
            names[k] = names[k - 1] + (lens[k - 1] + 1) * usize::from(lens[k - 1] > 0);
        }
        let high = usize::from(area.height);
        let all: usize = lens.iter().map(|len| len + usize::from(*len > 0)).sum();
        let place = self.place();
        // Once another one is chosen, and only then: you may scroll it away.
        if let Some((k, row)) = place.filter(|_| place != self.was) {
            // The first of a list with its name.
            let first = names[k] + row + usize::from(row > 0);
            let last = names[k] + row + 2;
            self.away = self.away.min(first).max(last.saturating_sub(high));
        }
        self.was = place;
        self.away = self.away.min(all.saturating_sub(high));
        let top = self.away;
        for k in (0..names.len()).filter(|k| lens[*k] > 0) {
            let y = |row: usize| area.y + (row.clamp(top, top + high) - top) as u16;
            let (name, first) = (names[k], names[k] + 1);
            if (top..top + high).contains(&name) {
                let row = Rect::new(area.x, y(name), area.width, 1);
                self.draw_list_name(k, row, buffer);
            }
            let rows = y(first + lens[k]) - y(first);
            let rows = Rect::new(area.x, y(first), area.width, rows);
            self.draw_talks(k, rows, top.saturating_sub(first), buffer);
        }
    }

    fn draw_list_name(&self, k: usize, at: Rect, buffer: &mut Buffer) {
        let style = match k {
            recent::NEEDS if !self.sections()[k].is_empty() => Style::Ask,
            _ => Style::Dim,
        };
        let name = look(style).add_modifier(Modifier::BOLD);
        buffer.set_string(at.x + 2, at.y, recent::NAMES[k], name);
    }

    /// The conversations of the `k`th list from its `top`th on, in `rows`.
    fn draw_talks(&mut self, k: usize, rows: Rect, top: usize, buffer: &mut Buffer) {
        let talks = &self.sections()[k];
        if talks.is_empty() {
            buffer.set_string(rows.x + 2, rows.y, "none", look(Style::Border));
        }
        let place = self.place();
        let width = usize::from(rows.width).saturating_sub(2);
        let shown = talks.iter().enumerate().skip(top);
        for ((row, t), y) in shown.zip(rows.top()..rows.bottom()) {
            let (style, when) = recent::when(t, self.now);
            let room = width.saturating_sub(when.len() + 2);
            let mut name = Line::from(spans(&one_row(&vec![(Style::Plain, task(t))], room)));
            if place == Some((k, row)) {
                buffer.set_string(rows.x, y, "▌", look(Style::You));
                name = name.style(Look::new().add_modifier(Modifier::BOLD));
            }
            if let Some(renaming) = self.renaming(&t.id, room) {
                name = renaming;
            }
            buffer.set_line(rows.x + 2, y, &name, room as u16);
            let x = rows.right().saturating_sub(when.len() as u16);
            buffer.set_string(x, y, when, look(style));
        }
        self.lists[k] = (rows, top);
    }

    /// What the card of `page` says, a row each: how many there are, a word
    /// about them, and only then what is wrong or waits for you.
    fn about(&self, page: Page) -> [Spans; 3] {
        let seen = &self.seen;
        let bold = |text: String| vec![(Style::Bold, text)];
        let dim = |text: String| vec![(Style::Dim, text)];
        let error = |text: String| vec![(Style::Error, text)];
        match page {
            Page::Data => [
                {
                    let mut row = bold(match self.trajectories().count() {
                        1 => "1 trajectory".into(),
                        n => format!("{n} trajectories"),
                    });
                    if !seen.unread.is_empty() {
                        let unread = count(seen.unread.len(), "log");
                        row.push((Style::Error, format!(" · {unread} can't be read")));
                    }
                    row
                },
                dim({
                    let envs = self.column(ENVS);
                    let made = envs.iter().filter(|d| d.is().is_some()).count();
                    match count(envs.len(), "env") {
                        all if envs.is_empty() || seen.envs.is_err() => all,
                        all => format!("{all} · {made} ready to run"),
                    }
                }),
                dim(count(self.column(RL_ENVS).len(), "RL env")),
            ],
            Page::Versions => {
                let agent = match &seen.agent {
                    Ok(agent) => agent,
                    Err(e) => return [error(clean_line(e)), Vec::new(), Vec::new()],
                };
                let is = agent.versions.iter().find(|v| v.commit == agent.live);
                let tag = is.and_then(|v| v.tags.last());
                let yours = tag.map_or_else(|| short(&agent.live), |tag| clean_line(tag));
                let mut open = Vec::new();
                let forks = agent.forks().count();
                if forks > 0 {
                    open.push(count(forks, "fork"));
                }
                if !agent.changes.is_empty() {
                    open.push("not all committed".into());
                }
                [
                    bold(count(agent.versions.len(), "version")),
                    dim(format!("axolet {VERSION} · yours {yours}")),
                    if open.is_empty() {
                        Vec::new()
                    } else {
                        vec![(Style::Ask, open.join(" · "))]
                    },
                ]
            }
            Page::Plugins => match self.plugins() {
                Ok(all) => {
                    let missing = all.iter().filter(|p| p.is.is_none()).count();
                    let off = all.iter().filter(|p| p.on.is_empty()).count();
                    let have = all.len() - missing;
                    [
                        bold(count(have, "plugin")),
                        dim(format!("{} active", have - off)),
                        if missing > 0 {
                            error(format!("{missing} missing"))
                        } else {
                            Vec::new()
                        },
                    ]
                }
                Err(e) => [error(clean_line(e)), Vec::new(), Vec::new()],
            },
            Page::Settings => {
                let agent = seen.agent.as_ref().map_err(String::as_str);
                match agent.and_then(|a| a.manifest.as_ref().map_err(String::as_str)) {
                    Ok(m) => {
                        let told = m.plugins.context.iter().any(|name| name == SKILLS);
                        let skills = if told { "on" } else { "off" };
                        [
                            bold(clean_line(&m.model.name)),
                            dim(format!("permissions: {}", m.allow.name())),
                            dim(format!(
                                "{} · skills {skills}",
                                count(m.mcp.len(), "MCP server")
                            )),
                        ]
                    }
                    Err(e) => [error(clean_line(e)), Vec::new(), Vec::new()],
                }
            }
        }
    }
}
