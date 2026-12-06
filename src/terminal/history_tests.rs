//! Tests and measurements for compact scrollback storage.
//!
//! The differential test drives two terminals exactly like `TerminalView` does, one that never
//! packs its history and one that packs it as aggressively as possible, with the same random
//! output, resizes, scrolling, selections, searches and shell markers. Everything that can be
//! observed has to be identical: cells, row identities, timeline numbers and times, selection
//! text, search matches, formatted logs and the painted frames.

use std::{fmt::Write as _, time::Instant};

use alacritty_terminal::{
    Term,
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side as CellSide},
    selection::{Selection, SelectionType},
    term::{Config, TermMode},
    vte::ansi::Processor,
};
use chrono::{DateTime, Local, TimeZone};
use gpui_kit::{Bounds, font, point, px, size};

use super::{
    Geometry, TerminalEvents, TerminalSize, TimestampFormat,
    paint::{Frame, FrameOptions, Palette},
    parser::{KeyboardProtocol, ParserHandler, SyncTimeout, Tracking},
    search::Search,
    timeline::{Stamp, Timeline, row_key},
};

/// Deterministic generator, no dependencies.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

const WORDS: &[&str] = &[
    "alpha",
    "beta",
    "gamma",
    "word",
    "wor d",
    "ab",
    "abc",
    "a",
    "x",
    "0123456789",
    "the quick",
    "brown fox",
    "error:",
    "https://example.com/x",
    "世界",
    "你好",
    "中文字符",
    "テスト",
    "🙂",
    "🚀",
    "é",
    "e\u{301}",
    "a\u{308}\u{323}",
    "\u{301}",
    "ÄÖÜ",
    "\t",
    "  ",
    "    ",
    "user@host:~$ ",
    "PS C:\\work> ",
];

/// A random chunk of terminal output. Destructive sequences are rare, so that history builds up.
fn random_output(rng: &mut Rng, tokens: usize) -> Vec<u8> {
    let mut out = String::new();
    for _ in 0..tokens {
        match rng.below(1000) {
            0..=349 => {
                for _ in 0..1 + rng.below(4) {
                    out.push_str(rng.pick(WORDS));
                    out.push(' ');
                }
            }
            350..=449 => out.push_str("\r\n"),
            450..=479 => out.push('\n'),
            480..=499 => out.push('\r'),
            500..=509 => out.push('\u{8}'),
            510..=519 => out.push('\t'),
            520..=609 => {
                let attr = match rng.below(16) {
                    0 => "0".to_owned(),
                    1 => "1".to_owned(),
                    2 => "2".to_owned(),
                    3 => "3".to_owned(),
                    4 => "4".to_owned(),
                    5 => "7".to_owned(),
                    6 => "8".to_owned(),
                    7 => "9".to_owned(),
                    8 => format!("{}", 30 + rng.below(8)),
                    9 => format!("{}", 40 + rng.below(8)),
                    10 => format!("{}", 90 + rng.below(8)),
                    11 => format!("38;5;{}", rng.below(256)),
                    12 => format!("48;5;{}", rng.below(256)),
                    13 => format!(
                        "38;2;{};{};{}",
                        rng.below(256),
                        rng.below(256),
                        rng.below(256)
                    ),
                    14 => format!(
                        "58;2;{};{};{}",
                        rng.below(256),
                        rng.below(256),
                        rng.below(256)
                    ),
                    _ => rng
                        .pick(&[
                            "21", "4:3", "4:4", "4:5", "22", "23", "24", "27", "28", "29", "39",
                            "49", "59",
                        ])
                        .to_string(),
                };
                write!(out, "\x1b[{attr}m").unwrap();
            }
            610..=649 => {
                // Hyperlinks without an id get one from a process wide counter, which differs
                // between the two terminals by design.
                if rng.chance(60) {
                    write!(
                        out,
                        "\x1b]8;id={};https://example.com/{}\x1b\\",
                        rng.below(3),
                        rng.below(4)
                    )
                    .unwrap();
                } else {
                    out.push_str("\x1b]8;;\x1b\\");
                }
            }
            650..=699 => {
                let count = 1 + rng.below(6);
                let command = rng.pick(&['A', 'B', 'C', 'D', 'E', 'F', 'G', 'd']);
                write!(out, "\x1b[{count}{command}").unwrap();
            }
            700..=719 => {
                write!(out, "\x1b[{};{}H", 1 + rng.below(12), 1 + rng.below(30)).unwrap();
            }
            720..=789 => out.push_str(rng.pick(&[
                "\x1b[K", "\x1b[1K", "\x1b[2K", "\x1b[J", "\x1b[1J", "\x1b[2J", "\x1b[X",
                "\x1b[3X", "\x1b[P", "\x1b[3P", "\x1b[@", "\x1b[4@", "\x1b[L", "\x1b[2L", "\x1b[M",
                "\x1b[2M", "\x1b[S", "\x1b[2S", "\x1b[T", "\x1b[2T", "\x1bM", "\x1bD", "\x1bE",
                "\x1b7", "\x1b8", "\x1b[b", "\x1b[3b",
            ])),
            790..=809 => {
                if rng.chance(70) {
                    let top = 1 + rng.below(6);
                    write!(out, "\x1b[{};{}r", top, top + rng.below(8)).unwrap();
                } else {
                    out.push_str("\x1b[r");
                }
            }
            810..=859 => out.push_str(rng.pick(&[
                "\x1b[?7h",
                "\x1b[?7l",
                "\x1b[?6h",
                "\x1b[?6l",
                "\x1b[4h",
                "\x1b[4l",
                "\x1b[20h",
                "\x1b[20l",
                "\x1b[?25l",
                "\x1b[?25h",
            ])),
            860..=869 => out.push_str(if rng.chance(50) {
                "\x1b[?1049h"
            } else {
                "\x1b[?1049l"
            }),
            870..=871 => out.push_str("\x1b[3J"),
            872..=873 => out.push_str(if rng.chance(40) { "\x1bc" } else { "\x1b#8" }),
            _ => {
                // A long wrapping line.
                for index in 0..20 + rng.below(80) {
                    out.push(char::from(b'a' + ((index + rng.below(3)) % 26) as u8));
                }
            }
        }
    }
    out.into_bytes()
}

/// A terminal driven the way `TerminalView` drives its own.
struct Side {
    events: TerminalEvents,
    term: Term<TerminalEvents>,
    parser: Processor<SyncTimeout>,
    keyboard: KeyboardProtocol,
    timeline: Timeline,
    reflow: Option<Vec<Option<Stamp>>>,
    primary_log: Option<Box<str>>,
    reflowed: bool,
    redraw: Option<usize>,
    fullscreen: Option<(Instant, Option<String>)>,
    search: Search,
}

impl Side {
    fn new(size: TerminalSize, history: usize, window: Option<usize>) -> Self {
        let events = TerminalEvents::default();
        let mut term = Term::new(
            Config {
                scrolling_history: history,
                ..Config::default()
            },
            &size,
            events.clone(),
        );
        term.set_history_compaction(window);
        Self {
            events,
            term,
            parser: Processor::new(),
            keyboard: KeyboardProtocol::default(),
            timeline: Timeline::default(),
            reflow: None,
            primary_log: None,
            reflowed: false,
            redraw: None,
            fullscreen: None,
            search: Search::default(),
        }
    }

    fn feed(&mut self, bytes: &[u8], now: DateTime<Local>) {
        let mut handler = ParserHandler {
            term: &mut self.term,
            keyboard: &mut self.keyboard,
            events: &self.events,
            synchronized_output: self.parser.sync_timeout().enabled(),
            powershell_padding: None,
            tracking: Some(Tracking {
                timeline: &mut self.timeline,
                reflow: &mut self.reflow,
                primary_log: &mut self.primary_log,
                timestamp_format: TimestampFormat::Seconds,
                reflowed: &mut self.reflowed,
                redraw: &mut self.redraw,
                fullscreen: &mut self.fullscreen,
                program: None,
                inline_agent: false,
                now,
                last_input: None,
            }),
        };
        self.parser.advance(&mut handler, bytes);
        self.events.0.borrow_mut().clear();
        if !self.term.mode().contains(TermMode::ALT_SCREEN) {
            self.timeline.output(self.term.grid(), now);
        }
    }

    /// What `TerminalView::apply_geometry` does when the grid size changes.
    fn resize(&mut self, size: TerminalSize) {
        let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
        let logical = (!alternate).then(|| self.timeline.before_resize(self.term.grid()));
        self.term.resize(size);
        if alternate {
            self.reflowed = true;
        } else if let Some(logical) = logical {
            self.timeline.resized(self.term.grid(), logical);
        }
    }

    /// What `TerminalView::apply_marker` does for the shell integration markers.
    fn marker(&mut self, kind: usize, now: DateTime<Local>) {
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let grid = self.term.grid();
        match kind {
            0 => self.timeline.prompt(grid, now),
            1 => self.timeline.end_prompt(grid),
            2 => self.timeline.start_command(now),
            _ => self.timeline.finish_command(grid, now, Some(0)),
        }
    }

    fn update_search(&mut self, query: &str, regex: bool, case_sensitive: bool) {
        self.search.regex = regex;
        self.search.case_sensitive = case_sensitive;
        self.search.update(&self.term, query, true);
        self.term.release_expanded();
    }

    fn frame(&mut self, offset: usize, width: f32) -> String {
        let geometry = Geometry::new(
            Bounds::new(point(px(0.), px(0.)), size(px(width), px(200.))),
            px(7.8),
            true,
            true,
            TimestampFormat::Seconds,
            false,
            self.term.mode().contains(TermMode::ALT_SCREEN),
            px(13.),
            px(20.),
        );
        let frame = Frame::new(
            &self.term,
            &self.timeline,
            geometry,
            Palette::new(false),
            font("monospace"),
            String::new(),
            FrameOptions {
                time: TimestampFormat::Seconds,
                idle_threshold: Some(std::time::Duration::from_secs(1)),
                dim_repeated: true,
                timeline_offset: offset,
                known_timeline_overflow: 0,
                show_timeline: true,
                linux_highlights: None,
                matches: &self.search.matches,
                current: self.search.current,
            },
        );
        let snapshot = frame.snapshot();
        self.term.release_expanded();
        snapshot
    }
}

fn time(step: usize) -> DateTime<Local> {
    Local
        .with_ymd_and_hms(2026, 11, 7, 10, (step / 60 % 60) as u32, (step % 60) as u32)
        .unwrap()
}

fn stamp_text(stamp: Option<Stamp>) -> String {
    stamp.map_or_else(String::new, |stamp| {
        format!(
            "{} {} {}",
            stamp.number,
            stamp.time.to_rfc3339(),
            stamp.live
        )
    })
}

/// The result of `read`, or the message of its panic. Upstream code panics in a few states that
/// terminal output can reach (a wide character spacer in the first column under the cursor, a
/// block selection that starts on the right half of the last column), and a packed terminal has
/// to behave like a plain one there too.
fn catching<R>(read: impl FnOnce() -> R) -> Result<R, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).map_err(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
            })
            .unwrap_or_default()
    })
}

/// The time a full screen program ran is measured with the wall clock, and so differs between
/// two terminals that are fed one after the other.
fn without_durations(text: String) -> String {
    let mut result = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("用时 ") {
        let (before, after) = rest.split_at(start);
        result.push_str(before);
        let end = after.find(['\n', '"']).unwrap_or(after.len());
        result.push_str("用时 …");
        rest = &after[end..];
    }
    result.push_str(rest);
    result
}

/// Everything observable has to match.
fn assert_same(reference: &mut Side, candidate: &mut Side, rng: &mut Rng, context: &str) {
    let (a, b) = (&reference.term, &candidate.term);
    assert_eq!(a.history_size(), b.history_size(), "{context}");
    assert_eq!(a.screen_lines(), b.screen_lines(), "{context}");
    assert_eq!(a.columns(), b.columns(), "{context}");
    assert_eq!(a.mode(), b.mode(), "{context}");
    assert_eq!(a.grid().cursor, b.grid().cursor, "{context}");
    assert_eq!(a.grid().saved_cursor, b.grid().saved_cursor, "{context}");
    assert_eq!(
        a.grid().display_offset(),
        b.grid().display_offset(),
        "{context}"
    );
    assert_eq!(a.selection, b.selection, "{context}");
    assert_eq!(reference.primary_log, candidate.primary_log, "{context}");
    for line in a.topmost_line().0..=a.bottommost_line().0 {
        let line = Line(line);
        let (x, y) = (&a.grid()[line], &b.grid()[line]);
        assert_eq!(x[..], y[..], "row {line:?} {context}");
        assert_eq!(x.occupied(), y.occupied(), "occ of row {line:?} {context}");
        assert_eq!(
            row_key(a.grid(), line),
            row_key(b.grid(), line),
            "key of row {line:?} {context}"
        );
        assert_eq!(
            stamp_text(reference.timeline.stamp(a.grid(), line)),
            stamp_text(candidate.timeline.stamp(b.grid(), line)),
            "stamp of row {line:?} {context}"
        );
        assert_eq!(
            super::timeline::wraps(a.grid(), line),
            super::timeline::wraps(b.grid(), line),
            "wraps {line:?} {context}"
        );
    }
    assert_eq!(
        without_durations(
            reference
                .timeline
                .formatted_log(a.grid(), TimestampFormat::Milliseconds)
        ),
        without_durations(
            candidate
                .timeline
                .formatted_log(b.grid(), TimestampFormat::Milliseconds)
        ),
        "log {context}"
    );
    assert_eq!(
        reference.timeline.commands.len(),
        candidate.timeline.commands.len(),
        "{context}"
    );
    for (number, block) in &reference.timeline.commands {
        let other = &candidate.timeline.commands[number];
        assert_eq!(block.last_line, other.last_line, "{context}");
        assert_eq!(block.status, other.status, "{context}");
        assert_eq!(block.elapsed, other.elapsed, "{context}");
        assert_eq!(
            reference.timeline.captured_prompt(*number),
            candidate.timeline.captured_prompt(*number),
            "{context}"
        );
    }
    assert_eq!(
        catching(|| reference.term.selection_to_string()),
        catching(|| candidate.term.selection_to_string()),
        "{context}"
    );
    candidate.term.release_expanded();

    for _ in 0..2 {
        let query = rng.pick(&[
            "a", "ab", "[a-c]+", "wor.d", "世", "the.*fox", "e", "[0-9]+", "x\\s",
        ]);
        let regex = rng.chance(50);
        let case = rng.chance(50);
        reference.update_search(query, regex, case);
        candidate.update_search(query, regex, case);
        assert_eq!(
            reference.search.matches, candidate.search.matches,
            "search {query} {context}"
        );
        assert_eq!(
            reference.search.label(),
            candidate.search.label(),
            "{context}"
        );
    }
    for offset in [0, 1, 3] {
        let width = 200. + rng.below(300) as f32;
        assert_eq!(
            catching(|| reference.frame(offset, width)).map(without_durations),
            catching(|| candidate.frame(offset, width)).map(without_durations),
            "frame at {offset} {context}"
        );
        // A panic skips the release in `frame`.
        candidate.term.release_expanded();
    }
}

/// Packed scrollback has to be indistinguishable from plain scrollback.
fn differential_run(seed: u64, steps: usize) -> usize {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let size = |rng: &mut Rng| TerminalSize {
        cols: 2 + rng.below(30) as u16,
        rows: 1 + rng.below(10) as u16,
        ..TerminalSize::default()
    };
    let initial = size(&mut rng);
    let history = rng.pick(&[0, 1, 5, 40, 200, 700]);
    let window = rng.pick(&[0, 1, 3, 8]);
    let mut reference = Side::new(initial, history, None);
    let mut candidate = Side::new(initial, history, Some(window));
    let mut most_packed = 0;
    for step in 0..steps {
        let context = format!("seed {seed} step {step}");
        let now = time(step);
        match rng.below(100) {
            0..=64 => {
                let tokens = 1 + rng.below(30);
                let output = random_output(&mut rng, tokens);
                reference.feed(&output, now);
                candidate.feed(&output, now);
            }
            65..=71 => {
                let size = size(&mut rng);
                reference.resize(size);
                candidate.resize(size);
            }
            72..=76 => {
                let scroll = match rng.below(5) {
                    0 => Scroll::Top,
                    1 => Scroll::Bottom,
                    2 => Scroll::PageUp,
                    3 => Scroll::PageDown,
                    _ => Scroll::Delta(rng.below(9) as i32 - 4),
                };
                reference.term.scroll_display(scroll);
                candidate.term.scroll_display(scroll);
            }
            77..=82 => {
                let ty = rng.pick(&[
                    SelectionType::Simple,
                    SelectionType::Block,
                    SelectionType::Semantic,
                    SelectionType::Lines,
                ]);
                let point = |rng: &mut Rng| {
                    let top = reference.term.topmost_line().0;
                    let bottom = reference.term.bottommost_line().0;
                    let line = top + rng.below((bottom - top + 1) as usize) as i32;
                    Point::new(Line(line), Column(rng.below(reference.term.columns())))
                };
                let (start, end) = (point(&mut rng), point(&mut rng));
                let sides = [CellSide::Left, CellSide::Right];
                let (mut start_side, mut end_side) = (rng.pick(&sides), rng.pick(&sides));
                if ty == SelectionType::Block {
                    // Upstream indexes past the last column when the upper anchor of a block
                    // selection is on the right half of it, in both terminals alike. Not what
                    // is under test.
                    (start_side, end_side) = (CellSide::Left, CellSide::Left);
                }
                let mut selection = Selection::new(ty, start, start_side);
                selection.update(end, end_side);
                reference.term.selection = Some(selection.clone());
                candidate.term.selection = Some(selection);
            }
            83..=88 => {
                let kind = rng.below(4);
                reference.marker(kind, now);
                candidate.marker(kind, now);
            }
            89..=90 => {
                // What `TerminalView::end_session` does.
                reference.term.grid_mut().truncate();
                candidate.term.grid_mut().truncate();
            }
            _ => {}
        }
        // What the view does on its own schedule.
        match rng.below(5) {
            0 => {
                candidate.term.compact_history();
            }
            1 => {
                candidate.term.compact_history_step(1 + rng.below(8));
            }
            2 => candidate.term.release_expanded(),
            _ => {}
        }
        most_packed = most_packed.max(candidate.term.grid().history_stats().packed_rows);
        // Upstream lets the display offset exceed the history when a scroll region that excludes
        // the top line scrolls while scrolled back. Painting that state reads rows that do not
        // exist, in both terminals alike. Leave the state before comparing.
        assert_eq!(
            reference.term.grid().display_offset(),
            candidate.term.grid().display_offset(),
            "{context}"
        );
        if reference.term.grid().display_offset() > reference.term.history_size() {
            reference.term.scroll_display(Scroll::Bottom);
            candidate.term.scroll_display(Scroll::Bottom);
        }
        assert_same(&mut reference, &mut candidate, &mut rng, &context);
        // Read packed rows through shared access and keep the unpacked copies alive while the
        // next steps move, replace and drop rows.
        if rng.chance(50) {
            let (top, bottom) = (
                candidate.term.topmost_line().0,
                candidate.term.bottommost_line().0,
            );
            for line in top..=bottom {
                if rng.chance(70) {
                    std::hint::black_box(&candidate.term.grid()[Line(line)]);
                }
            }
        }
    }
    most_packed
}

#[test]
fn packed_scrollback_is_indistinguishable_from_plain_scrollback() {
    // `CAPTERM_HISTORY_SEEDS=500 cargo test --release history_tests` runs a longer campaign.
    let seeds = std::env::var("CAPTERM_HISTORY_SEEDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) { 10 } else { 60 });
    let mut packed_runs = 0;
    for seed in 1..=seeds {
        if differential_run(seed, 120) > 15 {
            packed_runs += 1;
        }
    }
    // Only meaningful if most runs actually had packed history.
    assert!(
        packed_runs * 3 >= seeds,
        "{packed_runs} of {seeds} runs packed history"
    );
}

fn flood_text(lines: usize) -> Vec<u8> {
    let mut text = String::new();
    for number in 1..=lines {
        write!(
            text,
            "line {number} the quick brown fox jumps over the lazy dog 0123456789 \
             the quick brown fox jumps over the lazy dog 0123456789\r\n"
        )
        .unwrap();
    }
    text.into_bytes()
}

#[test]
#[ignore = "timing measurement; run with --release -- --ignored --nocapture"]
fn flood_timing() {
    let size = TerminalSize {
        cols: 93,
        rows: 24,
        ..TerminalSize::default()
    };
    let data = flood_text(200_000);
    for (name, window, eager) in [
        ("never packed", None, false),
        ("packed after every chunk", Some(256), true),
    ] {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let mut term = Term::new(Config::default(), &size, TerminalEvents::default());
            term.set_history_compaction(window);
            let mut parser: Processor = Processor::new();
            let started = Instant::now();
            for chunk in data.chunks(16 * 1024) {
                parser.advance(&mut term, chunk);
                if eager {
                    term.compact_history();
                }
            }
            best = best.min(started.elapsed().as_secs_f64());
        }
        println!(
            "flood_timing {name}: best {:.1} ms for 200000 lines ({:.0} ns/line)",
            best * 1000.0,
            best * 1e9 / 200_000.0,
        );
    }
}

#[test]
#[ignore = "memory accounting; run with --release -- --ignored --nocapture"]
fn memory_accounting() {
    let size = TerminalSize {
        cols: 93,
        rows: 35,
        ..TerminalSize::default()
    };
    let data = flood_text(30_000);
    for window in [None, Some(128)] {
        let mut side = Side::new(size, 10_000, window);
        for (index, chunk) in data.chunks(16 * 1024).enumerate() {
            side.feed(chunk, time(index));
        }
        side.term.compact_history();
        let stats = side.term.grid().history_stats();
        let (rows, row_capacity, lines, line_capacity) = side.timeline.sizes();
        println!(
            "memory_accounting {window:?}: {stats:?}\n  timeline rows {rows} (capacity {row_capacity}) numbered lines {lines} (capacity {line_capacity})\n  row cells {} bytes per hot row",
            93 * std::mem::size_of::<alacritty_terminal::term::cell::Cell>()
        );
    }
}

#[test]
#[ignore = "timing measurement; run with --release -- --ignored --nocapture"]
fn resize_timing() {
    let size = TerminalSize {
        cols: 93,
        rows: 24,
        ..TerminalSize::default()
    };
    let data = flood_text(30_000);
    for window in [None, Some(256)] {
        let mut side = Side::new(size, 10_000, window);
        for (index, chunk) in data.chunks(16 * 1024).enumerate() {
            side.feed(chunk, time(index));
        }
        side.term.compact_history();
        let mut total = [0.0f64; 3];
        let rounds = 20;
        for round in 0..rounds {
            let cols = if round % 2 == 0 { 80 } else { 93 };
            let resized = TerminalSize { cols, ..size };
            let started = Instant::now();
            let logical = side.timeline.before_resize(side.term.grid());
            total[0] += started.elapsed().as_secs_f64();
            let started = Instant::now();
            side.term.resize(resized);
            total[1] += started.elapsed().as_secs_f64();
            let started = Instant::now();
            side.timeline.resized(side.term.grid(), logical);
            total[2] += started.elapsed().as_secs_f64();
        }
        println!(
            "resize_timing {}: per resize before_resize {:.2} ms, Term::resize {:.2} ms, resized {:.2} ms ({:?})",
            if window.is_some() { "packed" } else { "plain" },
            total[0] * 1000.0 / rounds as f64,
            total[1] * 1000.0 / rounds as f64,
            total[2] * 1000.0 / rounds as f64,
            side.term.grid().history_stats(),
        );
    }
}
