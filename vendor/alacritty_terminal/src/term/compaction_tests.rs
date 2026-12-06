//! Randomized comparison of a terminal that packs its scrollback with one that never does.

use crate::event::VoidListener;
use crate::grid::{Dimensions, Scroll};
use crate::index::{Column, Direction, Line, Point, Side};
use crate::selection::{Selection, SelectionType};
use crate::term::search::{Match, RegexIter, RegexSearch};
use crate::term::test::TermSize;
use crate::term::{Config, Term};
use crate::vte::ansi::Processor;

/// Deterministic generator, no dependencies.
pub(crate) struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

const WORDS: &[&str] = &[
    "alpha", "beta", "gamma", "word", "wor d", "ab", "abc", "a", "x", "0123456789", "the quick",
    "brown fox", "error:", "https://example.com/x", "世界", "你好", "中文字符", "テスト", "🙂",
    "🚀", "é", "e\u{301}", "a\u{308}\u{323}", "\u{301}", "ÄÖÜ", "\t", "  ", "    ",
];

/// A random chunk of terminal output.
pub(crate) fn random_output(rng: &mut Rng, tokens: usize) -> Vec<u8> {
    let mut out = String::new();
    for _ in 0..tokens {
        match rng.below(1000) {
            0..=349 => {
                let mut word = String::new();
                for _ in 0..1 + rng.below(4) {
                    let piece = rng.pick(WORDS);
                    word.push_str(piece);
                    word.push(' ');
                }
                out.push_str(&word);
            },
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
                    13 => format!("38;2;{};{};{}", rng.below(256), rng.below(256), rng.below(256)),
                    14 => format!("58;2;{};{};{}", rng.below(256), rng.below(256), rng.below(256)),
                    _ => rng
                        .pick(&[
                            "21", "4:3", "4:4", "4:5", "22", "23", "24", "27", "28", "29", "39",
                            "49", "59",
                        ])
                        .to_string(),
                };
                out.push_str(&format!("\x1b[{attr}m"));
            },
            610..=649 => {
                // Hyperlinks without an id get one from a process wide counter, which would
                // differ between the two terminals by design.
                if rng.chance(60) {
                    out.push_str(&format!(
                        "\x1b]8;id={};https://example.com/{}\x1b\\",
                        rng.below(3),
                        rng.below(4)
                    ));
                } else {
                    out.push_str("\x1b]8;;\x1b\\");
                }
            },
            650..=699 => {
                let count = 1 + rng.below(6);
                let command = rng.pick(&['A', 'B', 'C', 'D', 'E', 'F', 'G', 'd']);
                out.push_str(&format!("\x1b[{count}{command}"));
            },
            700..=719 => {
                out.push_str(&format!("\x1b[{};{}H", 1 + rng.below(12), 1 + rng.below(30)))
            },
            720..=789 => {
                let sequence = rng.pick(&[
                    "\x1b[K", "\x1b[1K", "\x1b[2K", "\x1b[J", "\x1b[1J", "\x1b[2J", "\x1b[X",
                    "\x1b[3X", "\x1b[P", "\x1b[3P", "\x1b[@", "\x1b[4@", "\x1b[L", "\x1b[2L",
                    "\x1b[M", "\x1b[2M", "\x1b[S", "\x1b[2S", "\x1b[T", "\x1b[2T", "\x1bM",
                    "\x1bD", "\x1bE", "\x1b7", "\x1b8", "\x1b[b", "\x1b[3b",
                ]);
                out.push_str(sequence);
            },
            790..=809 => {
                if rng.chance(70) {
                    let top = 1 + rng.below(6);
                    out.push_str(&format!("\x1b[{};{}r", top, top + rng.below(8)));
                } else {
                    out.push_str("\x1b[r");
                }
            },
            810..=859 => {
                let mode = rng.pick(&[
                    "\x1b[?7h", "\x1b[?7l", "\x1b[?6h", "\x1b[?6l", "\x1b[4h", "\x1b[4l",
                    "\x1b[20h", "\x1b[20l", "\x1b[?25l", "\x1b[?25h",
                ]);
                out.push_str(mode);
            },
            860..=869 => {
                out.push_str(if rng.chance(50) { "\x1b[?1049h" } else { "\x1b[?1049l" })
            },
            870..=871 => out.push_str("\x1b[3J"),
            872..=873 => out.push_str(if rng.chance(40) { "\x1bc" } else { "\x1b#8" }),
            _ => {
                // A long wrapping line.
                let length = 20 + rng.below(80);
                for index in 0..length {
                    out.push(char::from(b'a' + ((index + rng.below(3)) % 26) as u8));
                }
            },
        }
    }
    out.into_bytes()
}

/// The result of `read`, or the message of its panic. Upstream code panics in a few states that
/// terminal output can reach (debug builds: a wide character spacer in the first column of a
/// selected row), and a packed terminal has to behave like a plain one there too.
fn catching<R>(read: impl FnOnce() -> R) -> Result<R, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).map_err(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default()
    })
}

pub(crate) struct Pair {
    pub reference: Term<VoidListener>,
    pub candidate: Term<VoidListener>,
    reference_parser: Processor,
    candidate_parser: Processor,
}

impl Pair {
    pub fn new(columns: usize, lines: usize, history: usize, window: usize) -> Self {
        let size = TermSize::new(columns, lines);
        let config = Config { scrolling_history: history, ..Config::default() };
        let reference = Term::new(config.clone(), &size, VoidListener);
        let mut candidate = Term::new(config, &size, VoidListener);
        candidate.set_history_compaction(Some(window));
        Pair {
            reference,
            candidate,
            reference_parser: Processor::new(),
            candidate_parser: Processor::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.reference_parser.advance(&mut self.reference, bytes);
        self.candidate_parser.advance(&mut self.candidate, bytes);
    }

    pub fn resize(&mut self, columns: usize, lines: usize) {
        let size = TermSize::new(columns, lines);
        self.reference.resize(TermSize::new(columns, lines));
        self.candidate.resize(size);
    }

    pub fn scroll(&mut self, scroll: Scroll) {
        self.reference.scroll_display(scroll);
        self.candidate.scroll_display(scroll);
    }

    pub fn set_history(&mut self, history: usize) {
        let config = Config { scrolling_history: history, ..Config::default() };
        self.reference.set_options(config.clone());
        self.candidate.set_options(config);
    }

    pub fn select(&mut self, rng: &mut Rng) {
        let ty = rng.pick(&[
            SelectionType::Simple,
            SelectionType::Block,
            SelectionType::Semantic,
            SelectionType::Lines,
        ]);
        let point = |rng: &mut Rng, term: &Term<VoidListener>| {
            let top = term.topmost_line().0;
            let bottom = term.bottommost_line().0;
            let line = top + rng.below((bottom - top + 1) as usize) as i32;
            Point::new(Line(line), Column(rng.below(term.columns())))
        };
        let start = point(rng, &self.reference);
        let end = point(rng, &self.reference);
        let sides = [Side::Left, Side::Right];
        let (mut start_side, mut end_side) = (rng.pick(&sides), rng.pick(&sides));
        if ty == SelectionType::Block {
            // Upstream indexes past the last column when the upper anchor of a block selection is
            // on the right half of it, in both terminals alike. Not what is under test.
            (start_side, end_side) = (Side::Left, Side::Left);
        }
        let mut selection = Selection::new(ty, start, start_side);
        selection.update(end, end_side);
        self.reference.selection = Some(selection.clone());
        self.candidate.selection = Some(selection);
    }

    fn matches(term: &Term<VoidListener>, pattern: &str) -> Vec<Match> {
        let Ok(mut regex) = RegexSearch::new(pattern) else { return Vec::new() };
        let start = Point::new(term.topmost_line(), Column(0));
        let end = Point::new(term.bottommost_line(), term.last_column());
        RegexIter::new(start, end, Direction::Right, term, &mut regex).take(500).collect()
    }

    /// Everything observable has to match.
    pub fn assert_equal(&mut self, rng: &mut Rng, context: &str) {
        let (reference, candidate) = (&self.reference, &self.candidate);
        assert_eq!(reference.history_size(), candidate.history_size(), "{context}");
        assert_eq!(reference.screen_lines(), candidate.screen_lines(), "{context}");
        assert_eq!(reference.columns(), candidate.columns(), "{context}");
        assert_eq!(reference.mode(), candidate.mode(), "{context}");
        assert_eq!(reference.grid().cursor, candidate.grid().cursor, "{context}");
        assert_eq!(reference.grid().saved_cursor, candidate.grid().saved_cursor, "{context}");
        assert_eq!(reference.grid().display_offset(), candidate.grid().display_offset());
        assert_eq!(reference.selection, candidate.selection, "{context}");
        assert_eq!(reference.grid().history_pushed(), candidate.grid().history_pushed());
        for line in reference.topmost_line().0..=reference.bottommost_line().0 {
            let line = Line(line);
            let (a, b) = (&reference.grid()[line], &candidate.grid()[line]);
            assert_eq!(a[..], b[..], "row {line:?} {context}");
            assert_eq!(a.occupied(), b.occupied(), "occ of row {line:?} {context}");
            assert_eq!(a.id(), b.id(), "id of row {line:?} {context}");
            assert_eq!(
                reference.grid().row_id(line),
                candidate.grid().row_id(line),
                "row_id {line:?} {context}"
            );
            assert_eq!(
                reference.grid().row_wraps(line),
                candidate.grid().row_wraps(line),
                "row_wraps {line:?} {context}"
            );
            candidate.grid().with_row(line, |row| assert_eq!(row[..], a[..]));
        }

        assert_eq!(
            catching(|| reference.selection_to_string()),
            catching(|| candidate.selection_to_string()),
            "{context}"
        );
        for _ in 0..2 {
            let pattern = rng.pick(&["a", "ab", "[a-c]+", "wor.d", "世.", "the.*fox", "e", "[0-9]+", "x\\s"]);
            assert_eq!(
                Self::matches(reference, pattern),
                Self::matches(candidate, pattern),
                "search {pattern} {context}"
            );
        }
    }

    /// Run an operation on the candidate that must not change anything observable.
    pub fn maintain(&mut self, rng: &mut Rng) {
        match rng.below(4) {
            0 => {
                self.candidate.compact_history();
            },
            1 => self.candidate.release_expanded(),
            2 => {
                self.candidate.compact_history();
                self.candidate.release_expanded();
            },
            _ => {},
        }
    }
}

fn run(seed: u64, steps: usize) -> usize {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let columns = 2 + rng.below(30);
    let lines = 1 + rng.below(10);
    let history = rng.pick(&[0, 1, 5, 40, 200, 700]);
    let window = rng.pick(&[0, 1, 3, 8]);
    let mut pair = Pair::new(columns, lines, history, window);
    let mut most_packed = 0;
    for step in 0..steps {
        let context = format!("seed {seed} step {step}");
        match rng.below(100) {
            0..=69 => {
                let tokens = 1 + rng.below(30);
                let output = random_output(&mut rng, tokens);
                pair.feed(&output);
            },
            70..=77 => {
                let columns = 2 + rng.below(30);
                let lines = 1 + rng.below(10);
                pair.resize(columns, lines);
            },
            78..=82 => pair.scroll(match rng.below(5) {
                0 => Scroll::Top,
                1 => Scroll::Bottom,
                2 => Scroll::PageUp,
                3 => Scroll::PageDown,
                _ => Scroll::Delta(rng.below(9) as i32 - 4),
            }),
            83..=88 => pair.select(&mut rng),
            89 => {
                let history = rng.pick(&[0, 1, 5, 40, 200, 700]);
                pair.set_history(history);
            },
            90 => {
                pair.reference.grid_mut().truncate();
                pair.candidate.grid_mut().truncate();
            },
            _ => {},
        }
        pair.maintain(&mut rng);
        most_packed = most_packed.max(pair.candidate.grid().history_stats().packed_rows);
        pair.assert_equal(&mut rng, &context);
        // Read packed rows through shared access and keep the unpacked copies alive while the
        // next steps move, replace and drop rows.
        if rng.chance(50) {
            let (top, bottom) =
                (pair.candidate.topmost_line().0, pair.candidate.bottommost_line().0);
            for line in top..=bottom {
                if rng.chance(70) {
                    std::hint::black_box(&pair.candidate.grid()[Line(line)]);
                }
            }
        }
        // Reading through `Index` unpacked rows into the cache, which a shared read never drops.
        if rng.chance(30) {
            pair.candidate.release_expanded();
            assert_eq!(pair.candidate.grid().history_stats().expanded_rows, 0);
        }
    }
    most_packed
}

#[test]
fn packed_history_matches_plain_history() {
    let mut packed_runs = 0;
    for seed in 1..=60 {
        if run(seed, 200) > 20 {
            packed_runs += 1;
        }
    }
    // The comparison is only meaningful if many runs actually had packed history.
    assert!(packed_runs > 15, "{packed_runs}");
}

#[test]
fn packed_history_stays_send_and_sync() {
    // The unpacked copies are made through shared references, which has to remain thread safe.
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<crate::grid::Grid<crate::term::cell::Cell>>();
    assert_send_sync::<Term<VoidListener>>();
}

#[test]
fn packing_actually_happens() {
    let mut rng = Rng(7);
    let mut pair = Pair::new(20, 4, 500, 2);
    for line in 0..400 {
        pair.feed(format!("line {line} \x1b[3{}mcolored\x1b[0m text 世界\r\n", line % 8).as_bytes());
        pair.candidate.compact_history();
    }
    let stats = pair.candidate.grid().history_stats();
    assert_eq!(stats.hot_rows, 2, "{stats:?}");
    assert!(stats.packed_rows > 400, "{stats:?}");
    assert!(stats.packed_bytes < stats.packed_rows * 40, "{stats:?}");
    pair.assert_equal(&mut rng, "final");
}

/// Costs of the individual steps, for tuning. `cargo test --release costs -- --ignored --nocapture`
#[test]
#[ignore = "timing measurement"]
fn costs() {
    use std::time::Instant;
    let line = "line 12345 the quick brown fox jumps over the lazy dog 0123456789 the quick brown fox jumps over the lazy dog 0123456789\r\n";
    let fill = |pair: &mut Pair, lines: usize| {
        for _ in 0..lines {
            pair.feed(line.as_bytes());
        }
    };
    let mut pair = Pair::new(93, 24, 10_000, 256);
    fill(&mut pair, 6_000);
    let rows = pair.candidate.grid().history_stats().hot_rows;
    let started = Instant::now();
    let packed = pair.candidate.compact_history();
    let elapsed = started.elapsed();
    let stats = pair.candidate.grid().history_stats();
    println!(
        "pack: {packed} rows of {rows} in {:?} = {:.0} ns/row, {} bytes ({:.1} bytes/row)",
        elapsed,
        elapsed.as_nanos() as f64 / packed as f64,
        stats.packed_bytes,
        stats.packed_bytes as f64 / stats.packed_rows as f64
    );

    // Recycling cold rows: every further line scrolls one or two rows over cold slots.
    let started = Instant::now();
    fill(&mut pair, 6_000);
    let elapsed = started.elapsed();
    println!(
        "recycle: 6000 lines (12000 rows) in {:?} = {:.0} ns/line",
        elapsed,
        elapsed.as_nanos() as f64 / 6000.0
    );

    let started = Instant::now();
    let mut copy = Pair::new(93, 24, 10_000, 256);
    fill(&mut copy, 6_000);
    println!("fill hot: 6000 lines in {:?}", started.elapsed());
    let started = Instant::now();
    fill(&mut copy, 6_000);
    println!("steady state hot: 6000 lines in {:?}", started.elapsed());

    // Reading every packed row through shared access, then dropping the copies.
    let started = Instant::now();
    let mut cells = 0;
    for line in pair.candidate.topmost_line().0..=pair.candidate.bottommost_line().0 {
        cells += pair.candidate.grid()[Line(line)].len();
    }
    let read = started.elapsed();
    let started = Instant::now();
    pair.candidate.release_expanded();
    println!("unpack through Index: {cells} cells in {read:?}, release {:?}", started.elapsed());

    let started = Instant::now();
    pair.candidate.resize(TermSize::new(80, 24));
    println!("resize 93 -> 80 columns: {:?}", started.elapsed());
    let started = Instant::now();
    pair.candidate.resize(TermSize::new(93, 24));
    println!("resize 80 -> 93 columns: {:?}", started.elapsed());
    let started = Instant::now();
    pair.reference.resize(TermSize::new(80, 24));
    println!("reference resize 93 -> 80 columns: {:?}", started.elapsed());
    let started = Instant::now();
    pair.reference.resize(TermSize::new(93, 24));
    println!("reference resize 80 -> 93 columns: {:?}", started.elapsed());
}
