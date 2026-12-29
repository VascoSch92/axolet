//! What a click, the wheel and a selection do.

use std::borrow::Cow;

use tui::Selection;
use tui::keys::{Key, Mouse, MouseDid};
use tui::ratatui::layout::Position;
use tui::ratatui::text::Line;

use super::list::wrapped;
use super::{Control, Focus, Open, Then};
use crate::copy;
use crate::graph::ROWS;

/// How far the wheel goes in lines, and a page.
const WHEEL: usize = 3;

/// How far a finger may move to the side and still tap.
const STILL: u16 = 2;

impl Control {
    /// What `m` is. A click is a press that is told once the button, or the
    /// finger, is up where it went down: a swipe that starts on something does
    /// not open it. In the text of a page a press is at once, as it may start
    /// a selection. `None` if there is nothing to do yet.
    pub(super) fn clicked(&mut self, m: Mouse) -> Option<Mouse> {
        let at = Position::new(m.col, m.row);
        match m.what {
            MouseDid::Press => {
                let text = self.pane.contains(at) && self.inner.contains(at);
                self.down = (!text).then_some(at);
                text.then_some(m)
            }
            MouseDid::Drag => {
                let still = |p: Position| p.y == at.y && p.x.abs_diff(at.x) <= STILL;
                self.down = self.down.filter(|p| still(*p));
                Some(m)
            }
            MouseDid::Release => match self.down.take() {
                Some(p) => (p.y == at.y && p.x.abs_diff(at.x) <= STILL).then_some(Mouse {
                    what: MouseDid::Press,
                    col: p.x,
                    row: p.y,
                }),
                None => Some(m),
            },
            MouseDid::WheelUp | MouseDid::WheelDown => {
                self.down = None;
                Some(m)
            }
        }
    }

    /// The key in the last row that is drawn at `at`.
    pub(super) fn hint_at(&self, m: Mouse) -> Option<Key> {
        let at = Position::new(m.col, m.row);
        let hint = self.hints.iter().find(|(place, _)| place.contains(at));
        hint.filter(|_| m.what == MouseDid::Press)
            .map(|(_, key)| key.clone())
    }

    pub(super) fn unselect(&mut self) {
        (self.pressed, self.selection, self.copied) = (None, None, false);
        self.docs_opened = false;
    }

    /// The text of what is chosen, all its rows, and the first shown.
    pub(super) fn text(&self) -> (Cow<'_, [Line<'static>]>, usize) {
        let (rows, top): (Cow<[Line]>, usize) = match &self.open {
            Some((.., Open::Story(story))) => (story.text().into(), story.place().1),
            Some((.., open)) => {
                let (lines, top) = open.lines().unwrap_or_default();
                let rows = lines.iter().flat_map(|l| wrapped(l, self.inner.width));
                (rows.collect::<Vec<_>>().into(), top)
            }
            None => (Vec::new().into(), 0),
        };
        // It may be scrolled past the end since it was drawn.
        let most = rows.len().saturating_sub(self.inner.height.into());
        (rows, top.min(most))
    }

    /// Whether that text has frames of our own in it.
    pub(super) fn framed(&self) -> bool {
        matches!(self.open, Some((.., Open::Story(_))))
    }

    /// Scrolls what is chosen.
    fn wheel(&mut self, down: bool) {
        match &mut self.open {
            Some((.., Open::Story(story))) => story.wheel(down),
            Some((.., open)) => {
                if let Some(top) = open.top() {
                    *top = match down {
                        true => top.saturating_add(WHEEL),
                        false => top.saturating_sub(WHEEL),
                    };
                }
            }
            None => {}
        }
    }

    /// Where on the text the mouse is: on its nearest row that is shown.
    fn on_text(&self, m: Mouse) -> Option<(usize, usize)> {
        let (text, top) = self.text();
        let row = m.row.saturating_sub(self.inner.y);
        let row = usize::from(row.min(self.inner.height.saturating_sub(1)));
        let col = usize::from(m.col.saturating_sub(self.inner.x));
        Some((top.saturating_add(row).min(text.len().checked_sub(1)?), col))
    }

    pub(super) fn mouse(&mut self, m: Mouse) -> Then {
        let at = Position::new(m.col, m.row);
        let down = m.what == MouseDid::WheelDown;
        match m.what {
            MouseDid::Press => {
                self.unselect();
                // The list of folders may be over it.
                if self.docs.contains(at) && !self.start.picking() {
                    return self.open_docs();
                }
                if self.home() {
                    if self.start.click(at) {
                        self.focus = Focus::Start;
                        return Then::Stay;
                    }
                    // What you typed stays in the box, without the keys.
                    if self.focus == Focus::Start {
                        self.focus = Focus::Cards;
                    }
                }
                if let Some(id) = self.listed_at(at) {
                    self.focus = Focus::Listed(id.clone());
                    return self.open_listed(&id);
                }
                if let Some(page) = self.cards.iter().position(|c| c.contains(at)) {
                    self.go(page);
                } else if self.name.contains(at) {
                    self.go_home();
                } else if self.list.contains(at) && self.parts().is_some() {
                    let k = usize::from(m.row - self.list.y) / ROWS;
                    if let Some(parts) = self.parts_mut() {
                        parts.choose(k);
                    }
                } else if self.list.contains(at) {
                    let k = self.top + usize::from(m.row - self.list.y) / ROWS;
                    if k < self.items().items.len() {
                        self.chosen[self.page as usize] = k;
                        // Its changes are shown already.
                        self.focus = Focus::Page;
                    }
                } else if let Some(k) = self.frames.iter().position(|c| c.contains(at)) {
                    self.go_to_column(k);
                    let (list, top) = self.columns[k];
                    let row = top + usize::from(m.row.saturating_sub(list.y));
                    if list.contains(at) && row < self.column(k).len() {
                        self.chosen[self.page as usize] = row;
                        self.enter();
                    }
                } else if let Some(k) = self.steps.iter().position(|s| s.0.contains(at)) {
                    let (list, top) = self.steps[k];
                    self.choose_in(k, top + usize::from(m.row - list.y));
                } else if self.pane.contains(at) {
                    self.enter();
                    if let Some(parts) = self.parts_mut() {
                        parts.reading = true;
                    }
                    // It is a click if it goes up where it went down.
                    if self.inner.contains(at) {
                        self.pressed = self.on_text(m);
                    }
                }
            }
            // The lists on a narrow screen. What is chosen stays.
            MouseDid::WheelUp | MouseDid::WheelDown if self.home() => {
                if !self.start.picking() {
                    self.away = match down {
                        true => self.away.saturating_add(WHEEL),
                        false => self.away.saturating_sub(WHEEL),
                    };
                }
            }
            MouseDid::WheelUp | MouseDid::WheelDown => {
                if self.pane.contains(at) {
                    self.wheel(down);
                } else if let Some(parts) = self.parts_mut() {
                    parts.step(down);
                } else if down {
                    self.choose(|n| n + 1);
                } else {
                    self.choose(|n| n.saturating_sub(1));
                }
            }
            MouseDid::Drag => {
                if let Some(from) = self.pressed {
                    // Past the edge, there is more to select.
                    if m.row < self.inner.top() {
                        self.wheel(false);
                    } else if m.row >= self.inner.bottom() {
                        self.wheel(true);
                    }
                    if let Some(to) = self.on_text(m) {
                        let margin = 0;
                        self.selection = Some(Selection { from, to, margin });
                    }
                }
            }
            MouseDid::Release => {
                if self.pressed.take().is_none() {
                    return Then::Stay;
                }
                match self.selection.filter(Selection::moved) {
                    Some(selection) => {
                        let text = copy::text(&selection, &self.text().0, self.framed());
                        if !text.trim().is_empty() {
                            self.copied = true;
                            return Then::Copy(text);
                        }
                    }
                    None => {
                        self.selection = None;
                        if let Some((.., Open::Story(story))) = &mut self.open {
                            story.click(m.row);
                        }
                    }
                }
            }
        }
        Then::Stay
    }

    /// The conversation under the box that is drawn at `at`.
    fn listed_at(&self, at: Position) -> Option<String> {
        let k = self.lists.iter().position(|(list, _)| list.contains(at))?;
        let (list, top) = self.lists[k];
        let row = top + usize::from(at.y - list.y);
        self.sections()[k].get(row).map(|t| t.id.clone())
    }
}
