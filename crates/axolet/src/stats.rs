//! How much you did with axolet: all of it in numbers, and the days of the last
//! year as a calendar.

use std::collections::BTreeMap;

use tui::buffer::look;
use tui::ratatui::buffer::Buffer;
use tui::ratatui::layout::Rect;
use tui::ratatui::text::{Line, Span};
use tui::{Spans, Style};
use types::Timestamp;

use crate::overview::Talk;
use crate::story::thousands;
use crate::text::local;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The weeks of the calendar, a column each: a year, and the days of the first
/// week that are more than that.
const WEEKS: i64 = 53;

/// The room for the names of the days.
const NAMES: u16 = 5;

/// The rows it needs: two of numbers, the months, the days and what the shades
/// mean, with an empty one between.
pub const HEIGHT: u16 = 13;

/// How a day is drawn: with no message, and then the more the darker. They
/// differ without colours too.
const SHADES: [&str; 5] = ["·", "░", "▒", "▓", "█"];

/// What was done in one day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Did {
    /// The messages you sent.
    pub sent: u64,
    pub input: u64,
    pub output: u64,
}

impl Did {
    fn add(&mut self, more: &Did) {
        self.sent += more.sent;
        self.input += more.input;
        self.output += more.output;
    }
}

/// The day of `ms`, where you are, as the days since 1970.
pub fn day(ms: u64) -> i64 {
    let ahead = local(ms).map_or(0, |tm| tm.tm_gmtoff * 1000);
    (ms as i64 + ahead).div_euclid(DAY_MS)
}

/// The month of `day`, from 0.
fn month(day: i64) -> usize {
    let date = Timestamp::from_ms((day.max(0) * DAY_MS) as u64).to_string();
    date[5..7].parse::<usize>().map_or(0, |month| month - 1)
}

#[derive(Default)]
pub struct Stats {
    conversations: usize,
    days: BTreeMap<i64, Did>,
    today: i64,
}

impl Stats {
    /// Those of `talks`, as it is `now`.
    pub fn of(talks: &[Talk], now: u64) -> Stats {
        let mut days: BTreeMap<i64, Did> = BTreeMap::new();
        for (day, did) in talks.iter().flat_map(|t| &t.days) {
            days.entry(*day).or_default().add(did);
        }
        Stats {
            conversations: talks.iter().filter(|t| !t.said.is_empty()).count(),
            days,
            today: day(now),
        }
    }

    fn all(&self) -> Did {
        let mut all = Did::default();
        self.days.values().for_each(|did| all.add(did));
        all
    }

    /// On how many days you sent a message.
    fn worked(&self) -> usize {
        self.days.values().filter(|did| did.sent > 0).count()
    }

    /// The most that matters of it, in a row.
    pub fn sum(&self) -> Spans {
        let all = self.all();
        vec![
            (
                Style::Plain,
                format!("{} tokens", thousands(all.input + all.output)),
            ),
            (
                Style::Dim,
                format!(" · {} worked", count(self.worked(), "day")),
            ),
        ]
    }

    /// How dark each day of the calendar with a message is, from 1 to 4: by how
    /// many of the others had fewer, so that one long day leaves the rest as
    /// they are.
    fn shades(&self, from: i64) -> BTreeMap<i64, usize> {
        let sent = self.days.range(from..=self.today);
        let sent: Vec<(i64, u64)> = sent
            .filter(|(_, did)| did.sent > 0)
            .map(|(day, did)| (*day, did.sent))
            .collect();
        let shade = |n: u64| {
            let up_to = sent.iter().filter(|(_, other)| *other <= n).count();
            (4 * up_to).div_ceil(sent.len())
        };
        sent.iter().map(|(day, n)| (*day, shade(*n))).collect()
    }

    pub fn draw(&self, area: Rect, buffer: &mut Buffer) {
        let plain = |text: String| Span::styled(text, look(Style::Plain));
        let bold = |text: String| Span::styled(text, look(Style::Bold));
        let dim = |text: String| Span::styled(text, look(Style::Dim));
        let all = self.all();
        let mut rows = vec![
            Line::from(vec![
                bold(format!("{} tokens", thousands(all.input + all.output))),
                dim(format!(
                    " · {} in · {} out",
                    thousands(all.input),
                    thousands(all.output)
                )),
            ]),
            Line::from(plain(format!(
                "{} · {} · {} worked",
                count(self.conversations, "conversation"),
                count(all.sent as usize, "message"),
                count(self.worked(), "day"),
            ))),
            Line::default(),
        ];

        // Weeks start on a Monday: 1970 did on a Thursday. This week is the
        // last, and with less room there are fewer before it.
        let monday = self.today - (self.today + 3).rem_euclid(7);
        let weeks = WEEKS.min(i64::from(area.width.saturating_sub(NAMES + 2)));
        let first = monday - 7 * (weeks - 1);
        let mut months = vec![' '; weeks.max(0) as usize];
        for week in 1..weeks {
            let of = month(first + 7 * week);
            let at = week as usize;
            // Where the month is another one, if its name fits.
            if of != month(first + 7 * (week - 1)) && at + 3 <= months.len() {
                for (k, c) in MONTHS[of].chars().enumerate() {
                    months[at + k] = c;
                }
            }
        }
        let months: String = months.into_iter().collect();
        rows.push(Line::from(dim(" ".repeat(NAMES.into()) + &months)));
        let shades = self.shades(first);
        for (k, name) in DAYS.into_iter().enumerate() {
            let mut row = vec![dim(format!("{name:<0$}", usize::from(NAMES)))];
            for week in 0..weeks {
                let day = first + 7 * week + k as i64;
                if day > self.today {
                    break;
                }
                row.push(shade(shades.get(&day).copied().unwrap_or(0)));
            }
            rows.push(Line::from(row));
        }
        rows.push(Line::default());
        let mut means = vec![dim("Messages you sent a day   less ".into())];
        means.extend((0..SHADES.len()).map(shade));
        means.push(dim(" more".into()));
        rows.push(Line::from(means));
        let width = area.width.saturating_sub(2);
        for (row, y) in rows.iter().zip(area.top()..area.bottom()) {
            buffer.set_line(area.x + 2, y, row, width);
        }
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const DAYS: [&str; 7] = ["Mon", "", "Wed", "", "Fri", "", "Sun"];

fn shade(k: usize) -> Span<'static> {
    let style = if k == 0 { Style::Border } else { Style::Math };
    Span::styled(SHADES[k], look(style))
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 2026-12-04, a Friday.
    pub(crate) const TODAY: i64 = 20_791;

    /// Those of a year with work now and then, and a day before it.
    pub(crate) fn stats() -> Stats {
        let did = |sent| Did {
            sent,
            input: 40_000 * sent,
            output: 900 * sent,
        };
        // More and more, and nothing at a weekend.
        let some = (0..365).filter(|k| k % 3 != 1 && (TODAY - k + 3).rem_euclid(7) < 5);
        let days = some.map(|k| (TODAY - k, did(1 + (365 - k as u64) / 40 * (k as u64 % 4))));
        Stats {
            conversations: 55,
            days: days.chain([(TODAY - 500, did(1000))]).collect(),
            today: TODAY,
        }
    }

    #[test]
    fn a_day_is_the_one_where_you_are_and_has_its_month() {
        let ms = |ts: &str| ts.parse::<Timestamp>().unwrap().as_ms();
        // At noon in UTC it is that day almost everywhere.
        let noon = ms("2026-12-04T12:00:00.000Z");
        assert!((TODAY..=TODAY + 1).contains(&day(noon)));
        assert_eq!(day(noon + DAY_MS as u64), day(noon) + 1);
        assert_eq!([TODAY - 4, TODAY - 3, TODAY + 28].map(month), [10, 11, 0]);
    }

    #[test]
    fn a_day_is_as_dark_as_few_others_had_more() {
        let of = |sent: &[u64]| {
            let did = |sent| Did {
                sent,
                ..Did::default()
            };
            let days = sent.iter().enumerate();
            let stats = Stats {
                days: days.map(|(k, n)| (TODAY - k as i64, did(*n))).collect(),
                today: TODAY,
                ..Stats::default()
            };
            stats
                .shades(TODAY - 9)
                .into_values()
                .rev()
                .collect::<Vec<_>>()
        };
        assert_eq!(of(&[1, 2, 3, 400]), [1, 2, 3, 4]);
        assert_eq!(of(&[5, 0, 5]), [4, 4]);
        assert_eq!(of(&[0]), [0; 0]);
        // One before the calendar changes nothing.
        assert_eq!(of(&[1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9]), [2, 4]);
    }
}
