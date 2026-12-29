//! What each key does, and the row that says which there are.

use tui::Style;
use tui::buffer::{look, spans};
use tui::draw::one_row;
use tui::keys::{Key, MouseDid};
use tui::ratatui::buffer::Buffer;
use tui::ratatui::layout::{Position, Rect};
use tui::ratatui::text::Span;

use super::data::{DATA, TRAJECTORIES};
use super::list::in_the_middle;
use super::{Chat, Control, Focus, Open, Over, PAGES, Page, Then};
use crate::names;
use crate::overview::Talk;
use crate::rename::{Named, Rename};
use crate::settings::{Pressed, Settings};
use crate::start::Asked;
use crate::stats::Stats;
use crate::text::clean_line;

const PAGE: usize = 10;

impl Control {
    /// A key to the lists under the box, or `None` if it is not for them.
    fn list_key(&mut self, key: &Key) -> Option<Then> {
        // One that is gone from the lists, or lists with no room, take the keys
        // back to the box.
        let Some((list, row)) = self.place().filter(|_| self.fits) else {
            self.go_home();
            return Some(Then::Stay);
        };
        let all = self.sections();
        let here = all[list][row].id.clone();
        let near = |list: usize| {
            all[list]
                .get(row)
                .or(all[list].last())
                .map(|t| t.id.clone())
        };
        // On a narrow screen the lists are one.
        let one: Vec<&Talk> = all.iter().flatten().copied().collect();
        let k = one.iter().position(|t| t.id == here).unwrap_or(0);
        let to = match key {
            Key::Escape => return Some(Then::Leave),
            Key::Up if self.across == 1 => k.checked_sub(1).map(|k| one[k].id.clone()),
            Key::Down if self.across == 1 => one.get(k + 1).map(|t| t.id.clone()).or(Some(here)),
            Key::Up if row == 0 => None,
            Key::Up => Some(all[list][row - 1].id.clone()),
            Key::Down => all[list].get(row + 1).map(|t| t.id.clone()).or(Some(here)),
            Key::Left => (0..list).rev().find_map(near).or(Some(here)),
            Key::Right => (list + 1..all.len()).find_map(near).or(Some(here)),
            Key::Enter => return Some(self.open_listed(&here)),
            Key::Char('p') => {
                self.pin(&here);
                return Some(Then::Stay);
            }
            Key::Char('R') => {
                self.over = Some(Over::Rename(Rename::new(here)));
                return Some(Then::Stay);
            }
            _ => return None,
        };
        match to {
            Some(id) => self.focus = Focus::Listed(id),
            None => self.go_home(),
        }
        Some(Then::Stay)
    }

    /// A key to the new name of a conversation.
    fn rename_key(&mut self, key: Key) {
        let Some(Over::Rename(rename)) = &mut self.over else {
            return;
        };
        match rename.key(key) {
            Named::NotYet => return,
            Named::Never => {}
            Named::As(name) => match names::set(&self.store, &rename.id, &name) {
                Ok(name) => {
                    let mut talks = self.seen.conversations.iter_mut();
                    if let Some(talk) = talks.find(|t| t.id == rename.id) {
                        talk.name = Some(name);
                    }
                }
                Err(e) => self.failed = Some(format!("the names can't be written: {e}")),
            },
        }
        self.over = None;
    }

    pub(super) fn open_settings(&mut self) {
        let source = self.source.as_deref().ok_or("HOME is not set".to_string());
        match source.and_then(Settings::open) {
            Ok(mut settings) => {
                settings.stats = Stats::of(&self.seen.conversations, self.now);
                self.over = Some(Over::Settings(settings));
            }
            Err(e) => self.failed = Some(e),
        }
    }

    pub(super) fn open_docs(&mut self) -> Then {
        self.docs_opened = true;
        Then::Docs
    }

    pub(super) fn read_skills(&mut self) {
        if let (Some(Over::Settings(settings)), Some(source)) = (&mut self.over, &self.source) {
            settings.read_skills(source, &self.start.folder);
        }
    }

    /// A key while the settings are open.
    fn settings_key(&mut self, key: Key) -> Then {
        let then = self.setting_key(key);
        match self.settings().is_some_and(Settings::wants_skills) {
            true => Then::Skills,
            false => then,
        }
    }

    fn setting_key(&mut self, key: Key) -> Then {
        let (Some(Over::Settings(settings)), Some(source)) = (&mut self.over, &self.source) else {
            return Then::Stay;
        };
        settings.saved = false;
        if let Key::Mouse(m) = key
            && !settings.deleting()
        {
            let at = Position::new(m.col, m.row);
            if matches!(m.what, MouseDid::WheelUp | MouseDid::WheelDown) {
                settings.wheel(m.what == MouseDid::WheelDown);
            } else if m.what != MouseDid::Press {
                // A drag does nothing.
            } else if self.name.contains(at) {
                self.over = None;
                self.go_home();
            } else {
                settings.click(at);
            }
            return Then::Stay;
        }
        match settings.key(&key, source) {
            Ok(Pressed::Here) => {}
            Ok(Pressed::Saved) => return Then::Read,
            Ok(Pressed::Other) => match key {
                Key::Char('q') | Key::CtrlD => return Then::Leave,
                Key::Escape | Key::Backspace | Key::Left | Key::Char('s') => self.over = None,
                // Tab goes on to the page after them.
                Key::Tab if self.page == Page::Settings => {
                    self.over = None;
                    self.go(0);
                }
                _ => {}
            },
            Err(e) => self.failed = Some(e),
        }
        Then::Stay
    }

    pub(super) fn key(&mut self, key: Key) -> Then {
        let key = match key {
            Key::Mouse(m) => match self.clicked(m) {
                Some(m) => self.hint_at(m).unwrap_or(Key::Mouse(m)),
                None => return Then::Stay,
            },
            key => key,
        };
        if !matches!(key, Key::Mouse(_)) {
            self.unselect();
        }
        self.failed = None;
        // A click closes a question or a name; the wheel does nothing there.
        let moved = matches!(&key, Key::Mouse(m) if m.what != MouseDid::Press);
        match &self.over {
            Some(Over::Settings(_)) => return self.settings_key(key),
            Some(_) if moved => return Then::Stay,
            Some(Over::Rename(_)) => {
                match key {
                    Key::Mouse(_) => self.over = None,
                    key => self.rename_key(key),
                }
                return Then::Stay;
            }
            Some(Over::Delete(id)) => {
                // All but a yes leaves it there.
                let then = match key {
                    Key::Char('y') => Then::Delete(id.clone()),
                    _ => Then::Stay,
                };
                self.over = None;
                return then;
            }
            Some(Over::Leave) => {
                // The end of input is a yes too: no other answer can come.
                if matches!(key, Key::Char('y') | Key::CtrlD) {
                    return Then::Leave;
                }
                self.over = None;
                return Then::Stay;
            }
            None => {}
        }
        match self.focus {
            Focus::Start if !matches!(key, Key::Mouse(_)) => return self.start_key(key),
            Focus::Listed(_) => {
                if let Some(then) = self.list_key(&key) {
                    return then;
                }
            }
            _ => {}
        }
        match key {
            Key::Mouse(m) => return self.mouse(m),
            Key::Char('q') | Key::CtrlD => return Then::Leave,
            // Elsewhere it goes back.
            Key::Escape if self.home() => return Then::Leave,
            Key::Char('r') => return Then::Read,
            Key::Char('s') => self.open_settings(),
            Key::Char('?') => return self.open_docs(),
            Key::Char('n') if !self.inside() => self.go_home(),
            Key::Char(c @ '1'..='4') => self.go(c as usize - '1' as usize),
            Key::Tab if self.home() => self.go(self.at()),
            Key::Tab => self.go((self.at() + 1) % PAGES.len()),
            key if self.home() => self.card(key),
            key => {
                let then = match self.page {
                    Page::Data => self.data_key(&key),
                    Page::Plugins => self.plugins_key(&key),
                    Page::Versions | Page::Settings => None,
                };
                if let Some(then) = then {
                    return then;
                }
                self.page_key(key);
            }
        }
        Then::Stay
    }

    /// A key to the box that starts a conversation.
    fn start_key(&mut self, key: Key) -> Then {
        match self.start.key(key) {
            Asked::Nothing => {}
            Asked::Start(message) => {
                return Then::Chat(Chat::New {
                    folder: self.start.folder.clone(),
                    message,
                });
            }
            Asked::Up => self.focus = Focus::Cards,
            Asked::Down if !self.fits => {}
            Asked::Down => {
                let first = self.sections().into_iter().flatten().next();
                if let Some(id) = first.map(|t| t.id.clone()) {
                    self.focus = Focus::Listed(id);
                }
            }
            Asked::Leave => return Then::Leave,
            Asked::NoCommand(name) => {
                let why = "is not a command here, so it was not sent";
                self.failed = Some(format!("{name} {why}"));
            }
        }
        Then::Stay
    }

    /// A key that only the trajectories take, which are the conversations.
    fn talk_key(&mut self, key: &Key) -> Option<Then> {
        let k = self.chosen[Page::Data as usize];
        let id = self.seen.conversations.get(k).map(|t| t.id.clone());
        match key {
            Key::Enter => return Some(self.go_on(k)),
            Key::Char('v') if !self.inside() => self.enter(),
            Key::Char('p') if !self.inside() => {
                if let Some(id) = id {
                    self.pin(&id);
                }
            }
            Key::Char('R') => {
                self.over = id.map(Rename::new).map(Over::Rename);
                // Where its name is.
                self.focus = Focus::Page;
            }
            Key::Char('D') if !self.inside() => self.over = id.map(Over::Delete),
            _ => return None,
        }
        Some(Then::Stay)
    }

    /// A key that only the page of data takes: to go to another column, or to
    /// do something with the conversation.
    fn data_key(&mut self, key: &Key) -> Option<Then> {
        if let Some(parts) = self.parts_mut() {
            return parts.key(key).then_some(Then::Stay);
        }
        if self.column == TRAJECTORIES
            && let Some(then) = self.talk_key(key)
        {
            return Some(then);
        }
        if self.inside() {
            return None;
        }
        match key {
            Key::Left if self.column > 0 => self.go_to_column(self.column - 1),
            Key::Right => self.go_to_column((self.column + 1).min(DATA.len() - 1)),
            _ => return None,
        }
        Some(Then::Stay)
    }

    /// A key that only the page of plugins takes.
    fn plugins_key(&mut self, key: &Key) -> Option<Then> {
        let arrow = matches!(key, Key::Left | Key::Right | Key::Up | Key::Down);
        arrow.then(|| {
            self.go_step(key);
            Then::Stay
        })
    }

    /// A key to a page that is as in the others.
    fn page_key(&mut self, key: Key) {
        match key {
            Key::Escape | Key::Backspace | Key::Left if self.inside() => self.focus = Focus::Page,
            Key::Escape | Key::Backspace | Key::Left => self.go_home(),
            key if self.inside() => self.inside_key(key),
            Key::Enter | Key::Right => self.enter(),
            Key::Up => self.choose(|n| n.saturating_sub(1)),
            Key::Down => self.choose(|n| n + 1),
            Key::PageUp => self.choose(|n| n.saturating_sub(PAGE)),
            Key::PageDown => self.choose(|n| n + PAGE),
            Key::Home => self.choose(|_| 0),
            Key::End => self.choose(|_| usize::MAX),
            _ => {}
        }
    }

    /// A key to the cards.
    fn card(&mut self, key: Key) {
        let at = self.at();
        let row = self.across;
        match key {
            Key::Enter | Key::Char(' ') => self.go(at),
            Key::Left => self.page = PAGES[at.saturating_sub(1)].0,
            Key::Right => self.page = PAGES[(at + 1).min(PAGES.len() - 1)].0,
            Key::Up if at >= row => self.page = PAGES[at - row].0,
            Key::Down if at + row < PAGES.len() => self.page = PAGES[at + row].0,
            // Under the last row is the box.
            Key::Down => self.focus = Focus::Start,
            _ => {}
        }
    }

    /// A key to what is chosen.
    fn inside_key(&mut self, key: Key) {
        match &mut self.open {
            Some((.., Open::Story(story))) => match key {
                Key::Up => story.step(false),
                Key::Down => story.step(true),
                Key::Right | Key::Char(' ') => story.toggle(),
                Key::Char('a') => story.toggle_all(),
                Key::Char('n') => story.turn(true),
                Key::Char('p') => story.turn(false),
                Key::PageUp => story.page(false),
                Key::PageDown => story.page(true),
                Key::Home => story.ends(false),
                Key::End => story.ends(true),
                _ => {}
            },
            Some((.., open)) => {
                let Some(top) = open.top() else {
                    return;
                };
                match key {
                    Key::Up => *top = top.saturating_sub(1),
                    Key::Down => *top = top.saturating_add(1),
                    Key::PageUp => *top = top.saturating_sub(PAGE),
                    Key::PageDown => *top = top.saturating_add(PAGE),
                    Key::Home => *top = 0,
                    Key::End => *top = usize::MAX,
                    _ => {}
                }
            }
            None => {}
        }
    }

    /// The keys that do something now, each with what it does.
    fn does(&self) -> &'static [(&'static str, &'static str)] {
        match &self.over {
            Some(Over::Settings(settings)) => return settings.keys(),
            Some(Over::Rename(_)) => return &[("enter", "save"), ("esc", "cancel")],
            Some(Over::Delete(_)) => return &[("y", "delete"), ("esc", "keep")],
            Some(Over::Leave) => return &[("y", "stop and leave"), ("esc", "stay")],
            None => {}
        }
        let story = matches!(self.open, Some((.., Open::Story(_))));
        match &self.focus {
            Focus::Start if self.start.picking() => &[
                ("↑↓", "choose"),
                ("enter", "take"),
                ("tab", "go in"),
                ("esc", "back"),
            ],
            // It stays in the box, and the next one leaves.
            Focus::Start if self.start.typed() => &[
                ("enter", "start"),
                ("tab", "folder"),
                ("esc", "cards"),
                ("↓", "conversations"),
            ],
            Focus::Start => &[
                ("enter", "start"),
                ("tab", "folder"),
                ("↑", "cards"),
                ("↓", "conversations"),
                ("esc", "leave"),
            ],
            Focus::Listed(_) => &[
                ("←→↑↓", "choose"),
                ("enter", "open"),
                ("p", "pin"),
                ("R", "rename"),
                ("n", "new chat"),
                ("esc", "leave"),
            ],
            Focus::Cards => &[
                ("n", "new chat"),
                ("←→↑↓", "choose"),
                ("enter", "open"),
                ("s", "settings"),
                ("r", "read again"),
                ("esc", "leave"),
            ],
            Focus::Page => match self.page {
                // The arrows go to the other columns too.
                Page::Data if self.column == TRAJECTORIES => &[
                    ("←→↑↓", "choose"),
                    ("enter", "continue"),
                    ("v", "read"),
                    ("p", "pin"),
                    ("R", "rename"),
                    ("D", "delete"),
                    ("esc", "home"),
                ],
                Page::Data => &[
                    ("←→", "column"),
                    ("↑↓", "choose"),
                    ("enter", "open"),
                    ("esc", "home"),
                    ("r", "read again"),
                ],
                Page::Plugins => &[("←→↑↓", "choose"), ("esc", "home"), ("r", "read again")],
                Page::Versions => &[
                    ("↑↓", "choose"),
                    ("enter", "scroll"),
                    ("esc", "home"),
                    ("r", "read again"),
                ],
                Page::Settings => &[],
            },
            Focus::Inside if self.parts().is_some_and(|p| !p.reading) => {
                &[("↑↓", "choose"), ("enter", "scroll"), ("esc", "data")]
            }
            Focus::Inside if !story => &[("↑↓", "scroll"), ("esc", "list")],
            Focus::Inside => &[
                ("↑↓", "part"),
                ("space", "open or close"),
                ("a", "all"),
                ("n p", "turn"),
                ("enter", "continue"),
                ("esc", "data"),
            ],
        }
    }

    /// The last row: what it does now or why it could not, or else the keys.
    pub(super) fn keys(&mut self, area: Rect, buffer: &mut Buffer) {
        if let Some(does) = self.busy {
            let line = Span::styled(does, look(Style::Ask));
            return in_the_middle(vec![line], area, buffer);
        }
        if matches!(self.over, Some(Over::Delete(_)))
            || self.settings().is_some_and(Settings::deleting)
        {
            let ask = Span::styled("Delete it for good?", look(Style::Error));
            return self.draw_keys(vec![ask], area, buffer);
        }
        if matches!(self.over, Some(Over::Leave)) {
            let ask = match self.running.len() {
                1 => "1 conversation still works".into(),
                n => format!("{n} conversations still work"),
            };
            let ask = Span::styled(ask, look(Style::Ask));
            return self.draw_keys(vec![ask], area, buffer);
        }
        if let Some(why) = &self.failed {
            let why = vec![(Style::Error, clean_line(why))];
            let row = one_row(&why, usize::from(area.width));
            return in_the_middle(spans(&row), area, buffer);
        }
        if self.docs_opened {
            let line = vec![
                Span::styled("Docs: ", look(Style::Dim)),
                Span::raw(super::DOCS),
            ];
            return in_the_middle(line, area, buffer);
        }
        let mut line = Vec::new();
        if self.copied {
            line.push(Span::styled("Copied", look(Style::Math)));
        }
        if self.settings().is_some_and(|s| s.saved) {
            line.push(Span::styled("Saved", look(Style::Math)));
        }
        self.draw_keys(line, area, buffer);
    }

    /// Draws `line`, and after it the keys, and notes where each one is.
    fn draw_keys(&mut self, line: Vec<Span<'static>>, area: Rect, buffer: &mut Buffer) {
        let (line, places) = self.said(line, area.width);
        let before = area.width.saturating_sub(wide(&line)) / 2;
        for (x, width, label) in places {
            let x = area.x + before + x;
            let keys = label.chars().enumerate();
            let keys = keys.filter_map(|(n, c)| Some((n as u16, arrow(c)?)));
            let keys: Vec<(u16, Key)> = match label {
                "enter" => vec![(0, Key::Enter)],
                "esc" => vec![(0, Key::Escape)],
                "tab" => vec![(0, Key::Tab)],
                "space" => vec![(0, Key::Char(' '))],
                _ => keys.collect(),
            };
            // What it does is a part of it, unless there is more than one, as
            // of the arrows.
            let width = if keys.len() == 1 { width } else { 1 };
            for (n, key) in keys {
                let place = Rect::new(x + n, area.y, width, 1).intersection(area);
                self.hints.push((place, key));
            }
        }
        in_the_middle(line, area, buffer);
    }

    /// `line`, and after it the keys, as many as fit in `width`: the last ones
    /// go first, but never the first one, nor the one that goes back. And where
    /// each is in it, and how wide.
    fn said(&self, line: Vec<Span<'static>>, width: u16) -> (Vec<Span<'static>>, Vec<Place>) {
        let mut does = self.does().to_vec();
        loop {
            let (mut line, mut places) = (line.clone(), Vec::new());
            for (key, does) in &does {
                if !line.is_empty() {
                    line.push(Span::raw("   "));
                }
                let x = wide(&line);
                line.push(Span::styled(*key, look(Style::Bold)));
                line.push(Span::styled(format!(" {does}"), look(Style::Dim)));
                places.push((x, wide(&line) - x, *key));
            }
            match does.iter().rposition(|(key, _)| *key != "esc") {
                Some(last) if last > 0 && wide(&line) > width => does.remove(last),
                _ => return (line, places),
            };
        }
    }
}

/// Where a key is in the last row, and how wide, and what it is called there.
type Place = (u16, u16, &'static str);

fn wide(line: &[Span]) -> u16 {
    line.iter().map(Span::width).sum::<usize>() as u16
}

/// The key that `c` stands for in the last row.
fn arrow(c: char) -> Option<Key> {
    Some(match c {
        '←' => Key::Left,
        '→' => Key::Right,
        '↑' => Key::Up,
        '↓' => Key::Down,
        ' ' => return None,
        c => Key::Char(c),
    })
}
