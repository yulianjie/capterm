use alacritty_terminal::{
    Term,
    grid::Dimensions,
    index::{Column, Direction, Point},
    term::search::{Match, RegexIter, RegexSearch},
};
use gpui_kit::{Entity, Subscription, Task, component::input::InputState};

use super::TerminalEvents;

const MAX_MATCHES: usize = 100_000;

#[derive(Default)]
pub(super) struct Search {
    pub(super) input: Option<(Entity<InputState>, Subscription)>,
    pub(super) open: bool,
    pub(super) regex: bool,
    pub(super) case_sensitive: bool,
    pub(super) matches: Vec<Match>,
    pub(super) current: usize,
    pub(super) pending: Option<Task<()>>,
    invalid: bool,
    truncated: bool,
}

impl Search {
    pub(super) fn clear_matches(&mut self) {
        self.matches = Vec::new();
        self.current = 0;
    }

    pub(super) fn update(&mut self, term: &Term<TerminalEvents>, query: &str, reset: bool) {
        if query.is_empty() {
            self.clear_matches();
            self.invalid = false;
            self.truncated = false;
            return;
        }
        let previous = (!reset)
            .then(|| self.matches.get(self.current))
            .flatten()
            .cloned();
        self.matches.clear();
        self.current = 0;
        self.invalid = false;
        self.truncated = false;
        let body = if self.regex {
            query.to_owned()
        } else {
            let mut escaped = String::new();
            for character in query.chars() {
                if "\\.^$|?*+()[]{}".contains(character) {
                    escaped.push('\\');
                }
                escaped.push(character);
            }
            escaped
        };
        let case = if self.case_sensitive { "-i" } else { "i" };
        let Ok(mut regex) = RegexSearch::new(&format!("(?{case}:{body})")) else {
            self.invalid = true;
            return;
        };
        let start = Point::new(term.topmost_line(), Column(0));
        let end = Point::new(term.bottommost_line(), term.last_column());
        let mut matches = RegexIter::new(start, end, Direction::Right, term, &mut regex);
        self.matches.extend(matches.by_ref().take(MAX_MATCHES));
        self.truncated = matches.next().is_some();
        self.current = previous.map_or_else(
            || {
                let top = -(term.grid().display_offset() as i32);
                let index = self.matches.partition_point(|hit| hit.start().line.0 < top);
                if index == self.matches.len() {
                    index.saturating_sub(1)
                } else {
                    index
                }
            },
            |previous| {
                self.matches
                    .partition_point(|hit| hit.start() < previous.start())
                    .min(self.matches.len().saturating_sub(1))
            },
        );
    }

    pub(super) fn label(&self) -> String {
        if self.invalid {
            return "正则无效".into();
        }
        let len = self.matches.len();
        let current = if len == 0 { 0 } else { self.current + 1 };
        let more = if self.truncated { "+" } else { "" };
        format!("{current} / {len}{more}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{TerminalSize, timeline::row_key};
    use alacritty_terminal::{
        grid::Scroll,
        index::{Line, Side},
        selection::{Selection, SelectionType},
        term::Config,
        vte::ansi::Processor,
    };

    #[test]
    fn case_and_regex_switches_control_matching_independently() {
        let mut term = Term::new(
            Config::default(),
            &TerminalSize::default(),
            TerminalEvents::default(),
        );
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"Warn WARN warn W.rn");
        let mut search = Search::default();
        search.update(&term, "WARN", true);
        assert_eq!(search.matches.len(), 3);
        search.case_sensitive = true;
        search.update(&term, "WARN", true);
        assert_eq!(search.matches.len(), 1);
        search.update(&term, "W.rn", true);
        assert_eq!(search.matches.len(), 1);
        search.regex = true;
        search.update(&term, "W.rn", true);
        assert_eq!(search.matches.len(), 2);
    }

    #[test]
    fn clearing_a_search_releases_retained_matches() {
        let mut term = Term::new(
            Config::default(),
            &TerminalSize::default(),
            TerminalEvents::default(),
        );
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"many many matches");
        let mut search = Search::default();
        search.update(&term, "a", true);
        assert!(!search.matches.is_empty());

        search.update(&term, "", true);
        assert_eq!(search.matches.capacity(), 0);
        assert_eq!(search.label(), "0 / 0");

        search.update(&term, "a", true);
        assert!(!search.matches.is_empty());
        search.clear_matches();
        assert_eq!(search.matches.capacity(), 0);
    }

    #[test]
    fn truncating_spare_rows_preserves_history_selection_search_and_reflow() {
        let size = TerminalSize {
            cols: 16,
            rows: 3,
            ..TerminalSize::default()
        };
        let make_term = || {
            Term::new(
                Config {
                    scrolling_history: 100,
                    ..Config::default()
                },
                &size,
                TerminalEvents::default(),
            )
        };
        let mut trimmed = make_term();
        let mut reference = make_term();
        for term in [&mut trimmed, &mut reference] {
            let mut parser: Processor = Processor::new();
            parser.advance(
                term,
                b"first long wrapping line\r\nsecond line\r\nthird line\r\nfourth line",
            );
            term.grid_mut().scroll_display(Scroll::Top);
            let start = Point::new(term.topmost_line(), Column(0));
            let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
            selection.update(Point::new(Line(0), Column(5)), Side::Right);
            term.selection = Some(selection);
        }
        let before_keys: Vec<_> = (trimmed.topmost_line().0..=trimmed.bottommost_line().0)
            .map(|line| row_key(trimmed.grid(), Line(line)))
            .collect();
        let before_selection = trimmed.selection_to_string();
        assert!(before_selection.is_some());
        trimmed.grid_mut().truncate();
        let after_keys: Vec<_> = (trimmed.topmost_line().0..=trimmed.bottommost_line().0)
            .map(|line| row_key(trimmed.grid(), Line(line)))
            .collect();
        assert_eq!(before_keys, after_keys);
        assert_eq!(
            trimmed.grid().display_offset(),
            reference.grid().display_offset()
        );
        assert_eq!(trimmed.selection_to_string(), before_selection);
        let mut a = Search::default();
        let mut b = Search::default();
        a.update(&trimmed, "line", true);
        b.update(&reference, "line", true);
        assert!(!a.matches.is_empty());
        assert_eq!(a.matches, b.matches);

        // A resumed session can allocate new history after the cache was freed.
        for term in [&mut trimmed, &mut reference] {
            let mut parser: Processor = Processor::new();
            parser.advance(term, b"\r\nfifth line");
        }
        let resized = TerminalSize { cols: 8, ..size };
        trimmed.resize(resized);
        reference.resize(resized);
        assert_eq!(trimmed.topmost_line(), reference.topmost_line());
        for line in trimmed.topmost_line().0..=trimmed.bottommost_line().0 {
            assert_eq!(
                &trimmed.grid()[Line(line)][..],
                &reference.grid()[Line(line)][..]
            );
        }
    }
}
