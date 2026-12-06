use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    hash::{DefaultHasher, Hash, Hasher},
    num::NonZeroU64,
    time::Duration,
};

use alacritty_terminal::{
    grid::{Dimensions, Grid},
    index::{Column, Line},
    term::cell::{Cell, Flags, LineLength},
};
use chrono::{DateTime, Local};

use super::{
    completion::ShellInput,
    prompt::{Prompt, PromptColors, cell_chars},
};

#[derive(Clone, Copy, Default)]
pub enum TimestampFormat {
    #[default]
    Seconds,
    Milliseconds,
    Relative,
}

#[derive(Default)]
pub(super) struct Timeline {
    rows: HashMap<usize, RowStamp>,
    logical_times: HashMap<u64, DateTime<Local>>,
    last_history: Option<usize>,
    next_number: u64,
    start: Option<DateTime<Local>>,
    pub(super) commands: BTreeMap<u64, CommandBlock>,
    active_command: Option<u64>,
    has_shell_markers: bool,
    pending_prompt: Option<(u64, usize)>,
    pub(super) systems: BTreeMap<u64, Vec<SystemLine>>,
}

pub(super) struct SystemLine {
    pub(super) time: DateTime<Local>,
    pub(super) text: String,
}

#[derive(Clone, Copy)]
pub(super) struct Stamp {
    pub(super) number: u64,
    pub(super) time: DateTime<Local>,
    pub(super) live: bool,
}

struct RowStamp {
    number: u64,
    live: bool,
    text_hash: Option<NonZeroU64>,
}

pub(super) struct CommandBlock {
    started: Option<DateTime<Local>>,
    pub(super) elapsed: Option<Duration>,
    pub(super) status: Option<i32>,
    pub(super) last_line: Option<u64>,
    pub(super) collapsed: bool,
    prompt: Option<Prompt>,
    edit_prompt: Option<EditPrompt>,
}

struct EditPrompt {
    column: usize,
    text: String,
}

impl EditPrompt {
    fn capture(grid: &Grid<Cell>, line: Line) -> Option<Self> {
        let cursor = grid.cursor.point.column.0;
        let row = &grid[line];
        (!grid.cursor.input_needs_wrap
            && !wraps(grid, line)
            && !row[Column(cursor)..].iter().any(has_text))
        .then(|| Self {
            column: cursor,
            text: cells_text(&row[..Column(cursor)]),
        })
    }
}

impl CommandBlock {
    fn new() -> Self {
        Self {
            started: None,
            elapsed: None,
            status: None,
            last_line: None,
            collapsed: false,
            prompt: None,
            edit_prompt: None,
        }
    }

    pub(super) fn running(&self) -> bool {
        self.started.is_some() && self.last_line.is_none()
    }
}

impl Timeline {
    /// (stamped rows, row capacity, numbered lines, line capacity), for memory accounting.
    #[cfg(test)]
    pub(super) fn sizes(&self) -> (usize, usize, usize, usize) {
        (
            self.rows.len(),
            self.rows.capacity(),
            self.logical_times.len(),
            self.logical_times.capacity(),
        )
    }

    pub(super) fn latest_prompt(&self) -> Option<u64> {
        self.commands.last_key_value().map(|(&number, _)| number)
    }

    pub(super) fn captured_prompt(&self, number: u64) -> Option<&str> {
        Some(self.commands.get(&number)?.prompt.as_ref()?.text())
    }

    pub(super) fn shell_input(&self, grid: &Grid<Cell>) -> Option<ShellInput> {
        let number = self.active_command?;
        let block = self.commands.get(&number)?;
        let prompt = block.edit_prompt.as_ref()?;
        let cursor = grid.cursor.point;
        let row = &grid[cursor.line];
        if block.started.is_some()
            || block.last_line.is_some()
            || self.stamp(grid, cursor.line)?.number != number
            || self.logical_start(grid, cursor.line, number) != cursor.line
            || wraps(grid, cursor.line)
            || grid.cursor.input_needs_wrap
            || cursor.column.0 < prompt.column
            || row[cursor.column].flags.contains(Flags::WIDE_CHAR_SPACER)
            || cells_text(&row[..Column(prompt.column)]) != prompt.text
        {
            return None;
        }
        Some(ShellInput {
            prompt: number,
            before: cells_text(&row[Column(prompt.column)..cursor.column]),
            after: cells_text(&row[cursor.column..row.line_length().max(cursor.column)])
                .trim_end()
                .to_owned(),
        })
    }

    pub(super) fn touch(
        &mut self,
        grid: &Grid<Cell>,
        line: Line,
        time: DateTime<Local>,
        fresh: bool,
        live: bool,
    ) {
        self.start.get_or_insert(time);
        let key = row_key(grid, line);
        let previous = (!fresh).then(|| self.rows.get(&key)).flatten();
        let number = if let Some(continuation) = self.continued_from(grid, line) {
            continuation.number
        } else if let Some(previous) = previous {
            previous.number
        } else {
            self.next_number += 1;
            self.next_number
        };
        if previous.is_some_and(|stamp| {
            stamp.number == number
                && self.logical_times.get(&number) == Some(&time)
                && stamp.live == live
                && stamp.text_hash.is_none()
        }) {
            return;
        }
        self.logical_times.insert(number, time);
        self.rows.insert(
            key,
            RowStamp {
                number,
                live,
                text_hash: None,
            },
        );
    }

    pub(super) fn ensure(&mut self, grid: &Grid<Cell>, line: Line, time: DateTime<Local>) {
        if self.stamp(grid, line).is_none() {
            self.touch(grid, line, time, false, false);
        }
    }

    pub(super) fn output(&mut self, grid: &Grid<Cell>, time: DateTime<Local>) {
        let mut history_start = Line(0);
        for line in (grid.topmost_line().0..0).rev().map(Line) {
            if Some(row_key(grid, line)) == self.last_history {
                break;
            }
            history_start = line;
        }
        for line in (history_start.0..grid.screen_lines() as i32).map(Line) {
            let key = row_key(grid, line);
            let hash = row_text_hash(grid, line);
            if let Some(stamp) = self.rows.get_mut(&key) {
                if stamp.text_hash.is_some() && stamp.text_hash != hash {
                    self.logical_times.insert(stamp.number, time);
                    stamp.live = line.0 >= 0 && hash.is_some();
                }
                stamp.text_hash = hash;
                if line.0 < 0 {
                    stamp.live = false;
                }
            } else if hash.is_some() {
                self.touch(grid, line, time, false, false);
                if let Some(stamp) = self.rows.get_mut(&key) {
                    stamp.text_hash = hash;
                }
            }
        }
        self.update_history_anchor(grid);
        // A cleanup scans the entire grid. Keep it infrequent when the
        // history is large and rows are being recycled at a steady rate.
        let cleanup_slack = (grid.total_lines() / 8).max(1024);
        if self.rows.len() > grid.total_lines().saturating_add(128)
            || self.logical_times.len() > self.rows.len().saturating_add(cleanup_slack)
        {
            self.retain_live(grid);
        }
        if !self.has_shell_markers {
            self.detect_prompt(grid, time);
        }
    }

    pub(super) fn clear_reused(&mut self, grid: &Grid<Cell>, line: Line) {
        self.rows.remove(&row_key(grid, line));
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            next_number: self.next_number,
            start: self.start,
            ..Self::default()
        };
    }

    pub(super) fn stamp(&self, grid: &Grid<Cell>, line: Line) -> Option<Stamp> {
        let row = self.rows.get(&row_key(grid, line))?;
        Some(Stamp {
            number: row.number,
            time: self.logical_times[&row.number],
            live: row.live,
        })
    }

    pub(super) fn continued_from(&self, grid: &Grid<Cell>, line: Line) -> Option<Stamp> {
        let previous = line - 1;
        (previous >= grid.topmost_line() && wraps(grid, previous))
            .then(|| self.stamp(grid, previous))
            .flatten()
    }

    pub(super) fn before_resize(&self, grid: &Grid<Cell>) -> Vec<Option<Stamp>> {
        let mut logical = Vec::new();
        let mut previous_wrapped = false;
        for line in (grid.topmost_line().0..grid.screen_lines() as i32).map(Line) {
            let stamp = self.stamp(grid, line);
            if previous_wrapped {
                if let Some(stamp) = stamp {
                    let last: &mut Option<Stamp> =
                        logical.last_mut().expect("previous logical line");
                    if last.is_none_or(|previous| stamp.time > previous.time) {
                        *last = Some(stamp);
                    }
                }
            } else {
                logical.push(stamp);
            }
            previous_wrapped = wraps(grid, line);
        }
        while logical.last().is_some_and(Option::is_none) {
            logical.pop();
        }
        logical
    }

    pub(super) fn resized(&mut self, grid: &Grid<Cell>, logical: Vec<Option<Stamp>>) {
        let mut groups = Vec::new();
        let mut start = grid.topmost_line();
        for line in (grid.topmost_line().0..grid.screen_lines() as i32).map(Line) {
            if !wraps(grid, line) {
                groups.push((start, line));
                start = line + 1;
            }
        }
        // The last row with text is the one that counts, so look for it from the bottom instead
        // of reading all of the history.
        let last_text = (grid.topmost_line().0..grid.screen_lines() as i32)
            .rev()
            .map(Line)
            .find(|&line| grid.with_row(line, |row| row[..].iter().any(has_text)));
        let last_used = last_text.map_or(grid.cursor.point.line, |line| {
            line.max(grid.cursor.point.line)
        });
        // Preserve chronological metadata through terminal reflow. Empty screen
        // rows below the cursor are spare capacity and are never numbered.
        let meaningful = groups.partition_point(|(start, _)| *start <= last_used);
        let offset = logical.len().saturating_sub(meaningful);
        self.rows.clear();
        self.logical_times.clear();
        for ((start, end), stamp) in groups.into_iter().zip(logical.into_iter().skip(offset)) {
            if let Some(stamp) = stamp {
                self.logical_times.insert(stamp.number, stamp.time);
                for line in (start.0..=end.0).map(Line) {
                    self.rows.insert(
                        row_key(grid, line),
                        RowStamp {
                            number: stamp.number,
                            live: stamp.live,
                            text_hash: row_text_hash(grid, line),
                        },
                    );
                }
            }
        }
        self.shrink_maps();
        self.update_history_anchor(grid);
    }

    /// The maps keep the capacity of their largest size, which would stay allocated for as long
    /// as the history is large.
    fn shrink_maps(&mut self) {
        self.rows.shrink_to(self.rows.len() + self.rows.len() / 4);
        self.logical_times
            .shrink_to(self.logical_times.len() + self.logical_times.len() / 4);
    }

    pub(super) fn formatted_log(&self, grid: &Grid<Cell>, format: TimestampFormat) -> String {
        let mut log = String::new();
        let mut last_number = None;
        let mut last_timestamp: Option<(DateTime<Local>, String)> = None;
        for line in (grid.topmost_line().0..=grid.bottommost_line().0).map(Line) {
            if let Some(stamp) = self.stamp(grid, line) {
                let continuation = last_number == Some(stamp.number);
                if !continuation {
                    if let Some(messages) = self.systems.get(&stamp.number) {
                        for message in messages {
                            writeln!(
                                log,
                                "· {}  {}",
                                self.timestamp(message.time, format),
                                message.text
                            )
                            .unwrap();
                        }
                    }
                    if last_timestamp.as_ref().is_none_or(|(time, _)| {
                        *time != stamp.time || time.offset() != stamp.time.offset()
                    }) {
                        last_timestamp = Some((stamp.time, self.timestamp(stamp.time, format)));
                    }
                    let timestamp = &last_timestamp.as_ref().unwrap().1;
                    write!(log, "{} {timestamp}  ", stamp.number).unwrap();
                }
                last_number = Some(stamp.number);
                append_row_text(&mut log, grid, line);
                if !wraps(grid, line) {
                    log.push('\n');
                }
            }
        }
        for message in self.pending_systems() {
            writeln!(
                log,
                "· {}  {}",
                self.timestamp(message.time, format),
                message.text
            )
            .unwrap();
        }
        log
    }

    pub(super) fn timestamp(&self, time: DateTime<Local>, format: TimestampFormat) -> String {
        match format {
            TimestampFormat::Seconds => time.format("%H:%M:%S").to_string(),
            TimestampFormat::Milliseconds => time.format("%H:%M:%S%.3f").to_string(),
            TimestampFormat::Relative => {
                let seconds = self
                    .start
                    .map_or(0, |start| (time - start).num_seconds().max(0));
                format!(
                    "+{:02}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                )
            }
        }
    }

    pub(super) fn prompt(&mut self, grid: &Grid<Cell>, time: DateTime<Local>) {
        self.has_shell_markers = true;
        self.pending_prompt = None;
        let line = grid.cursor.point.line;
        self.ensure(grid, line, time);
        if let Some(stamp) = self.stamp(grid, line) {
            if let Some(last) = self
                .active_command
                .take()
                .and_then(|number| self.commands.get_mut(&number))
                && last.last_line.is_none()
            {
                last.last_line = Some(stamp.number.saturating_sub(1));
            }
            self.commands
                .entry(stamp.number)
                .or_insert_with(CommandBlock::new);
            self.active_command = Some(stamp.number);
            if self.continued_from(grid, line).is_none() && !grid.cursor.input_needs_wrap {
                self.pending_prompt = Some((stamp.number, grid.cursor.point.column.0));
            }
        }
    }

    pub(super) fn end_prompt(&mut self, grid: &Grid<Cell>) {
        let Some((number, column)) = self.pending_prompt.take() else {
            return;
        };
        let line = grid.cursor.point.line;
        if self
            .stamp(grid, line)
            .is_some_and(|stamp| stamp.number == number)
        {
            let first = self.logical_start(grid, line, number);
            if let Some(block) = self.commands.get_mut(&number) {
                block.prompt = Prompt::capture(grid, first, column);
                if first == line {
                    block.edit_prompt = EditPrompt::capture(grid, line);
                }
            }
        }
    }

    pub(super) fn prompt_colors(
        &self,
        grid: &Grid<Cell>,
        line: Line,
        number: u64,
    ) -> Option<PromptColors> {
        let prompt = self.commands.get(&number)?.prompt.as_ref()?;
        prompt.colors(grid, self.logical_start(grid, line, number))
    }

    fn logical_start(&self, grid: &Grid<Cell>, mut line: Line, number: u64) -> Line {
        while self
            .continued_from(grid, line)
            .is_some_and(|stamp| stamp.number == number)
        {
            line -= 1;
        }
        line
    }

    pub(super) fn start_command(&mut self, time: DateTime<Local>) {
        self.has_shell_markers = true;
        self.pending_prompt = None;
        if let Some(block) = self
            .active_command
            .and_then(|number| self.commands.get_mut(&number))
        {
            block.started = Some(time);
        }
    }

    pub(super) fn start_fallback(&mut self, time: DateTime<Local>) {
        if !self.has_shell_markers
            && let Some(block) = self
                .active_command
                .and_then(|number| self.commands.get_mut(&number))
        {
            block.started.get_or_insert(time);
        }
    }

    pub(super) fn finish_command(
        &mut self,
        grid: &Grid<Cell>,
        time: DateTime<Local>,
        status: Option<i32>,
    ) {
        self.has_shell_markers = true;
        self.pending_prompt = None;
        let line = grid.cursor.point.line;
        let last_line = self.stamp(grid, line).or_else(|| {
            (line > grid.topmost_line())
                .then(|| self.stamp(grid, line - 1))
                .flatten()
        });
        if let Some((number, block)) = self
            .active_command
            .take()
            .and_then(|number| self.commands.get_mut(&number).map(|block| (number, block)))
        {
            block.status = status;
            block.elapsed = block
                .started
                .and_then(|started| (time - started).to_std().ok());
            block.last_line = Some(last_line.map_or(number, |stamp| stamp.number).max(number));
        }
    }

    pub(super) fn command_for(&self, number: u64) -> Option<(u64, &CommandBlock)> {
        let (&start, block) = self.commands.range(..=number).next_back()?;
        (start == number || block.last_line.is_some_and(|last| number <= last) || block.running())
            .then_some((start, block))
    }

    pub(super) fn system_at_cursor(
        &mut self,
        grid: &Grid<Cell>,
        time: DateTime<Local>,
        message: String,
    ) {
        let line = grid.cursor.point.line;
        let next = self
            .stamp(grid, line)
            .map_or(self.next_number + 1, |stamp| stamp.number);
        self.system_before(next, time, message);
    }

    pub(super) fn system_after_output(&mut self, time: DateTime<Local>, message: String) {
        self.system_before(self.next_number + 1, time, message);
    }

    pub(super) fn pending_systems(&self) -> &[SystemLine] {
        self.systems
            .get(&(self.next_number + 1))
            .map_or(&[], Vec::as_slice)
    }

    fn system_before(&mut self, next: u64, time: DateTime<Local>, message: String) {
        self.start.get_or_insert(time);
        self.systems.entry(next).or_default().push(SystemLine {
            time,
            text: message,
        });
    }

    fn detect_prompt(&mut self, grid: &Grid<Cell>, time: DateTime<Local>) {
        let line = grid.cursor.point.line;
        let Some(stamp) = self.stamp(grid, line) else {
            return;
        };
        let text = row_text(grid, line);
        let prompt = text.trim_end();
        let has_prompt_suffix = prompt.ends_with(['$', '#', '❯', '%', '>']);
        let recognizable = is_powershell_prompt(prompt)
            || is_cmd_prompt(prompt)
            || is_minimal_shell_prompt(prompt)
            || has_prompt_suffix
                && prompt.split_whitespace().next().is_some_and(|part| {
                    (part.contains('@') && (part.contains(':') || prompt.contains(' ')))
                        || matches!(part, "❯" | "%")
                });
        let cursor = grid.cursor.point.column.0 + usize::from(grid.cursor.input_needs_wrap);
        let styled_prompt = if has_prompt_suffix
            && self
                .commands
                .get(&stamp.number)
                .is_none_or(|block| block.prompt.is_none())
            && grid[line][Column(cursor)..]
                .iter()
                .all(|cell| cell.c == ' ')
        {
            Prompt::capture(grid, self.logical_start(grid, line, stamp.number), 0)
        } else {
            None
        };
        if styled_prompt.is_some()
            || recognizable
            || has_prompt_suffix
                && prompt.split_whitespace().next().is_some_and(|part| {
                    part.contains('@')
                        || part.contains(':')
                        || part == "❯"
                        || part == "$"
                        || part == "%"
                })
        {
            if let Some(previous) = self
                .active_command
                .filter(|&previous| previous < stamp.number)
                && let Some(previous) = self.commands.get_mut(&previous)
            {
                previous.last_line = Some(stamp.number - 1);
                previous.elapsed = previous
                    .started
                    .and_then(|started| (time - started).to_std().ok());
            }
            let block = self
                .commands
                .entry(stamp.number)
                .or_insert_with(CommandBlock::new);
            if recognizable && block.edit_prompt.is_none() && block.started.is_none() {
                block.edit_prompt = EditPrompt::capture(grid, line);
            }
            if let Some(prompt) = styled_prompt {
                block.prompt = Some(prompt);
            }
            self.active_command = Some(stamp.number);
        }
    }

    fn update_history_anchor(&mut self, grid: &Grid<Cell>) {
        self.last_history = (grid.history_size() > 0).then(|| row_key(grid, Line(-1)));
    }

    fn retain_live(&mut self, grid: &Grid<Cell>) {
        let live: HashSet<_> = (grid.topmost_line().0..grid.screen_lines() as i32)
            .map(|line| row_key(grid, Line(line)))
            .collect();
        self.rows.retain(|key, _| live.contains(key));
        let oldest = self
            .rows
            .values()
            .map(|stamp| stamp.number)
            .min()
            .unwrap_or_default();
        if self.logical_times.len() > self.rows.len().saturating_add(128) {
            let live_numbers: HashSet<_> = self.rows.values().map(|row| row.number).collect();
            self.logical_times
                .retain(|number, _| live_numbers.contains(number));
        }
        self.commands
            .retain(|number, block| block.last_line.unwrap_or(*number) >= oldest);
        self.systems.retain(|number, _| *number >= oldest);
        self.shrink_maps();
    }
}

fn is_cmd_prompt(prompt: &str) -> bool {
    let bytes = prompt.as_bytes();
    bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'\\'
        && prompt
            .strip_suffix('>')
            .is_some_and(|path| !path.contains(['>', '<', '|', '"']))
}

fn cells_text(cells: &[Cell]) -> String {
    cells
        .iter()
        .filter(|cell| {
            !cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        })
        .flat_map(cell_chars)
        .collect()
}

fn is_minimal_shell_prompt(prompt: &str) -> bool {
    let Some(body) = prompt.strip_suffix(['$', '#']) else {
        return false;
    };
    // BusyBox ash commonly shows "/path #" and Bash without an rc file uses
    // "bash-5.2#". Some containers reduce PS1 to the marker alone.
    body.is_empty()
        || body.starts_with(['/', '~']) && body.ends_with(' ')
        || body
            .strip_prefix("bash-")
            .or_else(|| body.strip_prefix("sh-"))
            .is_some_and(|version| {
                !version.is_empty() && version.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            })
}

pub(super) fn is_powershell_prompt(text: &str) -> bool {
    let Some(path) = text
        .trim_end()
        .strip_prefix("PS ")
        .and_then(|text| text.strip_suffix('>'))
    else {
        return false;
    };
    let path = path.trim_end_matches('>');
    path.starts_with(['/', '\\'])
        || path
            .split_once(':')
            .is_some_and(|(drive, path)| !drive.is_empty() && path.starts_with(['/', '\\']))
}

pub(super) fn row_key(grid: &Grid<Cell>, line: Line) -> usize {
    // Rows keep their identity while they scroll, are recycled or are stored compactly. Reading
    // it does not unpack a compact row.
    grid.row_id(line) as usize
}

pub(super) fn row_text(grid: &Grid<Cell>, line: Line) -> String {
    let mut result = String::new();
    append_row_text(&mut result, grid, line);
    result
}

fn append_row_text(result: &mut String, grid: &Grid<Cell>, line: Line) {
    let start = result.len();
    grid.with_row(line, |row| {
        for cell in &row[..row.line_length()] {
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            result.push(cell.c);
            if let Some(extra) = cell.zerowidth() {
                result.extend(extra);
            }
        }
    });
    result.truncate(start + result[start..].trim_end().len());
}

pub(super) fn wraps(grid: &Grid<Cell>, line: Line) -> bool {
    grid.row_wraps(line)
}

fn has_text(cell: &Cell) -> bool {
    !cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        && (cell.c != ' ' || cell.zerowidth().is_some_and(|chars| !chars.is_empty()))
}

fn row_text_hash(grid: &Grid<Cell>, line: Line) -> Option<NonZeroU64> {
    let mut hash = DefaultHasher::new();
    let mut has_content = false;
    grid.with_row(line, |row| {
        for (column, cell) in row[..].iter().enumerate() {
            if has_text(cell) {
                let extra = cell.zerowidth();
                hash.write_u64(
                    (column as u64) << 32 | u64::from(cell.c) << 1 | u64::from(extra.is_some()),
                );
                if let Some(chars) = extra {
                    chars.hash(&mut hash);
                }
                has_content = true;
            }
        }
    });
    has_content.then(|| NonZeroU64::new(hash.finish().max(1)).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_grid_line(grid: &mut Grid<Cell>, text: &str) {
        for (column, ch) in text.chars().enumerate() {
            grid[Line(0)][Column(column)].c = ch;
        }
        grid.cursor.point.column = Column(text.chars().count());
    }

    #[test]
    fn shell_completion_reads_only_the_current_marked_command_and_preserves_the_suffix() {
        let mut grid = Grid::<Cell>::new(2, 80, 0);
        let mut timeline = Timeline::default();
        let now = Local::now();
        timeline.prompt(&grid, now);
        write_grid_line(&mut grid, "custom prompt: ");
        timeline.end_prompt(&grid);

        write_grid_line(&mut grid, "custom prompt: git tus");
        grid.cursor.point.column -= 3;
        let input = timeline.shell_input(&grid).unwrap();
        assert_eq!(input.before, "git ");
        assert_eq!(input.after, "tus");
        timeline.start_command(now);
        assert!(timeline.shell_input(&grid).is_none());
    }

    #[test]
    fn shell_completion_fallback_ignores_program_prompts_and_starts_at_a_new_shell_prompt() {
        let mut grid = Grid::<Cell>::new(2, 80, 0);
        let mut timeline = Timeline::default();
        let now = Local::now();
        write_grid_line(&mut grid, "user@host:~$ ");
        timeline.output(&grid, now);
        write_grid_line(&mut grid, "user@host:~$ passwd");
        assert_eq!(timeline.shell_input(&grid).unwrap().before, "passwd");
        timeline.start_fallback(now);
        assert!(timeline.shell_input(&grid).is_none());

        grid[Line(0)].reset(&Cell::default());
        timeline.clear_reused(&grid, Line(0));
        write_grid_line(&mut grid, "New password: ");
        timeline.output(&grid, now);
        assert!(timeline.shell_input(&grid).is_none());

        grid[Line(0)].reset(&Cell::default());
        timeline.clear_reused(&grid, Line(0));
        write_grid_line(&mut grid, "C:\\Users\\Jack>");
        timeline.output(&grid, now);
        assert!(timeline.shell_input(&grid).unwrap().before.is_empty());
    }

    #[test]
    fn timestamp_cleanup_evicts_rewritten_rows_even_with_an_older_live_row() {
        let grid = Grid::new(2, 80, 0);
        let mut timeline = Timeline::default();
        let time = Local::now();
        timeline.touch(&grid, Line(0), time, true, false);
        for _ in 0..1026 {
            timeline.touch(&grid, Line(1), time, true, false);
        }

        timeline.output(&grid, time);

        assert_eq!(timeline.logical_times.len(), 2);
        assert_eq!(timeline.stamp(&grid, Line(0)).unwrap().number, 1);
        assert_eq!(timeline.stamp(&grid, Line(1)).unwrap().number, 1027);
    }
}
