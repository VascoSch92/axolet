use ::versions::{FileChange, Installed, Version};
use harness::env::{Check, Env, Is, RanIn};
use tui::buffer::snapshot;
use tui::keys::{Key, Mouse, MouseDid};
use types::{Commit, ConversationId, ConversationState, RunEnd, RunEnded, Snapshot, Timestamp};

use super::data::{ENVS, RL_ENVS};
use super::home::DOCS;
use super::plugins::OFF;
use super::versions::changed;
use super::*;
use crate::overview::{Agent, Candidate, Changes, Did, Plugin};
use crate::settings::tests::{manifest, settings, with_skills};
use crate::start::Folder;
use crate::{names, recent};

fn at(day: u32) -> Timestamp {
    format!("2026-12-{day:02}T10:15:02.123Z").parse().unwrap()
}

fn commit(c: char) -> Commit {
    Commit(c.to_string().repeat(40))
}

fn plugin(name: &str, description: &str, on: &[&'static str]) -> Plugin {
    Plugin {
        name: name.into(),
        is: Some(Installed {
            name: name.into(),
            path: format!("plugins/{name}"),
            description: description.into(),
        }),
        on: on.to_vec(),
    }
}

fn talk(id: &str, day: u32, version: char, said: &[&str]) -> Talk {
    Talk {
        id: id.into(),
        name: None,
        state: ConversationState::Idle,
        last: at(day),
        workspace: Some("/w/app".into()),
        snapshot: Some(Snapshot {
            commit: Some(commit('5')),
            left_out: 2,
            error: None,
        }),
        versions: vec![commit(version)],
        said: said.iter().map(|s| s.to_string()).collect(),
        allowed: 3,
        denied: 1,
        calls: 9,
        tokens: 1234,
        did: Default::default(),
        days: Default::default(),
        live: false,
        size: 0,
    }
}

/// Four conversations, one of them an env, and two
/// versions with a fork of the first, which has changes that are not
/// committed too. As it opens.
fn opened() -> Control {
    let old = Talk {
        snapshot: None,
        ..talk("conv_old", 1, 'a', &["Fix the \x1b[2J build"])
    };
    let big = Talk {
        snapshot: Some(Snapshot {
            error: Some("the workspace has more than 200 MB of files".into()),
            ..Snapshot::default()
        }),
        ..talk("conv_big", 4, 'b', &["Sort the photos"])
    };
    let task = "\nWrite a parser for dates, with tests for leap years\n\nUse no crate.";
    let version = |c, day, tags: &[&str], subject: &str| Version {
        commit: commit(c),
        at: at(day),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        subject: subject.into(),
        parents: if c == 'a' {
            Vec::new()
        } else {
            vec![commit('a')]
        },
        branches: match c {
            'b' => vec!["main".into()],
            'c' => vec!["cand/3f9a1c2e".into()],
            _ => Vec::new(),
        },
    };
    let seen = Overview {
        envs: Ok(Vec::new()),
        conversations: vec![
            big,
            talk("conv_full", 3, 'b', &[task, "Now run them"]),
            talk("conv_empty", 2, 'b', &[]),
            old,
        ],
        agent: Ok(Agent {
            live: commit('a'),
            versions: vec![
                version('b', 2, &["h/2026-12-02.1"], "Add policy-no-rm"),
                version('a', 1, &[], "axolet init"),
            ],
            graph: vec![
                version('c', 3, &[], "Try another policy"),
                version('b', 2, &["h/2026-12-02.1"], "Add policy-no-rm"),
                version('a', 1, &[], "axolet init"),
            ],
            changes: vec![Changes {
                dir: "/c/3f9a1c2e".into(),
                on: commit('c'),
                files: vec!["axolet.toml".into(), "new \u{1b}[2J.md".into()],
            }],
            candidates: vec![Candidate {
                state: "rejected".into(),
                id: "3f9a1c2e".into(),
                commit: commit('c'),
                dir: Some("/c/3f9a1c2e".into()),
                rejected: Some("it does not build".into()),
            }],
            manifest: Ok(manifest()),
            plugins: Ok(vec![
                plugin("policy-base", "Allows reads in the workspace.", &["policy"]),
                plugin("model-http", "", &["model", "context"]),
                Plugin {
                    name: "tool-typo".into(),
                    is: None,
                    on: vec!["tool"],
                },
                plugin("tool-old", "An old \x1b[2J tool.", &[]),
            ]),
            untrained: None,
        }),
        unread: Vec::new(),
    };
    let now = at(4).as_ms() + 3 * 60 * 60 * 1000;
    Control::new(
        seen,
        "/s".into(),
        Some("/no/source".into()),
        "/w/app".into(),
        now,
    )
}

/// The same, on the cards.
fn home() -> Control {
    let mut control = opened();
    control.key(Key::Up);
    control
}

/// The same, on the first page.
fn control() -> Control {
    let mut control = home();
    control.key(Key::Char('1'));
    control
}

/// The screen after `keys`, on `width` by `height`.
fn drawn(control: &mut Control, keys: &[Key], width: u16, height: u16) -> Buffer {
    for key in keys {
        control.key(key.clone());
        // A press here is a click.
        if let Key::Mouse(m) = key
            && m.what == MouseDid::Press
        {
            control.key(mouse(MouseDid::Release, m.col, m.row));
        }
    }
    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    control.draw(&mut buffer);
    buffer
}

/// A click: down, then up.
fn click(control: &mut Control, col: u16, row: u16) {
    for what in [MouseDid::Press, MouseDid::Release] {
        assert_eq!(control.key(mouse(what, col, row)), Then::Stay);
    }
}

fn after(control: &mut Control, keys: &[Key], width: u16, height: u16) -> String {
    snapshot(&drawn(control, keys, width, height), false)
}

/// The same, with what it does.
fn tap(control: &mut Control, col: u16, row: u16) -> Then {
    assert_eq!(control.key(press(col, row)), Then::Stay);
    control.key(mouse(MouseDid::Release, col, row))
}

fn press(col: u16, row: u16) -> Key {
    mouse(MouseDid::Press, col, row)
}

fn mouse(what: MouseDid, col: u16, row: u16) -> Key {
    Key::Mouse(Mouse { what, col, row })
}

#[test]
fn each_page_wide_and_narrow() {
    let mut all: Vec<String> = ['1', '2', '3']
        .iter()
        .flat_map(|&page| [(110, 16), (44, 12)].map(|(w, h)| (page, w, h)))
        .map(|(page, w, h)| after(&mut control(), &[Key::Char(page)], w, h))
        .collect();
    // Once with how it looks.
    let looks = drawn(&mut control(), &[Key::Char('1')], 100, 9);
    all.push(snapshot(&looks, true));
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn what_one_of_each_page_opens_on() {
    let rows = [
        // An env, changes, a fork, and a version.
        vec![Key::Char('1'), Key::Right, Key::Enter],
        vec![Key::Char('2'), Key::Enter],
        vec![Key::Char('2'), Key::Down, Key::Enter],
        vec![Key::Char('2'), Key::Down, Key::Down, Key::Enter],
        // A plugin, one that says nothing, one that is missing, one that
        // is off, and a step with none.
        vec![Key::Char('3'), Key::Right, Key::Right],
        vec![Key::Char('3')],
        vec![Key::Char('3'), Key::Right, Key::Right, Key::Right],
        vec![
            Key::Char('3'),
            Key::Right,
            Key::Right,
            Key::Right,
            Key::Down,
        ],
        vec![Key::Char('3'), Key::Down],
    ];
    let all = rows.map(|keys| after(&mut control(), &keys, 80, 20));
    insta::assert_snapshot!(all.join("\n"));
}

/// An env that was made of the second conversation, with two tests and two
/// runs, and one that training holds back.
fn envs() -> Vec<Env> {
    let test = |command: &str, prints: &str| Check {
        command: command.into(),
        prints: prints.into(),
    };
    let ended = RunEnded {
        end: RunEnd::Finished,
        tokens: 12_345,
        wall_ms: 65_000,
    };
    let run = |day, provider: Option<&str>, ended| RanIn {
        began: at(day),
        version: commit('b'),
        provider: provider.map(Into::into),
        ended,
    };
    let is = Is {
        prompt: "Write a parser for dates\n\nUse no \x1b[2J crate.".into(),
        image: format!(
            "docker.io/library/python:3.13-slim@sha256:{}",
            "6".repeat(64)
        ),
        seconds: 900,
        memory_mb: 2048,
        leave_out: vec!["notes".into()],
        tests: vec![
            test("python3 leap.py", "366\n\x1b[2J365\n"),
            test("python3 empty.py", "none\n"),
        ],
        runs: vec![run(5, None, None), run(4, Some("mine"), Some(ended))],
    };
    let env = |id: &str, is| Env {
        id: id.into(),
        conversation: ConversationId("conv_full".into()),
        is,
    };
    vec![env("env_3f9a1c2e5b70", Some(is)), env("env_held", None)]
}

/// The one at `k` of them, open.
fn open_env(k: usize) -> Control {
    let mut c = control();
    c.seen.envs = Ok(envs());
    c.go(Page::Data as usize);
    c.go_to_column(ENVS);
    c.chosen[Page::Data as usize] = k;
    let parts = c.all_parts(c.column(ENVS)[k]);
    c.open = Some((Page::Data, k, Open::Env(parts)));
    c.focus = Focus::Inside;
    c
}

#[test]
fn an_env_opens_in_parts_with_a_window_on_the_chosen_one() {
    let mut c = open_env(0);
    let mut all = vec![after(&mut c, &[], 100, 26)];
    for _ in 0..4 {
        all.push(after(&mut c, &[Key::Down], 100, 26));
    }
    // There is no other below, and with less room the window is below.
    all.push(after(&mut c, &[Key::Down, Key::Up], 44, 16));
    all.push(after(&mut open_env(1), &[], 100, 12));
    // The columns, and its card.
    c = control();
    c.seen.envs = Ok(envs());
    all.push(after(&mut c, &[Key::Char('1'), Key::Right], 110, 14));
    c.go_home();
    all.push(after(&mut c, &[Key::Up], 100, 14));
    c.seen.envs = Err("training is at work".into());
    all.push(after(&mut c, &[Key::Char('1')], 110, 10));
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn the_keys_and_the_mouse_go_through_the_parts_of_an_env() {
    let mut c = open_env(0);
    let at = |c: &Control| c.parts().map(|p| (p.at, p.reading, p.top));
    drawn(&mut c, &[Key::Up, Key::Down, Key::Down, Key::Down], 100, 14);
    assert_eq!(at(&c), Some((3, false, 0)));
    // Enter gives the keys to the window, which scrolls no further than its end.
    drawn(&mut c, &[Key::Enter, Key::End], 100, 14);
    let (_, reading, top) = at(&c).unwrap();
    assert!(reading && top > 0);
    // Each back is one step: to the parts, to the columns, and home.
    c.key(Key::Escape);
    assert_eq!(at(&c), Some((3, false, top)));
    c.key(Key::Escape);
    assert_eq!((at(&c), c.home(), c.column), (None, false, ENVS));
    c.key(Key::Escape);
    assert!(c.home());

    let mut c = open_env(0);
    drawn(&mut c, &[], 100, 14);
    let (list, inner) = (c.list, c.inner);
    tap(&mut c, list.x + 2, list.y + 6);
    assert_eq!(at(&c), Some((3, false, 0)));
    drawn(&mut c, &[], 100, 14);
    // Over the window the wheel scrolls it, and else it goes to another part.
    c.key(mouse(MouseDid::WheelDown, inner.x, inner.y));
    assert_eq!(at(&c), Some((3, false, 3)));
    c.key(mouse(MouseDid::WheelUp, list.x, list.y));
    assert_eq!(at(&c), Some((2, false, 0)));
    // What is dragged over in the window is copied.
    drawn(&mut c, &[Key::Up, Key::Up], 100, 14);
    c.key(press(inner.x, inner.y));
    c.key(mouse(MouseDid::Drag, inner.x + 40, inner.y));
    let copied = c.key(mouse(MouseDid::Release, inner.x + 40, inner.y));
    assert_eq!(copied, Then::Copy("Write a parser for dates".into()));
}

#[test]
fn the_columns_of_data_mark_the_same_conversation() {
    let mut c = control();
    // The second trajectory is the only env, so it is marked there.
    let mut all = vec![snapshot(
        &drawn(&mut c, &[Key::Char('1'), Key::Down], 110, 14),
        true,
    )];
    c.key(Key::Right);
    assert_eq!((c.column, c.chosen[0]), (1, 0));
    // Back on the same one, and not on the first.
    c.key(Key::Left);
    assert_eq!((c.column, c.chosen[0]), (0, 1));
    // Right stops at the last, which is empty: nothing opens.
    for _ in 0..3 {
        c.key(Key::Right);
    }
    c.key(Key::Enter);
    assert_eq!((c.column, c.inside()), (2, false));
    // From the first, left goes home, and Escape does from any.
    c.key(Key::Escape);
    assert!(c.home());
    c.go(0);
    for _ in 0..3 {
        c.key(Key::Left);
    }
    assert!(c.home());
    // With no files kept, it says why.
    for t in &mut c.seen.conversations {
        t.snapshot = None;
    }
    all.push(after(&mut c, &[Key::Up, Key::Char('1')], 80, 16));
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn what_is_read_again_keeps_what_is_chosen_on_each_page() {
    // The settings are read again each time they open.
    for (page, name) in PAGES.into_iter().take(3) {
        let mut c = control();
        c.go(page as usize);
        (c.step, c.chosen) = (3, [1, 1, 0, 0]);
        let was = c.all(page)[c.chosen[page as usize]].clone();
        let mut seen = opened().seen;
        seen.conversations
            .insert(0, talk("conv_new", 5, 'b', &["New"]));
        let agent = seen.agent.as_mut().unwrap();
        let new = Version {
            commit: commit('d'),
            ..agent.graph[0].clone()
        };
        agent.graph.insert(0, new);
        let plugins = agent.plugins.as_mut().unwrap();
        plugins.insert(0, plugin("tool-new", "", &["tool"]));
        c.renew(seen, c.now);
        let k = c.chosen[page as usize];
        assert_eq!(c.all(page)[k], was, "{name}");
        assert_ne!(k, 0, "{name}: it moved down");
    }
}

#[test]
fn a_click_in_a_column_of_data_opens_one() {
    let mut c = control();
    let shown = after(&mut c, &[Key::Char('1')], 110, 16);
    let row = shown.lines().position(|l| l.contains("Write a parser"));
    let row = row.unwrap() as u16;
    // In the empty column nothing opens, but the keys go there.
    after(&mut c, &[press(80, row)], 110, 16);
    assert_eq!((c.column, c.inside()), (2, false));
    // The env is the first of its column.
    let env = shown.lines().position(|l| {
        let cells: Vec<char> = l.chars().collect();
        cells[40..].iter().collect::<String>().contains("Write")
    });
    let shown = after(&mut c, &[press(45, env.unwrap() as u16)], 110, 16);
    assert!(c.inside() && c.column == 1);
    assert!(shown.contains("Data › Env"), "{shown}");
    // Left goes back to the column, and then to the one before.
    c.key(Key::Left);
    assert_eq!((c.column, c.inside()), (1, false));
    c.key(Key::Left);
    assert_eq!(c.column, 0);
}

#[test]
fn the_plugins_are_in_the_steps_of_a_turn_and_of_training() {
    let mut c = control();
    let policy = Did {
        allowed: 2,
        asked: 1,
        ..Did::default()
    };
    for t in c.seen.conversations.iter_mut().take(2) {
        t.did = [("policy-base".into(), policy.clone())].into();
    }
    let missing = Plugin {
        is: None,
        ..plugin("no-task-ids", "", &["validator"])
    };
    let agent = c.seen.agent.as_mut().ok().unwrap();
    agent.plugins.as_mut().unwrap().extend([
        plugin("tool-a", "", &["tool"]),
        plugin("tool-b", "", &["tool"]),
        plugin("attrib-trace", "Says why.", &["attributor"]),
        plugin("search-policy", "", &["search"]),
        missing,
    ]);
    let keys = [Key::Char('3'), Key::Right, Key::Right];
    let mut all = vec![snapshot(&drawn(&mut c, &keys, 110, 24), true)];
    // Up and down go through a step, then to the one in the other row.
    let ways = [
        (Key::Right, (3, 0)),
        (Key::Down, (3, 1)),
        (Key::Down, (3, 2)),
        (Key::Down, (OFF, 0)),
        (Key::Right, (OFF, 0)),
        (Key::Left, (6, 0)),
        (Key::Up, (2, 0)),
        (Key::Up, (2, 0)),
    ];
    for (key, at) in ways {
        c.key(key);
        assert_eq!((c.step, c.chosen[2]), at);
    }
    // With less room, what is chosen is still in sight.
    c.choose_in(3, 2);
    all.push(after(&mut c, &[], 50, 18));
    assert!(all[1].contains("▌ tool-b"));
    // A click chooses.
    let shown = after(&mut c, &[], 80, 24);
    let row = shown.lines().position(|l| l.contains("search-policy"));
    tap(&mut c, 26, row.unwrap() as u16);
    assert_eq!((c.step, c.inside()), (5, false));
    // With none off any more, the keys leave that step.
    c.choose_in(OFF, 0);
    let agent = c.seen.agent.as_mut().ok().unwrap();
    agent.untrained = Some("train.toml: it lacks gate.cap".into());
    agent.plugins = Ok(vec![plugin("chat", "", &["messages"])]);
    after(&mut c, &[], 80, 24);
    assert_eq!(c.step, 0);
    all.push(after(&mut c, &[Key::Down], 80, 24));
    for key in [Key::Escape, Key::Left] {
        c.go(2);
        c.choose_in(0, 0);
        c.key(key);
        assert!(c.home());
    }
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn on_a_narrow_screen_the_plugins_are_one_list() {
    let mut c = control();
    let mut all = vec![after(&mut c, &[Key::Char('3')], 44, 30)];
    // Down goes through all of them, and those that are off are the last.
    let mut went = vec![(c.step, c.chosen[2])];
    for _ in 0..9 {
        c.key(Key::Down);
        went.push((c.step, c.chosen[2]));
    }
    let steps = (0..=OFF).map(|step| (step, 0));
    assert_eq!(went[..=OFF], steps.collect::<Vec<_>>());
    assert_eq!(went[OFF + 1..], [(OFF, 0); 2]);
    // With less room it is in sight, and a click chooses.
    all.push(after(&mut c, &[], 44, 16));
    let shown = all[1].lines().position(|l| l.contains("tool-typo"));
    assert_eq!(shown, None);
    c.key(Key::Up);
    all.push(after(&mut c, &[], 44, 30));
    let row = all[2].lines().position(|l| l.contains("tool-typo"));
    tap(&mut c, 20, row.unwrap() as u16);
    assert_eq!((c.step, c.chosen[2]), (3, 0));
    // Up goes back to the first.
    after(&mut c, &vec![Key::Up; 9], 44, 30);
    assert_eq!((c.step, c.chosen[2]), (0, 0));
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn a_source_or_a_log_that_cannot_be_read_is_said() {
    let mut c = control();
    c.seen.agent = Err("/no/source is not a git repo".into());
    c.seen.unread = vec!["conv_x: corrupt".into()];
    let all = ['1', '2', '3'].map(|page| after(&mut c, &[Key::Char(page)], 60, 9));
    insta::assert_snapshot!(all.join("\n"));
    // There is nothing to open.
    c.key(Key::Right);
    assert!(!c.inside() && c.open.is_none());
}

#[test]
fn the_choice_stays_in_the_list_and_in_sight() {
    let mut c = control();
    // Room for one of the column.
    let last = after(&mut c, &[Key::End, Key::Down, Key::PageDown], 60, 9);
    assert!(last.contains("◉ Fix the"), "{last}");
    let first = after(&mut c, &[Key::PageUp, Key::Home, Key::Up], 60, 9);
    assert!(first.contains("◉ Sort the photos"), "{first}");
    // Each page keeps its own, and Escape goes back to it.
    c.key(Key::Down);
    for key in [Key::Char('2'), Key::Char('1'), Key::Char('v')] {
        c.key(key);
    }
    assert!(c.inside());
    c.key(Key::Escape);
    assert_eq!((c.chosen, c.inside()), ([1, 0, 0, 0], false));
    // A list that got shorter, and one that is empty.
    c.seen.conversations.truncate(1);
    assert!(after(&mut c, &[], 60, 9).contains("Sort the photos"));
    c.seen.conversations.clear();
    c.open = None;
    assert_eq!(c.key(Key::Enter), Then::Stay);
    after(&mut c, &[Key::Down, Key::Char('v')], 60, 9);
    assert!(!c.inside() && c.open.is_none());
}

#[test]
fn a_click_opens_one_and_the_wheel_moves() {
    let mut c = control();
    // The frames, the name and the keys choose nothing.
    after(&mut c, &[Key::Char('2')], 110, 20);
    let list = c.list;
    for row in [0, 1, list.y - 1, list.bottom(), 19] {
        tap(&mut c, list.x, row);
        assert_eq!(c.chosen[1], 0, "{row}");
        after(&mut c, &[Key::Char('2')], 110, 20);
    }
    // The first row of the second, then the one that leads to the third. The
    // keys stay in the graph, also from the window.
    for row in [2, 3] {
        c.key(Key::Home);
        c.key(Key::Enter);
        let shown = after(&mut c, &[press(list.x + 3, list.y + row)], 110, 20);
        assert!(shown.contains("◉ Try another policy"), "{shown}");
        assert!(shown.contains("axolet run --version cccccccc"), "{shown}");
        assert!(!c.inside());
    }
    c.key(mouse(MouseDid::WheelUp, list.x, list.y));
    assert_eq!(c.chosen[1], 0);
    // On the window it scrolls what is there, and chooses nothing.
    after(&mut c, &[Key::Down], 110, 10);
    let wheel = mouse(MouseDid::WheelDown, c.inner.x, c.inner.y);
    let shown = after(&mut c, &[wheel], 110, 10);
    assert!(!shown.contains("2026-12-03 10:15"), "{shown}");
    assert_eq!((c.chosen[1], c.inside()), (1, false));
}

#[test]
fn a_card_for_each_page_wide_and_narrow() {
    let mut all = vec![
        snapshot(&drawn(&mut home(), &[], 120, 24), true),
        after(&mut home(), &[Key::Down], 80, 13),
        after(&mut home(), &[Key::Right], 44, 22),
        after(&mut home(), &[], 44, 12),
    ];
    let mut c = home();
    c.seen.agent = Err("/no/source is not a git repo".into());
    c.seen.unread = vec!["conv_x: corrupt".into()];
    all.push(after(&mut c, &[], 88, 16));
    c.seen.conversations.clear();
    all.push(after(&mut c, &[], 88, 16));
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn the_cards_open_the_pages_and_escape_goes_back() {
    let mut c = home();
    let shown = after(&mut c, &[], 88, 18);
    for (k, (_, name)) in PAGES.iter().enumerate().take(3) {
        // A click on the card, by its name.
        let (y, row) = shown
            .lines()
            .enumerate()
            .find(|(_, row)| row.contains(&format!(" {name} ")))
            .unwrap();
        let col = row[..row.find(name).unwrap()].chars().count() as u16;
        let page = after(&mut c, &[press(col, y as u16 + 1)], 88, 18);
        assert!(page.contains(&format!(" axolet › {name}")), "{page}");
        assert!(!c.home() && c.at() == k);
        // Escape goes to the list, then to the cards, on the same one.
        // In the data, right goes to the next column; and a plugin is all
        // in sight, with nothing to go back from.
        match PAGES[k].0 {
            Page::Data => c.key(Key::Char('v')),
            _ => c.key(Key::Right),
        };
        if PAGES[k].0 != Page::Plugins {
            c.key(Key::Escape);
        }
        assert!(!c.home() && !c.inside());
        assert_eq!(
            after(&mut c, &[Key::Escape], 88, 18).lines().nth(1),
            shown.lines().nth(1)
        );
        // In the box, with the cards above it.
        assert!(c.home() && c.at() == k && c.focus == Focus::Start);
        c.key(Key::Up);
    }
    // With the keys, which stop at the ends.
    for key in [
        Key::Right,
        Key::Left,
        Key::Left,
        Key::Left,
        Key::Right,
        Key::Enter,
    ] {
        c.key(key);
    }
    assert!(!c.home() && c.at() == 1);
    // Two by two, up and down go a row, and to the box and back.
    c.key(Key::Escape);
    c.key(Key::Up);
    after(&mut c, &[], 80, 13);
    let mut seen = Vec::new();
    for key in [Key::Down, Key::Down, Key::Up, Key::Left, Key::Up, Key::Up] {
        c.key(key);
        seen.push(c.at());
    }
    assert_eq!(seen, [3, 3, 3, 2, 0, 0]);
    // Under the last row is the box, and up from it the card you left.
    for (width, height, downs) in [(200, 50, 2), (80, 18, 2), (44, 30, 4)] {
        let mut c = home();
        after(&mut c, &[], width, height);
        for _ in 1..downs {
            c.key(Key::Down);
            assert!(c.focus != Focus::Start, "{width}");
        }
        let last = c.at();
        c.key(Key::Down);
        assert!(c.focus == Focus::Start, "{width}");
        c.key(Key::Char('q'));
        c.key(Key::Up);
        assert!(
            c.home() && c.focus != Focus::Start && c.at() == last,
            "{width}"
        );
    }
    c.key(Key::Char('1'));
    // The name goes back, from inside too; elsewhere there is nothing.
    after(&mut c, &[Key::Char('v')], 88, 18);
    assert!(c.inside());
    after(&mut c, &[press(3, 0)], 88, 18);
    assert!(c.home() && !c.inside());
    after(
        &mut c,
        &[press(3, 0), mouse(MouseDid::WheelDown, 3, 4)],
        88,
        18,
    );
    assert!(c.home() && c.chosen == [0; 4]);
}

#[test]
fn what_a_version_changed_is_by_plugin() {
    let file = |path: &str, added, removed| FileChange {
        path: path.into(),
        added,
        removed,
    };
    let files = [
        file("axolet.toml", 2, 1),
        file("plugins/tool-mcp/src/lib.rs", 210, 4),
        file("plugins/tool-mcp/new \x1b[2J.md", 7, 0),
        file("plugins/Cargo.lock", 0, 12),
        file("wit/world.wit", 1, 0),
    ];
    let rows: Vec<String> = changed(&files)
        .iter()
        .map(|row| row.iter().map(|(_, text)| text.as_str()).collect())
        .collect();
    let said = [
        "  +2  -1  axolet.toml",
        "  +0 -12  plugins/Cargo.lock",
        "+217  -4  plugins/tool-mcp  2 files",
        "  +1  -0  wit",
    ];
    assert_eq!(rows, said);
}

#[test]
fn a_drag_in_the_window_copies_what_it_goes_over() {
    let mut c = control();
    after(&mut c, &[Key::Char('2'), Key::Down, Key::Down], 110, 20);
    let Rect { x, y, .. } = c.inner;
    // From the date to past the end of the next row.
    let date = x + 12;
    c.key(press(date, y));
    c.key(mouse(MouseDid::Drag, 109, y + 1));
    let marked = drawn(&mut c, &[], 110, 20);
    let on = |x, y| marked[(x, y)].modifier.contains(Modifier::REVERSED);
    assert!(on(date, y) && !on(date - 1, y) && !on(109, y));
    let copied = c.key(mouse(MouseDid::Release, 109, y + 1));
    let text = "2026-12-02 10:15 ·\nh/2026-12-02.1 · ran 3 times";
    assert_eq!(copied, Then::Copy(text.into()));
    assert!(after(&mut c, &[], 110, 20).contains("Copied"));
    // A key ends it, and so does a click.
    assert!(!after(&mut c, &[Key::Up], 110, 20).contains("Copied"));
    assert!(c.selection.is_none());
    click(&mut c, date, y);
    assert!(c.selection.is_none() && !c.copied);
    // From outside of the window, there is nothing to copy.
    c.key(press(1, 12));
    c.key(mouse(MouseDid::Drag, 60, y));
    assert_eq!(c.key(mouse(MouseDid::Release, 60, y)), Then::Stay);
}

#[test]
fn a_drag_faster_than_the_screen_selects_what_is_under_the_mouse() {
    let mut c = control();
    after(&mut c, &[Key::Char('2'), Key::Down, Key::Down], 110, 10);
    let Rect { x, y, height, .. } = c.inner;
    c.key(press(x, y));
    // Past the end many times, with nothing drawn, then back in.
    for _ in 0..50 {
        c.key(mouse(MouseDid::Drag, 109, 9));
    }
    c.key(mouse(MouseDid::Drag, 109, y + 1));
    let to = c.selection.unwrap().to.0;
    let (rows, _) = c.text();
    assert!(rows.len() > height.into());
    assert_eq!(to, rows.len() - usize::from(height) + 1);
}

#[test]
fn a_drag_past_the_edge_scrolls_and_goes_on() {
    let mut c = control();
    after(&mut c, &[Key::Char('2'), Key::Down, Key::Down], 110, 10);
    c.key(press(c.inner.x, c.inner.y));
    let mut before = String::new();
    loop {
        c.key(mouse(MouseDid::Drag, 109, 9));
        let now = after(&mut c, &[], 110, 10);
        if now == before {
            break;
        }
        before = now;
    }
    let Then::Copy(text) = c.key(mouse(MouseDid::Release, 109, 9)) else {
        panic!("nothing copied");
    };
    for part in ["bbbbbbbb", "is not a git repo", "axolet rollback bbbbbbbb"] {
        assert!(text.contains(part), "{text}");
    }
}

#[test]
fn the_box_starts_a_conversation_and_enter_goes_on_with_one() {
    let mut c = home();
    c.start.set_folders(vec![
        Folder {
            path: "/w/app".into(),
            last: Some(c.now - 60_000),
        },
        Folder {
            path: "/w/web".into(),
            last: None,
        },
    ]);
    // The keys are text now, those of the pages too.
    let text = "q1 r\u{1b}n".chars().map(Key::Char);
    let keys: Vec<Key> = [Key::Char('n')].into_iter().chain(text).collect();
    let mut all = vec![after(&mut opened(), &[], 90, 18)];
    all.push(snapshot(&drawn(&mut c, &keys, 90, 18), true));
    all.push(after(&mut c, &[Key::Tab, Key::Down], 90, 18));
    c.key(Key::Enter);
    let started = c.key(Key::Enter);
    let chat = Chat::New {
        folder: "/w/web".into(),
        message: "q1 rn".into(),
    };
    assert_eq!(started, Then::Chat(chat));
    // Said until the chat is there.
    c.busy = Some("Starting…");
    let shown = after(&mut c, &[], 90, 18);
    assert!(shown.contains("Starting…") && !shown.contains("ctrl-j"));
    c.busy = None;
    let Then::Chat(chat) = started else {
        unreachable!()
    };
    // It could not run: why, and the message is still there.
    let now = c.now;
    let why = Err("no \u{1b}[2J key".into());
    c.came_back(&chat, why, home().seen, now);
    all.push(after(&mut c, &[], 90, 18));
    insta::assert_snapshot!(all.join("\n"));
    assert!(!after(&mut c, &[Key::Left], 90, 18).contains("[2J key"));
    assert!(c.focus == Focus::Start);
    // A Ctrl-C before it was sent: it is there too, though a
    // conversation started.
    let with = |id: &str, said: &[&str]| {
        let mut seen = home().seen;
        seen.conversations.insert(0, talk(id, 5, 'b', said));
        seen
    };
    c.came_back(&chat, Ok(()), with("conv_none", &[]), now);
    assert!(after(&mut c, &[], 90, 18).contains("❯ q1 rn"));
    // It was sent, and then the chat broke: not to send twice.
    let sent = with("conv_sent", &["q1 rn"]);
    c.came_back(&chat, Err("disk full".into()), sent, now);
    let shown = after(&mut c, &[], 90, 18);
    assert!(shown.contains("What should axolet do?") && shown.contains("disk full"));
    // And ready for the next one.
    assert!(c.focus == Focus::Start);
    let slash: Vec<Key> = "/clear".chars().map(Key::Char).collect();
    let said = after(&mut c, &[&slash[..], &[Key::Enter]].concat(), 90, 18);
    assert!(said.contains("/clear is not a command here"), "{said}");
    c.key(Key::Up);
    assert_eq!(c.key(Key::Char('q')), Then::Leave);

    // In Data, from the trajectories and from inside of one, and nowhere else.
    c.renew(home().seen, now);
    c.key(Key::Char('1'));
    c.key(Key::Down);
    let on = || Then::Chat(Chat::Resume("conv_full".into()));
    assert_eq!(c.key(Key::Enter), on());
    after(&mut c, &[Key::Char('v')], 90, 18);
    assert!(c.inside());
    assert_eq!(c.key(Key::Enter), on());
    let chat = Chat::Resume("conv_full".into());
    c.came_back(&chat, Ok(()), home().seen, now);
    assert_eq!(c.chosen[0], 0);
    c.go_to_column(ENVS);
    assert_eq!(c.key(Key::Enter), Then::Stay);
    c.key(Key::Escape);
    c.go_to_column(TRAJECTORIES);
    assert_eq!(c.key(Key::Char('2')), Then::Stay);
    assert_eq!(c.key(Key::Enter), Then::Stay);
    c.key(Key::Escape);
    // From a list, n goes to the box.
    c.key(Key::Char('n'));
    assert!(c.focus == Focus::Start);
}

#[test]
fn a_click_types_in_the_box_or_picks_the_folder() {
    let mut c = home();
    c.start.set_folders(vec![Folder {
        path: "/w/web".into(),
        last: None,
    }]);
    let shown = after(&mut c, &[], 120, 24);
    let row =
        |shown: &str, text: &str| shown.lines().position(|l| l.contains(text)).unwrap() as u16;
    let (ask, place) = (row(&shown, "What should"), row(&shown, "What should") + 1);
    after(&mut c, &[press(30, ask)], 120, 24);
    assert!(c.focus == Focus::Start && !c.start.picking());
    let list = after(&mut c, &[press(30, place)], 120, 24);
    assert!(c.start.picking());
    after(&mut c, &[press(30, row(&list, "/w/web"))], 120, 24);
    assert!(!c.start.picking() && c.start.folder == Path::new("/w/web"));
    // Outside the list closes it, and a card opens its page.
    after(
        &mut c,
        &[Key::Tab, press(20, row(&shown, " Data ") + 1)],
        120,
        24,
    );
    assert!(c.home() && !c.start.picking());
    tap(&mut c, 20, row(&shown, " Data ") + 1);
    assert!(!c.home() && c.focus != Focus::Start);
}

#[test]
fn the_home_page_is_in_the_middle_and_does_not_move_while_you_type() {
    let mut c = home();
    let shown = drawn(&mut c, &[], 200, 60);
    let cells = shown.content.iter().enumerate();
    let used: Vec<(usize, usize)> = cells
        // Without the axolotl, which is beside the cards.
        .filter(|(_, cell)| !" ▀▄█".contains(cell.symbol()))
        .map(|(k, _)| (k % 200, k / 200))
        // Without the keys.
        .filter(|(_, y)| *y < 59)
        .collect();
    let (left, right) = (
        used.iter().map(|c| c.0).min().unwrap(),
        used.iter().map(|c| c.0).max().unwrap(),
    );
    let (top, bottom) = (used[0].1, used[used.len() - 1].1);
    assert_eq!((left, 199 - right), (56, 56));
    assert!(top.abs_diff(58 - bottom) <= 1, "{top} {bottom}");
    // The keys too, whatever they are.
    for keys in [&[][..], &[Key::Up], &[Key::Char('1')], &[Key::Right]] {
        let shown = after(&mut c, keys, 200, 60);
        let keys = shown.lines().last().unwrap().trim_end_matches('┊');
        let left = keys.len() - keys.trim_start().len();
        let right = keys.len() - keys.trim_end().len();
        assert!(left.abs_diff(right) <= 1 && left > 40, "{keys:?}");
    }
    let mut c = opened();
    after(&mut c, &[], 200, 60);
    let before = c.cards;
    c.key(Key::Char('n'));
    c.key(Key::Paste("one\ntwo\nthree\nfour".into()));
    assert!(after(&mut c, &[], 200, 60).contains("four"));
    assert_eq!(c.cards, before);
}

#[test]
fn the_axolotl_is_beside_the_cards_if_there_is_room() {
    let screens = [
        (120, 30, Pose::Looks),
        (120, 30, Pose::Blinks),
        (120, 30, Pose::Folds),
        (96, 30, Pose::Looks),
        (95, 30, Pose::Looks),
        (120, 12, Pose::Looks),
    ];
    let all = screens.map(|(width, height, pose)| {
        let mut c = home();
        c.pose = pose;
        let shown = snapshot(&drawn(&mut c, &[], width, height), false);
        let rows = shown.lines().filter(|row| row.contains(['▀', '▄', '█']));
        rows.map(|row| row.chars().take(30).collect::<String>() + "\n")
            .collect::<String>()
    });
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn a_conversation_is_renamed_under_the_box_and_in_data() {
    let (_tmp, mut c) = with_pins();
    c.key(Key::Down);
    c.focus = Focus::Listed("conv_full".into());
    let typed = |c: &mut Control, text: &str| {
        text.chars().for_each(|x| {
            c.key(Key::Char(x));
        })
    };
    // Its name is gone from its place, and what you type is there.
    let mut all = vec![after(&mut c, &[Key::Char('R')], 90, 26)];
    typed(&mut c, "Date parser q");
    all.push(after(&mut c, &[], 90, 26));
    assert_eq!(c.key(Key::Enter), Then::Stay);
    assert!(c.over.is_none());
    all.push(after(&mut c, &[], 90, 26));
    let name = |c: &Control| {
        let mut talks = c.seen.conversations.iter();
        talks.find(|t| t.id == "conv_full").unwrap().name.clone()
    };
    assert_eq!(name(&c).as_deref(), Some("Date parser q"));
    // Escape, and Enter with nothing typed, leave it as it was.
    for keys in [
        &[Key::Char('R'), Key::Char('x'), Key::Escape][..],
        &[Key::Char('R'), Key::Char(' '), Key::Enter],
    ] {
        let shown = after(&mut c, keys, 90, 26);
        assert!(shown.contains("▌ Date parser q"), "{shown}");
    }
    // The same in the data, also from inside of one.
    c.go(0);
    let k = c
        .seen
        .conversations
        .iter()
        .position(|t| t.id == "conv_full");
    c.chosen[0] = k.unwrap();
    c.enter();
    c.key(Key::Char('R'));
    typed(&mut c, "Dates");
    all.push(after(&mut c, &[], 90, 16));
    c.key(Key::Enter);
    assert_eq!(name(&c).as_deref(), Some("Dates"));
    // A name longer than its place shows its end.
    c.key(Key::Char('R'));
    typed(&mut c, &"a long name ".repeat(20));
    for (width, height) in [(1, 1), (3, 2), (9, 4), (90, 16), (200, 60)] {
        after(&mut c, &[], width, height);
    }
    insta::assert_snapshot!(all.join("\n"));
}

/// As it opens, over a store where pins can be kept.
fn with_pins() -> (tempfile::TempDir, Control) {
    let tmp = tempfile::tempdir().unwrap();
    let mut c = opened();
    c.store = tmp.path().into();
    c.pins = Pins::read(tmp.path());
    (tmp, c)
}

#[test]
fn the_conversations_under_the_box_are_chosen_opened_and_pinned() {
    let (_tmp, mut c) = with_pins();
    // One waits for an answer, one runs, and one has nothing sent.
    let asks = ConversationState::AwaitingAnswer;
    (c.seen.conversations[1].state, c.seen.conversations[1].live) = (asks, true);
    let mut all = vec![snapshot(&drawn(&mut c, &[Key::Down], 90, 26), true)];
    let on = |c: &Control| match &c.focus {
        Focus::Listed(id) => id.clone(),
        _ => String::new(),
    };
    // The first there is, and it stays at the ends.
    assert_eq!(on(&c), "conv_full");
    let mut seen = Vec::new();
    for key in [
        Key::Down,
        Key::Left,
        Key::Right,
        Key::Down,
        Key::Down,
        Key::Up,
    ] {
        c.key(key);
        seen.push(on(&c));
    }
    let (full, big, old) = ("conv_full", "conv_big", "conv_old");
    assert_eq!(seen, [full, full, big, old, old, big]);
    // Enter goes on with it.
    assert_eq!(c.key(Key::Enter), Then::Chat(Chat::Resume(big.into())));
    // Pinned, it moves, and stays the chosen one.
    c.key(Key::Char('p'));
    assert_eq!((on(&c), c.place()), (big.into(), Some((0, 0))));
    all.push(after(&mut c, &[], 90, 26));
    // One that asks is not in two places, though it is pinned.
    for key in [Key::Right, Key::Char('p')] {
        c.key(key);
    }
    assert_eq!(c.place(), Some((recent::NEEDS, 0)));
    assert_eq!(c.sections().map(|s| s.len()), [1, 1, 1]);
    // Its page opens, as another terminal has the chat.
    let shown = after(&mut c, &[Key::Enter], 90, 26);
    assert!(shown.contains("axolet › Data") && shown.contains("another terminal"));
    assert!(!c.home() && c.inside() && c.chosen[0] == 1);
    all.push(after(&mut c, &[Key::Escape], 90, 26));
    insta::assert_snapshot!(all.join("\n"));
    // Up from the first is the box.
    c.go_home();
    after(&mut c, &[Key::Down, Key::Up], 90, 26);
    assert!(c.focus == Focus::Start);
}

#[test]
fn escape_goes_back_and_on_the_first_page_it_leaves() {
    // From the box, the cards and the lists under it.
    for keys in [&[][..], &[Key::Up], &[Key::Down]] {
        let mut c = home();
        c.go_home();
        after(&mut c, keys, 90, 26);
        assert_eq!(c.key(Key::Escape), Then::Leave, "{keys:?}");
    }
    // From a page it takes as many as there are steps.
    let mut c = open_env(0);
    for _ in 0..2 {
        assert_eq!(c.key(Key::Escape), Then::Stay);
    }
    assert!(c.home());
    assert_eq!(c.key(Key::Escape), Then::Leave);
    // The settings close first.
    c = home();
    c.go_home();
    c.over = Some(Over::Settings(settings(&[])));
    assert_eq!(c.key(Key::Escape), Then::Stay);
    assert_eq!(c.key(Key::Escape), Then::Leave);
    // What you typed is not lost by one key.
    c = home();
    c.go_home();
    c.key(Key::Char('q'));
    let shown = after(&mut c, &[], 90, 26);
    assert!(shown.contains("esc cards") && !shown.contains("esc leave"));
    assert_eq!(c.key(Key::Escape), Then::Stay);
    assert!(c.home() && c.start.typed());
    assert_eq!(c.key(Key::Escape), Then::Leave);
}

#[test]
fn the_keys_in_the_last_row_fit_and_esc_is_always_there() {
    let last = |c: &mut Control, width| {
        let shown = after(c, &[], width, 26);
        let row = shown.lines().last().unwrap().trim_end_matches('┊');
        row.trim().to_string()
    };
    let mut c = control();
    assert_eq!(
        last(&mut c, 100),
        "←→↑↓ choose   enter continue   v read   p pin   R rename   D delete   esc home"
    );
    assert_eq!(
        last(&mut c, 60),
        "←→↑↓ choose   enter continue   v read   p pin   esc home"
    );
    // One column more than they need, just what they need, and one less.
    assert_eq!(
        [40, 39, 38].map(|width| last(&mut c, width)),
        [
            "←→↑↓ choose   enter continue   esc home",
            "←→↑↓ choose   enter continue   esc home",
            "←→↑↓ choose   esc home",
        ]
    );
    // On every page.
    let page = |key| {
        let mut c = control();
        c.key(Key::Char(key));
        c
    };
    let mut set = home();
    set.over = Some(Over::Settings(settings(&[])));
    let pages = [page('1'), page('2'), page('3'), set];
    for mut c in pages.into_iter().chain([opened(), home(), open_env(0)]) {
        let row = last(&mut c, 44);
        assert!(row.contains("   esc "), "{row}");
    }
}

#[test]
fn a_click_on_a_key_in_the_last_row_is_that_key() {
    // Where `what` is in the last row.
    let find = |c: &mut Control, what: &str| {
        let shown = after(c, &[], 90, 26);
        let row = shown.lines().nth(25).unwrap();
        let at = row.find(what).unwrap_or_else(|| panic!("{what}: {row}"));
        row[..at].chars().count() as u16
    };
    let mut c = control();
    // Each arrow is one, and what is between two keys is none.
    let x = find(&mut c, "↓");
    tap(&mut c, x, 25);
    assert_eq!(c.chosen[0], 1);
    let x = find(&mut c, "enter");
    tap(&mut c, x - 2, 25);
    assert!(!c.home() && c.chosen[0] == 1);
    assert_eq!(tap(&mut c, x, 25), c.key(Key::Enter));
    // The word after it is a part of it.
    let x = find(&mut c, "home");
    tap(&mut c, x + 3, 25);
    assert!(c.home());
    let x = find(&mut c, "esc");
    assert_eq!(tap(&mut c, x, 25), Then::Leave);
    // Also in the settings, and to answer a question.
    c.over = Some(Over::Settings(settings(&[])));
    let x = find(&mut c, "esc");
    tap(&mut c, x, 25);
    assert!(c.over.is_none());
    for (what, then) in [("esc", Then::Stay), ("y ", Then::Delete("a".into()))] {
        c.over = Some(Over::Delete("a".into()));
        let x = find(&mut c, &format!("   {what}")) + 3;
        assert_eq!(tap(&mut c, x, 25), then);
        assert!(c.over.is_none());
    }
}

#[test]
fn a_swipe_opens_nothing_and_a_tap_that_shakes_does() {
    let (_tmp, mut c) = with_pins();
    after(&mut c, &[], 44, 26);
    let (card, talks) = (c.cards[1], c.lists[2].0);
    for at in [card, talks] {
        for (x, y) in [(at.x + 4, at.y + 1), (at.x + 9, at.y)] {
            for key in [
                press(at.x + 4, at.y),
                mouse(MouseDid::Drag, x, y),
                mouse(MouseDid::Release, at.x + 4, at.y),
            ] {
                assert_eq!(c.key(key), Then::Stay);
            }
            assert!(c.home());
        }
    }
    // One that is over before the finger is up.
    c.key(press(card.x + 4, card.y));
    c.key(mouse(MouseDid::WheelDown, card.x + 4, card.y));
    c.key(mouse(MouseDid::Release, card.x + 4, card.y));
    assert!(c.home());
    c.key(press(card.x + 4, card.y));
    assert!(c.home());
    c.key(mouse(MouseDid::Drag, card.x + 5, card.y));
    c.key(mouse(MouseDid::Release, card.x + 5, card.y));
    assert!(!c.home() && c.page == Page::Versions);
}

#[test]
fn a_swipe_scrolls_the_lists_on_a_narrow_first_page() {
    let (_tmp, mut c) = with_pins();
    c.seen.conversations = (0..9)
        .map(|n| talk(&format!("conv_{n}"), 4, 'b', &[&format!("Task {n}.")]))
        .collect();
    let down = mouse(MouseDid::WheelDown, 5, 5);
    let up = mouse(MouseDid::WheelUp, 5, 5);
    assert!(!after(&mut c, &[], 44, 18).contains("Task 5."));
    // What you type stays, and so do the keys.
    let shown = after(&mut c, &[Key::Char('H'), down.clone()], 44, 18);
    assert!(
        shown.contains("Task 5.") && !shown.contains("Task 0."),
        "{shown}"
    );
    assert!(shown.contains("❯ H") && c.focus == Focus::Start, "{shown}");
    // It ends at the last, and one step back is seen at once.
    let shown = after(&mut c, &vec![down.clone(); 9], 44, 18);
    assert!(
        shown.contains("Task 8.") && shown.contains("Task 3."),
        "{shown}"
    );
    let shown = after(&mut c, &[up], 44, 18);
    assert!(
        !shown.contains("Task 8.") && shown.contains("Task 0."),
        "{shown}"
    );
    // The arrows bring what is chosen back in sight.
    let shown = after(&mut c, &[Key::Down, down.clone(), down], 44, 18);
    assert!(shown.contains("▌ Task 0."), "{shown}");
}

#[test]
fn a_click_opens_a_conversation_under_the_box() {
    let (_tmp, mut c) = with_pins();
    let shown = after(&mut c, &[], 90, 26);
    let row = shown.lines().position(|l| l.contains("Fix the")).unwrap() as u16;
    let line = shown.lines().nth(row.into()).unwrap();
    let col = line.chars().take_while(|c| *c == ' ').count() as u16;
    assert_eq!(
        tap(&mut c, col, row),
        Then::Chat(Chat::Resume("conv_old".into()))
    );
    // Beside the lists there is nothing.
    assert_eq!(tap(&mut c, col, row + 1), Then::Stay);
    assert_eq!(tap(&mut c, 3, row), Then::Stay);
}

#[test]
fn more_than_there_is_room_for_scrolls_with_the_choice() {
    let (_tmp, mut c) = with_pins();
    c.seen.conversations = (0..9)
        .map(|n| talk(&format!("conv_{n}"), 4, 'b', &[&format!("Task {n}.")]))
        .collect();
    let shown = after(&mut c, &[Key::Down], 90, 26);
    assert!(shown.contains("Task 4.") && !shown.contains("Task 5."));
    let shown = after(&mut c, &vec![Key::Down; 7], 90, 26);
    assert!(shown.contains("▌ Task 7.") && !shown.contains("Task 2."));
}

#[test]
fn on_a_narrow_screen_the_lists_are_one_under_the_other() {
    let (_tmp, mut c) = with_pins();
    c.seen.conversations = (0..9)
        .map(|n| talk(&format!("conv_{n}"), 4, 'b', &[&format!("Task {n}.")]))
        .collect();
    c.pins.toggle("conv_8").unwrap();
    let mut all = vec![after(&mut c, &[], 44, 30)];
    // Down goes on from the pinned one to the recent ones, which scroll.
    all.push(after(&mut c, &[Key::Down, Key::Down], 44, 18));
    assert_eq!(c.place(), Some((2, 0)));
    all.push(after(&mut c, &vec![Key::Down; 20], 44, 18));
    assert_eq!(c.place(), Some((2, 7)));
    // A click opens the one it is on.
    let (rows, top) = c.lists[2];
    let last = usize::from(rows.height) - 1;
    let id = c.sections()[2][top + last].id.clone();
    let click = tap(&mut c, rows.x + 4, rows.bottom() - 1);
    assert_eq!(click, Then::Chat(Chat::Resume(id)));
    // Up goes all the way back, and then to the box.
    after(&mut c, &vec![Key::Up; 8], 44, 18);
    assert_eq!(c.place(), Some((0, 0)));
    after(&mut c, &[Key::Up], 44, 18);
    assert!(c.focus == Focus::Start);
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn the_keys_do_not_go_to_lists_that_have_no_room() {
    for width in [44, 90] {
        let (_tmp, mut c) = with_pins();
        after(&mut c, &[], width, 9);
        after(&mut c, &[Key::Down], width, 9);
        assert!(c.focus == Focus::Start, "{width}");
        // The screen got smaller with one chosen.
        after(&mut c, &[], width, 26);
        after(&mut c, &[Key::Down], width, 26);
        assert!(c.place().is_some());
        after(&mut c, &[], width, 9);
        assert_eq!(c.key(Key::Enter), Then::Stay);
        assert!(c.focus == Focus::Start, "{width}");
    }
}

#[test]
fn the_data_pins_too_and_keeps_its_choice_when_the_order_changes() {
    let (_tmp, mut c) = with_pins();
    c.go(0);
    let shown = after(&mut c, &[Key::Down, Key::Char('p')], 110, 16);
    assert!(shown.contains("pinned · 9 calls"), "{shown}");
    let mut seen = opened().seen;
    seen.conversations.swap(0, 1);
    let now = c.now;
    c.renew(seen, now);
    assert_eq!(c.chosen[0], 0);
    assert!(c.pins.has("conv_full"));
}

#[test]
fn a_conversation_is_deleted_in_the_data_once_you_say_yes() {
    use event_log::{BlobStore, Content, EventDraft, JsonlStore, LocalBlobStore, LogStore};
    use types::{Body, By, InputBody};
    let (tmp, mut c) = with_pins();
    let store = tmp.path();
    let (log, blobs) = (JsonlStore::new(store), LocalBlobStore::new(store));
    let id = ConversationId("conv_full".into());
    let message = blobs.put(&blobs.hold().unwrap(), b"Now run them").unwrap();
    let blob = message.blob.clone();
    let fence = log.acquire(&id).unwrap();
    let draft = EventDraft {
        ts: at(3),
        call: None,
        cand: None,
        by: By::Kernel,
        body: Body::InputUser(InputBody { message }),
    };
    log.append(&id, draft, fence).unwrap();
    c.pin(&id.0);
    names::set(store, &id.0, "Dates").unwrap();

    // Under the box there is no such key.
    c.key(Key::Down);
    c.focus = Focus::Listed(id.0.clone());
    c.key(Key::Char('D'));
    assert!(c.home() && c.over.is_none());
    // In the data it asks, and only a yes is one.
    c.go(0);
    let list = after(&mut c, &[Key::Down], 90, 15);
    let asks = after(&mut c, &[Key::Char('D')], 90, 15);
    insta::assert_snapshot!([list, asks].join("\n"));
    for no in [Key::Escape, Key::Enter, Key::Char('D'), press(3, 3)] {
        c.over = Some(Over::Delete(id.0.clone()));
        after(&mut c, &[no], 90, 15);
        assert!(c.over.is_none() && !c.home() && !c.inside() && c.chosen[0] == 1);
    }
    c.key(Key::Char('D'));
    c.key(mouse(MouseDid::WheelDown, 3, 3));
    assert_eq!(c.key(Key::Char('y')), Then::Delete(id.0.clone()));
    assert!(c.over.is_none());
    // Nor from inside of one, or on another page.
    after(&mut c, &[Key::Char('v'), Key::Char('D')], 90, 9);
    assert!(c.inside() && c.over.is_none());
    after(&mut c, &[Key::Escape, Key::Right, Key::Char('D')], 90, 9);
    assert!(c.column == ENVS && c.over.is_none());
    after(&mut c, &[Key::Char('2'), Key::Char('D')], 90, 9);
    assert!(c.over.is_none());

    // Not while it runs. Then all of it is gone.
    let why = delete(store, &id.0).unwrap_err();
    assert!(why.contains("still running"), "{why}");
    assert!(Pins::read(store).has(&id.0));
    log.release(&id, fence).unwrap();
    delete(store, &id.0).unwrap();
    assert!(log.conversations().unwrap().is_empty());
    assert_eq!(blobs.get(&blob).unwrap(), Content::Missing);
    assert!(!Pins::read(store).has(&id.0));
    assert!(names::read(store).unwrap().is_empty());
    assert!(delete(store, &id.0).is_err());
}

#[test]
fn enter_in_the_data_only_reads_one_that_runs_elsewhere() {
    let mut c = control();
    c.seen.conversations[0].live = true;
    for keys in [&[Key::Enter][..], &[Key::Enter]] {
        let shown = after(&mut c, keys, 90, 12);
        assert!(c.inside() && shown.contains("another terminal"), "{shown}");
    }
}

#[test]
fn the_settings_are_in_the_middle_of_the_screen() {
    let list = |keys: &[&str]| {
        let mut c = home();
        c.over = Some(Over::Settings(settings(keys)));
        c
    };
    // In the window that is so many rows down the list.
    let open = |downs: usize, keys: &[&str]| {
        let mut c = list(keys);
        for key in [&vec![Key::Down; downs][..], &[Key::Enter]].concat() {
            c.key(key);
        }
        c
    };
    // With so many skills read.
    let found = |mut c: Control, n: usize| {
        if let Some(Over::Settings(settings)) = &mut c.over {
            with_skills(settings, n);
        }
        c
    };
    let (model, permissions, skills, servers, secrets, stats) = (0, 2, 3, 4, 5, 6);
    let counted = |mut c: Control| {
        if let Some(Over::Settings(settings)) = &mut c.over {
            settings.stats = crate::stats::tests::stats();
        }
        c
    };
    let down = [Key::Down, Key::Down, Key::Down];
    let typed = [Key::Enter, Key::DeleteToStart, Key::Char('9')];
    let choose = [Key::Enter, Key::Right];
    let read = |k: usize| [&vec![Key::Down; k][..], &[Key::Enter]].concat();
    let delete = [Key::End, Key::Up, Key::Char('D')];
    let new = [Key::End, Key::Enter];
    let paste = |text: &str| [Key::Paste(text.into()), Key::Enter];
    let url = [
        &new[..],
        &paste("issues"),
        &paste("https://b.example/mcp")[..1],
    ]
    .concat();
    let key = [&url[..], &[Key::Enter, Key::Paste("sk-1234".into())]].concat();
    let mut name = vec![Key::End, Key::Enter, Key::Paste("github".into())];
    let naming = name.clone();
    let describe = [Key::End, Key::Up, Key::Char('e'), Key::Char('!')];
    let about = ["github To open pull requests", "openai For work"];
    name.extend([Key::Enter, Key::Paste("sk-1234".into())]);
    let all = [
        snapshot(&drawn(&mut list(&["openai"]), &[], 100, 12), true),
        after(&mut list(&[]), &[Key::End], 80, 12),
        after(&mut open(model, &["openai"]), &[], 80, 12),
        after(&mut open(1, &[]), &[], 80, 12),
        after(&mut open(model, &[]), &[&down[..], &typed].concat(), 80, 12),
        // With no room for all, the chosen one is in sight.
        after(&mut open(model, &["openai"]), &[Key::End], 50, 6),
        after(&mut open(permissions, &["openai"]), &choose, 80, 12),
        after(&mut found(open(skills, &[]), 3), &choose, 80, 12),
        after(&mut found(open(skills, &[]), 9), &[Key::End], 80, 12),
        after(&mut found(open(skills, &[]), 9), &[Key::Escape], 80, 12),
        // One of them, a bad one, and one longer than the screen at its end.
        after(&mut found(open(skills, &[]), 3), &read(1), 80, 20),
        after(&mut found(open(skills, &[]), 3), &read(2), 80, 20),
        after(
            &mut found(open(skills, &[]), 3),
            &[&read(3)[..], &[Key::End]].concat(),
            80,
            10,
        ),
        after(&mut open(secrets, &["openai"]), &delete, 80, 10),
        after(&mut open(secrets, &["openai"]), &naming, 80, 10),
        after(&mut open(secrets, &["openai"]), &name, 80, 10),
        after(&mut open(servers, &["openai"]), &url, 80, 10),
        after(&mut open(servers, &["openai"]), &key, 80, 10),
        after(&mut open(secrets, &about), &[Key::End, Key::Up], 80, 10),
        after(&mut open(secrets, &about), &describe, 80, 10),
        after(&mut counted(list(&[])), &[Key::End], 80, 12),
        snapshot(&drawn(&mut counted(open(stats, &[])), &[], 100, 20), true),
        // None yet, and with less room fewer weeks.
        after(&mut open(stats, &[]), &[], 80, 20),
        after(&mut counted(open(stats, &[])), &[], 40, 20),
    ];
    insta::assert_snapshot!(all.join("\n"));
}

#[test]
fn the_settings_go_back_to_the_page_they_were_opened_on() {
    let mut c = control();
    c.key(Key::Char('2'));
    for leave in [Key::Escape, Key::Char('s')] {
        c.over = Some(Over::Settings(settings(&[])));
        assert!(after(&mut c, &[], 100, 20).contains("axolet › Settings"));
        assert_eq!(c.key(leave), Then::Stay);
        assert!(after(&mut c, &[], 100, 20).contains("axolet › Versions"));
    }
    // This one has no source to read, which is said.
    c.key(Key::Char('n'));
    c.key(Key::Up);
    c.key(Key::Char('s'));
    assert!(c.failed.take().is_some());
    c.key(Key::Char('n'));
    // In the box it is a letter.
    c.key(Key::Char('s'));
    assert!(c.over.is_none() && c.failed.is_none());
}

#[test]
fn the_card_of_the_settings_opens_them_and_escape_goes_back_to_it() {
    // This one has no source to read, which is said on the cards.
    let on = |c: &Control| c.home() && c.focus == Focus::Cards && c.page == Page::Settings;
    let mut c = home();
    let card = {
        after(&mut c, &[], 88, 18);
        c.cards[Page::Settings as usize]
    };
    for keys in [
        &[Key::Char('4')][..],
        &[Key::Char('3'), Key::Tab],
        &[press(card.x + 3, card.y + 1)],
        &[Key::Down, Key::Right, Key::Enter],
    ] {
        let mut c = home();
        after(&mut c, &[], 88, 18);
        after(&mut c, keys, 88, 18);
        assert!(on(&c) && c.failed.is_some(), "{keys:?}");
        c.failed = None;
        // As if it had one.
        c.over = Some(Over::Settings(settings(&[])));
        assert_eq!(c.key(Key::Escape), Then::Stay);
        assert!(on(&c) && c.over.is_none());
        // Tab goes round, to the first page.
        c.over = Some(Over::Settings(settings(&[])));
        c.key(Key::Tab);
        assert!(c.over.is_none() && !c.home() && c.page == Page::Data);
    }
    // One that is changed is on the card.
    let mut manifest = manifest();
    manifest.model.name = "big \x1b[2J model".into();
    manifest.allow = types::Allow::Edits;
    manifest.plugins.context.push(::versions::SKILLS.into());
    manifest.mcp.clear();
    c.seen.agent.as_mut().ok().unwrap().manifest = Ok(manifest);
    let shown = after(&mut c, &[], 88, 18);
    for part in [
        "big \\x1b[2J model",
        "permissions: edits",
        "0 MCP servers · skills on",
    ] {
        assert!(shown.contains(part), "{part} {shown}");
    }
    c.seen.agent.as_mut().ok().unwrap().manifest = Err("axolet.toml: no model".into());
    assert!(after(&mut c, &[], 88, 18).contains("axolet.toml: no model"));
}

#[test]
fn a_conversation_with_nothing_sent_is_there_to_delete_and_is_no_trajectory() {
    let mut c = control();
    let shown = after(&mut c, &[Key::Down, Key::Down], 110, 24);
    assert!(shown.contains("Trajectories 3") && shown.contains("◉ (nothing sent)"));
    assert!(shown.contains("No env: nothing was sent"), "{shown}");
    c.key(Key::Char('D'));
    assert_eq!(c.key(Key::Char('y')), Then::Delete("conv_empty".into()));
    for column in [ENVS, RL_ENVS] {
        assert!(c.column(column).iter().all(|d| d.talk.id != "conv_empty"));
    }
}

#[test]
fn the_docs_are_opened_by_a_click_and_a_key_and_the_last_row_says_where_they_are() {
    let mut c = control();
    c.key(Key::Char('n'));
    let shown = after(&mut c, &[], 100, 20);
    let on = |l: &str| l.find(DOCS).map(|at| l[..at].chars().count() as u16);
    let mut rows = shown.lines().enumerate();
    let (row, col) = rows.find_map(|(y, l)| Some((y as u16, on(l)?))).unwrap();
    let last = |c: &mut Control| {
        let shown = after(c, &[], 100, 20);
        shown.lines().take(20).last().unwrap().to_string()
    };
    assert_eq!(tap(&mut c, col, row), Then::Docs);
    assert!(last(&mut c).contains(super::DOCS));
    // The next key has the keys back, and goes where it always does. In the
    // box a `?` is a letter.
    assert_eq!(c.key(Key::Char('?')), Then::Stay);
    assert!(!last(&mut c).contains(super::DOCS));
    c.key(Key::Backspace);
    c.key(Key::Up);
    assert_eq!(c.key(Key::Char('?')), Then::Docs);
    assert!(last(&mut c).contains(super::DOCS));
}

#[test]
fn a_window_of_the_settings_opens_and_goes_back_to_the_list() {
    let mut c = control();
    c.over = Some(Over::Settings(settings(&["openai"])));
    // Each opens the one of its row, and the way back is to that row.
    for (k, first) in [
        "URL",
        "Tokens per",
        "Wait for",
        "› Skills",
        "New MCP",
        "New secret",
    ]
    .into_iter()
    .enumerate()
    {
        for back in [Key::Escape, Key::Left, Key::Backspace] {
            let shown = after(&mut c, &[Key::Enter], 100, 20);
            assert!(shown.contains(first), "{k} {shown}");
            // The keys stop at the ends of the window.
            after(&mut c, &[Key::Up, Key::Home, Key::Up], 100, 20);
            after(&mut c, &[Key::End, Key::Down, Key::Down], 100, 20);
            assert_eq!(shown, after(&mut c, &[Key::Home], 100, 20));
            let list = after(&mut c, &[back], 100, 20);
            assert!(list.contains("Limits") && !list.contains(first), "{list}");
        }
        c.key(Key::Down);
    }
    // From a window, `s` closes them all.
    c.key(Key::Enter);
    c.key(Key::Char('s'));
    assert!(c.over.is_none());
}

#[test]
fn a_click_on_a_setting_changes_it_and_a_click_beside_it_does_not() {
    let mut c = control();
    c.over = Some(Over::Settings(settings(&["openai"])));
    let list = after(&mut c, &[], 100, 20);
    let at = list.lines().position(|l| l.contains("Model")).unwrap() as u16;
    click(&mut c, 2, at);
    assert_eq!(after(&mut c, &[], 100, 20), list);
    click(&mut c, 40, at);
    let shown = after(&mut c, &[], 100, 20);
    let row = |of: &str| shown.lines().position(|l| l.contains(of)).unwrap() as u16;
    let typing = |c: &Control| c.settings().is_some_and(Settings::typing);
    click(&mut c, 40, row("Context"));
    assert!(typing(&c));
    click(&mut c, 40, row("Context"));
    assert!(typing(&c));
    click(&mut c, 2, row("Context"));
    assert!(!typing(&c));
}

#[test]
fn no_screen_is_too_small() {
    for (width, height) in [(0, 0), (1, 1), (3, 2), (10, 4), (200, 3), (90, 5), (44, 10)] {
        let mut c = home();
        after(&mut c, &[], width, height);
        after(&mut c, &[Key::Char('n')], width, height);
        c.over = Some(Over::Settings(settings(&[])));
        after(&mut c, &[Key::End, Key::Enter, Key::End], width, height);
        after(&mut c, &[Key::Enter], width, height);
        let mut skills = settings(&[]);
        with_skills(&mut skills, 3);
        c.over = Some(Over::Settings(skills));
        let window = [Key::Down, Key::Down, Key::Down, Key::Enter];
        let last = [Key::Escape, Key::Escape, Key::End, Key::Enter, Key::Down];
        for keys in [
            &window[..],
            &[Key::End, Key::Enter],
            &[Key::End, Key::PageUp],
            &last,
        ] {
            after(&mut c, keys, width, height);
        }
        c.over = None;
        c.key(Key::Paste("long ".repeat(200)));
        after(&mut c, &[], width, height);
        after(&mut c, &[Key::Tab], width, height);
        for key in [Key::Escape, Key::Escape] {
            c.key(key);
        }
        for page in ['1', '2', '3', '4'] {
            let open = [Key::Char(page), Key::Right, Key::End, Key::Down];
            for keys in [&open[..1], &open] {
                after(&mut c, keys, width, height);
            }
        }
    }
}
