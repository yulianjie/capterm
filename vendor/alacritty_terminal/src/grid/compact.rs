//! Compact encoding of grid rows.
//!
//! Scrollback rows that are far away from the screen are rarely read, but they cost
//! `columns * size_of::<Cell>()` bytes each whatever they contain. A packed row instead stores the
//! UTF-8 text of its cells, run-length encoded styles and a sparse table for cell extras
//! (zero-width characters, hyperlinks, underline colors), and drops trailing cells that repeat the
//! last cell of the row. Unpacking restores exactly the original cells and the row's `occ`, so
//! packing is invisible to everything that reads or modifies rows.
//!
//! Layout of [`PackedRow::Data`] bytes, integers are LEB128 varints:
//!
//! ```text
//! flags            u8     see the `F_*` constants
//! len              varint number of cells in the row
//! occ              varint `Row::occ`
//! n                varint number of explicit cells (the remaining `len - n` cells equal the tail)
//! text             if F_WIDE_TEXT: varint byte length, then UTF-8 of the characters; else `n`
//!                  ASCII bytes. A character is one cell, except for the characters of runs with
//!                  `PAIR`, which are wide and followed by their spacer cell. Rows with such pairs
//!                  always have F_WIDE_TEXT, because they have fewer characters than cells.
//! runs             if F_RUNS: repeated `count varint, style` covering the `n` explicit cells
//! tail             if F_TAIL: `style, char varint` of the last cell of the row (else a default cell)
//! extras           if F_EXTRAS: `k varint`, then `k` x `start, count, arc index` varints
//!
//! style            head u8 (1: fg, 2: bg, 4: flags follow), fg color, bg color, flags varint
//! color            named color code 0..=28 | 0xFE index | 0xFF r g b
//! ```

use std::cell::RefCell;
use std::sync::Arc;

use crate::term::cell::{Cell, CellExtra, Flags};
use crate::vte::ansi::{Color, NamedColor, Rgb};

/// The text contains non-ASCII characters.
const F_WIDE_TEXT: u8 = 1;
/// Explicit cells have non-default styles, described by runs.
const F_RUNS: u8 = 2;
/// The last cell of the row is not a default cell.
const F_TAIL: u8 = 4;
/// All cells from `occ` on equal `Cell { bg: tail.bg, ..Cell::default() }`.
const F_PURE: u8 = 8;
/// The last cell of the row has `Flags::WRAPLINE`.
const F_WRAP: u8 = 16;
/// Some cells carry an `Arc<CellExtra>`.
const F_EXTRAS: u8 = 32;

const COLOR_INDEXED: u8 = 0xFE;
const COLOR_SPEC: u8 = 0xFF;

/// Marks a style of a run whose characters are wide and are each followed by their spacer cell:
/// the run then counts characters and holds two cells per character. Cells never have this flag
/// (the highest one is bit 14), so it can only mean that.
const PAIR: u16 = 1 << 15;

/// Every named color, ordered by `named_code`.
const NAMED_COLORS: [NamedColor; 29] = [
    NamedColor::Black,
    NamedColor::Red,
    NamedColor::Green,
    NamedColor::Yellow,
    NamedColor::Blue,
    NamedColor::Magenta,
    NamedColor::Cyan,
    NamedColor::White,
    NamedColor::BrightBlack,
    NamedColor::BrightRed,
    NamedColor::BrightGreen,
    NamedColor::BrightYellow,
    NamedColor::BrightBlue,
    NamedColor::BrightMagenta,
    NamedColor::BrightCyan,
    NamedColor::BrightWhite,
    NamedColor::Foreground,
    NamedColor::Background,
    NamedColor::Cursor,
    NamedColor::DimBlack,
    NamedColor::DimRed,
    NamedColor::DimGreen,
    NamedColor::DimYellow,
    NamedColor::DimBlue,
    NamedColor::DimMagenta,
    NamedColor::DimCyan,
    NamedColor::DimWhite,
    NamedColor::BrightForeground,
    NamedColor::DimForeground,
];

const DEFAULT_FG: Color = Color::Named(NamedColor::Foreground);
const DEFAULT_BG: Color = Color::Named(NamedColor::Background);

/// A row stored compactly, see the module documentation.
#[derive(Clone, Debug)]
pub enum PackedRow {
    /// A pristine row: `len` default cells and `occ == 0`.
    Blank { len: usize },
    /// Any other row.
    Data { bytes: Box<[u8]>, arcs: Option<Box<[Arc<CellExtra>]>> },
}

impl PackedRow {
    /// Heap memory owned by the packed row.
    pub fn heap_size(&self) -> usize {
        match self {
            PackedRow::Blank { .. } => 0,
            PackedRow::Data { bytes, arcs } => {
                bytes.len() + arcs.as_ref().map_or(0, |arcs| std::mem::size_of_val(&**arcs))
            },
        }
    }

    /// Whether the last cell of the row has `Flags::WRAPLINE`.
    pub fn wraps(&self) -> bool {
        match self {
            PackedRow::Blank { .. } => false,
            PackedRow::Data { bytes, .. } => bytes.first().is_some_and(|flags| flags & F_WRAP != 0),
        }
    }

    /// Number of cells in the row.
    pub fn len(&self) -> usize {
        match self {
            PackedRow::Blank { len } => *len,
            PackedRow::Data { bytes, .. } => {
                Reader::new(bytes).header().map_or(0, |header| header.len)
            },
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: Color,
    bg: Color,
    flags: Flags,
}

const DEFAULT_STYLE: Style = Style { fg: DEFAULT_FG, bg: DEFAULT_BG, flags: Flags::empty() };

/// Buffers reused by every `pack` call of a thread.
#[derive(Default)]
struct Scratch {
    head: Vec<u8>,
    text: Vec<u8>,
    runs: Vec<u8>,
    tail: Vec<u8>,
    extras: Vec<u8>,
    spans: Vec<(u32, u32, u32)>,
    arcs: Vec<Arc<CellExtra>>,
}

impl Scratch {
    fn clear(&mut self) {
        self.head.clear();
        self.text.clear();
        self.runs.clear();
        self.tail.clear();
        self.extras.clear();
        self.spans.clear();
        self.arcs.clear();
    }
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

fn put_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn named_code(color: NamedColor) -> u8 {
    let value = color as usize;
    (if value < 16 { value } else { value - 240 }) as u8
}

fn put_color(out: &mut Vec<u8>, color: Color) {
    match color {
        Color::Named(named) => out.push(named_code(named)),
        Color::Indexed(index) => out.extend_from_slice(&[COLOR_INDEXED, index]),
        Color::Spec(Rgb { r, g, b }) => out.extend_from_slice(&[COLOR_SPEC, r, g, b]),
    }
}

fn put_style(out: &mut Vec<u8>, style: Style) {
    let mut head = 0;
    if style.fg != DEFAULT_FG {
        head |= 1;
    }
    if style.bg != DEFAULT_BG {
        head |= 2;
    }
    if !style.flags.is_empty() {
        head |= 4;
    }
    out.push(head);
    if head & 1 != 0 {
        put_color(out, style.fg);
    }
    if head & 2 != 0 {
        put_color(out, style.bg);
    }
    if head & 4 != 0 {
        put_varint(out, u32::from(style.flags.bits()));
    }
}

/// Encode `cells`, or return `None` when the row should stay expanded.
pub(crate) fn pack(cells: &[Cell], occ: usize) -> Option<PackedRow> {
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        scratch.clear();
        let packed = pack_with(&mut scratch, cells, occ);
        scratch.clear();
        packed
    })
}

/// A cell that only differs from a default cell by an ASCII character.
#[inline(always)]
fn is_plain(cell: &Cell) -> bool {
    // Non-short-circuiting `&`, the common case is true in every term.
    ((cell.c as u32) < 0x80)
        & (cell.fg == DEFAULT_FG)
        & (cell.bg == DEFAULT_BG)
        & cell.flags.is_empty()
        & cell.extra.is_none()
}

#[inline(always)]
fn is_default(cell: &Cell) -> bool {
    (cell.c == ' ')
        & (cell.fg == DEFAULT_FG)
        & (cell.bg == DEFAULT_BG)
        & cell.flags.is_empty()
        & cell.extra.is_none()
}

/// Whether `spacer` is the cell that follows `wide` when a wide character is written.
#[inline]
fn is_spacer_of(wide: &Cell, spacer: &Cell) -> bool {
    spacer.c == ' '
        && spacer.fg == wide.fg
        && spacer.bg == wide.bg
        && spacer.flags == spacer_flags(wide.flags)
        && spacer.extra == wide.extra
}

/// Flags of the cell after a wide character with `flags`.
#[inline]
fn spacer_flags(flags: Flags) -> Flags {
    flags.difference(Flags::WIDE_CHAR).union(Flags::WIDE_CHAR_SPACER)
}

fn pack_with(scratch: &mut Scratch, cells: &[Cell], occ: usize) -> Option<PackedRow> {
    let len = cells.len();
    let (Some(tail), Ok(len32), Ok(occ32)) = (cells.last(), u32::try_from(len), u32::try_from(occ))
    else {
        return None;
    };

    // Explicit cells end at the last cell that differs from the tail.
    let default_tail = is_default(tail);
    let end = &cells[..len - 1];
    let n = if default_tail {
        end.iter().rposition(|cell| !is_default(cell))
    } else {
        end.iter().rposition(|cell| cell != tail)
    }
    .map_or(0, |index| index + 1);

    if n == 0 && default_tail && occ == 0 {
        return Some(PackedRow::Blank { len });
    }

    let mut flags = 0;
    let mut wide = false;

    // Text of the plain cells in front, which are most of them in ordinary output.
    scratch.text.reserve(n);
    let mut plain = 0;
    for cell in &cells[..n] {
        if !is_plain(cell) {
            break;
        }
        scratch.text.push(cell.c as u8);
        plain += 1;
    }

    // Text, styles and extras of the other explicit cells, which continue the default run.
    let mut run_style = DEFAULT_STYLE;
    let mut run_count = plain as u32;
    let mut has_runs = false;
    let mut last_arc: Option<(usize, u32)> = None;
    let mut index = plain;
    while index < n {
        let cell = &cells[index];
        // A wide character and its spacer cell only need the character, see `PAIR`.
        let pair = cell.flags.contains(Flags::WIDE_CHAR)
            && index + 1 < n
            && is_spacer_of(cell, &cells[index + 1]);
        let flags_bits = cell.flags.bits();
        if flags_bits & PAIR != 0 {
            // Not a flag that cells ever have, but its meaning here is `PAIR`.
            return None;
        }
        let style = Style {
            fg: cell.fg,
            bg: cell.bg,
            flags: if pair { Flags::from_bits_retain(flags_bits | PAIR) } else { cell.flags },
        };
        if style != run_style {
            if run_count != 0 {
                put_varint(&mut scratch.runs, run_count);
                put_style(&mut scratch.runs, run_style);
                has_runs = true;
            }
            run_style = style;
            run_count = 0;
        }
        run_count += 1;

        if cell.c.is_ascii() && !pair {
            scratch.text.push(cell.c as u8);
        } else {
            // The text of a row with pairs has fewer characters than cells, so its byte length is
            // stored as for any text with multi-byte characters.
            wide = true;
            let mut buf = [0; 4];
            scratch.text.extend_from_slice(cell.c.encode_utf8(&mut buf).as_bytes());
        }

        let width = if pair { 2 } else { 1 };
        if let Some(extra) = &cell.extra {
            note_extra(scratch, &mut last_arc, index, width, extra);
        }
        index += width;
    }
    if has_runs || run_style != DEFAULT_STYLE {
        // The last run is stored too, so that every explicit cell is covered.
        put_varint(&mut scratch.runs, run_count);
        put_style(&mut scratch.runs, run_style);
        flags |= F_RUNS;
    }

    if !default_tail {
        flags |= F_TAIL;
        put_style(&mut scratch.tail, Style { fg: tail.fg, bg: tail.bg, flags: tail.flags });
        put_varint(&mut scratch.tail, u32::from(tail.c));
    }
    if let Some(extra) = &tail.extra {
        // The `len - n` repeated cells share the extras of the tail.
        note_extra(scratch, &mut last_arc, n, len - n, extra);
    }
    if tail.flags.contains(Flags::WRAPLINE) {
        flags |= F_WRAP;
    }
    if wide {
        flags |= F_WIDE_TEXT;
    }
    if n <= occ && *tail == (Cell { bg: tail.bg, ..Cell::default() }) {
        flags |= F_PURE;
    }
    if !scratch.spans.is_empty() {
        flags |= F_EXTRAS;
        put_varint(&mut scratch.extras, scratch.spans.len() as u32);
        for &(start, count, arc) in &scratch.spans {
            put_varint(&mut scratch.extras, start);
            put_varint(&mut scratch.extras, count);
            put_varint(&mut scratch.extras, arc);
        }
    }

    scratch.head.push(flags);
    put_varint(&mut scratch.head, len32);
    put_varint(&mut scratch.head, occ32);
    put_varint(&mut scratch.head, n as u32);
    if wide {
        put_varint(&mut scratch.head, scratch.text.len() as u32);
    }

    let size = scratch.head.len()
        + scratch.text.len()
        + scratch.runs.len()
        + scratch.tail.len()
        + scratch.extras.len();
    let arc_size = std::mem::size_of_val(scratch.arcs.as_slice());
    // Keep rows that do not shrink well (for instance a different color in every cell).
    if size + arc_size > std::mem::size_of_val(cells) / 2 {
        return None;
    }

    let mut bytes = Vec::with_capacity(size);
    bytes.extend_from_slice(&scratch.head);
    bytes.extend_from_slice(&scratch.text);
    bytes.extend_from_slice(&scratch.runs);
    bytes.extend_from_slice(&scratch.tail);
    bytes.extend_from_slice(&scratch.extras);
    let arcs = (!scratch.arcs.is_empty()).then(|| scratch.arcs.drain(..).collect());
    Some(PackedRow::Data { bytes: bytes.into_boxed_slice(), arcs })
}

/// Record that `count` cells starting at `start` carry `extra`.
fn note_extra(
    scratch: &mut Scratch,
    last_arc: &mut Option<(usize, u32)>,
    start: usize,
    count: usize,
    extra: &Arc<CellExtra>,
) {
    let pointer = Arc::as_ptr(extra) as usize;
    let arc = match *last_arc {
        Some((last, arc)) if last == pointer => arc,
        _ => {
            let found = scratch.arcs.iter().position(|known| Arc::ptr_eq(known, extra));
            let arc = found.unwrap_or_else(|| {
                scratch.arcs.push(extra.clone());
                scratch.arcs.len() - 1
            });
            *last_arc = Some((pointer, arc as u32));
            arc as u32
        },
    };
    match scratch.spans.last_mut() {
        Some((last_start, last_count, last)) if *last == arc && (*last_start + *last_count) as usize == start => {
            *last_count += count as u32;
        },
        _ => scratch.spans.push((start as u32, count as u32, arc)),
    }
}

struct Header {
    flags: u8,
    len: usize,
    occ: usize,
    n: usize,
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn byte(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(byte)
    }

    fn varint(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for shift in (0..35).step_by(7) {
            let byte = self.byte()?;
            let bits = u32::from(byte & 0x7F);
            // The fifth byte only has room for four more bits.
            if shift == 28 && bits > 0x0F {
                return None;
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(count)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn header(&mut self) -> Option<Header> {
        let flags = self.byte()?;
        let len = self.varint()? as usize;
        let occ = self.varint()? as usize;
        let n = self.varint()? as usize;
        (len >= 1 && n < len).then_some(Header { flags, len, occ, n })
    }

    fn color(&mut self) -> Option<Color> {
        Some(match self.byte()? {
            COLOR_INDEXED => Color::Indexed(self.byte()?),
            COLOR_SPEC => Color::Spec(Rgb { r: self.byte()?, g: self.byte()?, b: self.byte()? }),
            code => Color::Named(*NAMED_COLORS.get(usize::from(code))?),
        })
    }

    fn style(&mut self) -> Option<Style> {
        let head = self.byte()?;
        let fg = if head & 1 != 0 { self.color()? } else { DEFAULT_FG };
        let bg = if head & 2 != 0 { self.color()? } else { DEFAULT_BG };
        let flags = if head & 4 != 0 {
            Flags::from_bits_retain(u16::try_from(self.varint()?).ok()?)
        } else {
            Flags::empty()
        };
        Some(Style { fg, bg, flags })
    }
}

/// Decode a packed row into its cells and `occ`. Cells have exactly the row length as capacity.
pub(crate) fn unpack(packed: &PackedRow) -> (Vec<Cell>, usize) {
    try_unpack(packed).unwrap_or_else(|| {
        // Rows are only produced by `pack`, so this indicates a bug. Do not take the terminal
        // down with it: a blank row of the right length keeps the grid consistent.
        debug_assert!(false, "corrupt packed row");
        (vec![Cell::default(); packed.len().max(1)], 0)
    })
}

fn try_unpack(packed: &PackedRow) -> Option<(Vec<Cell>, usize)> {
    match packed {
        PackedRow::Blank { len } => Some((vec![Cell::default(); *len], 0)),
        PackedRow::Data { bytes, arcs } => unpack_data(bytes, arcs.as_deref()),
    }
}

fn unpack_data(bytes: &[u8], arcs: Option<&[Arc<CellExtra>]>) -> Option<(Vec<Cell>, usize)> {
    let mut reader = Reader::new(bytes);
    let Header { flags, len, occ, n } = reader.header()?;
    let text = if flags & F_WIDE_TEXT == 0 {
        reader.take(n)?
    } else {
        let size = reader.varint()? as usize;
        reader.take(size)?
    };

    let mut cells: Vec<Cell> = Vec::with_capacity(len);
    let mut chars = Chars::new(text, flags & F_WIDE_TEXT != 0)?;
    if flags & F_RUNS != 0 {
        while cells.len() < n {
            let count = reader.varint()? as usize;
            let style = reader.style()?;
            let width = if style.flags.bits() & PAIR != 0 { 2 } else { 1 };
            if count == 0 || count.checked_mul(width)? > n - cells.len() {
                return None;
            }
            chars.fill(&mut cells, count, style)?;
        }
    } else {
        chars.fill(&mut cells, n, DEFAULT_STYLE)?;
    }

    let tail = if flags & F_TAIL != 0 {
        let style = reader.style()?;
        let c = char::from_u32(reader.varint()?)?;
        Cell { c, fg: style.fg, bg: style.bg, flags: style.flags, extra: None }
    } else {
        Cell::default()
    };
    cells.resize(len, tail);

    if flags & F_EXTRAS != 0 {
        let arcs = arcs?;
        for _ in 0..reader.varint()? {
            let start = reader.varint()? as usize;
            let count = reader.varint()? as usize;
            let arc = arcs.get(reader.varint()? as usize)?;
            for cell in cells.get_mut(start..start.checked_add(count)?)? {
                cell.extra = Some(arc.clone());
            }
        }
    }

    Some((cells, occ))
}

/// Cursor over the text of a packed row.
enum Chars<'a> {
    Ascii(&'a [u8]),
    Utf8(std::str::Chars<'a>),
}

impl<'a> Chars<'a> {
    fn new(text: &'a [u8], wide: bool) -> Option<Self> {
        if wide {
            Some(Chars::Utf8(std::str::from_utf8(text).ok()?.chars()))
        } else {
            Some(Chars::Ascii(text))
        }
    }

    /// The next character of the text.
    fn next(&mut self) -> Option<char> {
        match self {
            Chars::Ascii(text) => {
                let (&byte, rest) = text.split_first()?;
                *text = rest;
                Some(char::from(byte))
            },
            Chars::Utf8(chars) => chars.next(),
        }
    }

    /// Append the cells of a run of `count` characters (or cells) with `style`.
    fn fill(&mut self, cells: &mut Vec<Cell>, count: usize, style: Style) -> Option<()> {
        let Style { fg, bg, flags } = style;
        if flags.bits() & PAIR != 0 {
            let flags = Flags::from_bits_retain(flags.bits() & !PAIR);
            let spacer = spacer_flags(flags);
            for _ in 0..count {
                let c = self.next()?;
                cells.push(Cell { c, fg, bg, flags, extra: None });
                cells.push(Cell { c: ' ', fg, bg, flags: spacer, extra: None });
            }
            return Some(());
        }
        match self {
            Chars::Ascii(text) => {
                let (head, rest) = text.split_at_checked(count)?;
                cells.extend(
                    head.iter().map(|&byte| Cell { c: char::from(byte), fg, bg, flags, extra: None }),
                );
                *text = rest;
            },
            Chars::Utf8(chars) => {
                for _ in 0..count {
                    let c = chars.next()?;
                    cells.push(Cell { c, fg, bg, flags, extra: None });
                }
            },
        }
        Some(())
    }
}

/// The cells of a row of `packed` after `Row::reset(template)`, if they can be computed without
/// unpacking.
pub(crate) fn unpack_reset(packed: &PackedRow, template: &Cell) -> Option<Vec<Cell>> {
    let len = match packed {
        PackedRow::Blank { len } => *len,
        PackedRow::Data { bytes, .. } => {
            let mut reader = Reader::new(bytes);
            let Header { flags, len, .. } = reader.header()?;
            if flags & F_PURE == 0 {
                return None;
            }
            len
        },
    };
    Some(vec![Cell { bg: template.bg, ..Cell::default() }; len])
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::vte::ansi::Hyperlink as VteHyperlink;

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
    }

    #[test]
    fn named_color_codes_are_consistent() {
        for (index, color) in NAMED_COLORS.iter().enumerate() {
            assert_eq!(usize::from(named_code(*color)), index);
        }
        assert_eq!(named_code(NamedColor::Foreground), 16);
        assert_eq!(named_code(NamedColor::DimForeground), 28);
    }

    #[test]
    fn varints_round_trip() {
        for value in [0, 1, 127, 128, 300, 16_383, 16_384, 1 << 21, u32::MAX] {
            let mut bytes = Vec::new();
            put_varint(&mut bytes, value);
            assert_eq!(Reader::new(&bytes).varint(), Some(value));
        }
        assert_eq!(Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x01]).varint(), None);
        assert_eq!(Reader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0x7F]).varint(), None);
    }

    fn text_row(text: &str, columns: usize) -> Vec<Cell> {
        let mut cells = vec![Cell::default(); columns];
        for (cell, c) in cells.iter_mut().zip(text.chars()) {
            cell.c = c;
        }
        cells
    }

    fn assert_round_trip(cells: &[Cell], occ: usize) -> Option<PackedRow> {
        let packed = pack(cells, occ);
        if let Some(packed) = &packed {
            let summary = || -> String {
                cells
                    .iter()
                    .map(|cell| format!("{}:{:x}", cell.c, cell.flags.bits()))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let (unpacked, unpacked_occ) =
                try_unpack(packed).unwrap_or_else(|| panic!("cannot unpack {packed:?} of {}", summary()));
            assert_eq!(unpacked.len(), cells.len());
            for (index, (a, b)) in unpacked.iter().zip(cells).enumerate() {
                assert!(
                    a == b,
                    "cell {index} of {} differs: {a:?} instead of {b:?}\n{}",
                    cells.len(),
                    summary()
                );
            }
            assert_eq!(unpacked_occ, occ);
            assert_eq!(unpacked.capacity(), unpacked.len());
            assert_eq!(packed.len(), cells.len());
            assert_eq!(packed.wraps(), cells.last().unwrap().flags.contains(Flags::WRAPLINE));
        }
        packed
    }

    #[test]
    fn text_rows_shrink_a_lot() {
        let mut cells = text_row(&"the quick brown fox ".repeat(5)[..93], 93);
        cells[92].flags.insert(Flags::WRAPLINE);
        let packed = assert_round_trip(&cells, 93).expect("packed");
        assert!(packed.heap_size() < 110, "{}", packed.heap_size());

        let short = text_row("line 12345 the quick brown fox", 93);
        let packed = assert_round_trip(&short, 30).expect("packed");
        assert!(packed.heap_size() < 45, "{}", packed.heap_size());
    }

    #[test]
    fn pristine_rows_are_blank() {
        let cells = vec![Cell::default(); 40];
        assert!(matches!(assert_round_trip(&cells, 0), Some(PackedRow::Blank { len: 40 })));
        // A dirty but empty row must keep its occupancy.
        let packed = assert_round_trip(&cells, 7).expect("packed");
        assert!(matches!(packed, PackedRow::Data { .. }));
    }

    #[test]
    fn styles_wide_chars_and_extras_survive() {
        let mut cells = text_row("plain red bold wide", 40);
        for cell in &mut cells[6..9] {
            cell.fg = Color::Named(NamedColor::Red);
        }
        for cell in &mut cells[10..14] {
            cell.flags.insert(Flags::BOLD | Flags::UNDERLINE);
            cell.bg = Color::Spec(Rgb { r: 1, g: 2, b: 3 });
        }
        cells[15].c = '世';
        cells[15].flags.insert(Flags::WIDE_CHAR);
        cells[16].flags.insert(Flags::WIDE_CHAR_SPACER);
        cells[17].fg = Color::Indexed(200);
        cells[17].push_zerowidth('\u{301}');
        cells[17].push_zerowidth('\u{302}');
        let link = crate::term::cell::Hyperlink::from(VteHyperlink {
            id: Some("id".into()),
            uri: "https://example.com".into(),
        });
        for cell in &mut cells[20..25] {
            cell.set_hyperlink(Some(link.clone()));
        }
        cells[22].set_underline_color(Some(Color::Spec(Rgb { r: 9, g: 8, b: 7 })));
        // The tail carries a hyperlink and the wrap flag.
        for cell in &mut cells[30..] {
            cell.set_hyperlink(Some(link.clone()));
        }
        cells[39].flags.insert(Flags::WRAPLINE);
        assert_round_trip(&cells, 40).expect("packed");
    }

    /// A wide character and the spacer after it, styled like `Term::input` does.
    fn wide_pair(c: char, style: impl Fn(&mut Cell)) -> [Cell; 2] {
        let mut wide = Cell { c, ..Cell::default() };
        wide.flags.insert(Flags::WIDE_CHAR);
        let mut spacer = Cell::default();
        spacer.flags.insert(Flags::WIDE_CHAR_SPACER);
        style(&mut wide);
        style(&mut spacer);
        [wide, spacer]
    }

    #[test]
    fn wide_characters_pack_as_one_character_each() {
        let mut cells = vec![Cell::default(); 93];
        for pair in 0..45 {
            let c = char::from_u32(0x4E00 + pair as u32 * 7).unwrap();
            let [wide, spacer] = wide_pair(c, |_| {});
            cells[pair * 2] = wide;
            cells[pair * 2 + 1] = spacer;
        }
        let packed = assert_round_trip(&cells, 90).expect("packed");
        // Three bytes per character and one run, not a run for every cell.
        assert!(packed.heap_size() < 160, "{}", packed.heap_size());

        // Styled pairs between ordinary text, with hyperlinks on both cells of some of them.
        let link = crate::term::cell::Hyperlink::new(Some("id"), "https://example.com".to_owned());
        let mut cells = text_row("ab", 70);
        let styles: [&dyn Fn(&mut Cell); 4] = [
            &|_| {},
            &|cell| cell.fg = Color::Named(NamedColor::Red),
            &|cell| cell.flags.insert(Flags::BOLD | Flags::UNDERLINE),
            &|cell| cell.set_hyperlink(Some(link.clone())),
        ];
        let mut index = 2;
        for pair in 0..20 {
            let [wide, spacer] = wide_pair('世', styles[pair % 4]);
            cells[index] = wide;
            cells[index + 1] = spacer;
            index += 2;
            cells[index].c = 'x';
            index += 1;
        }
        assert_round_trip(&cells, 70).expect("packed");
    }

    #[test]
    fn wide_characters_without_a_regular_spacer_are_kept_as_they_are() {
        // The spacer has another color, or only the wide character has a combining mark.
        let mut cells = text_row("a", 40);
        let [wide, mut spacer] = wide_pair('世', |_| {});
        cells[1] = wide;
        spacer.bg = Color::Indexed(3);
        cells[2] = spacer;
        let [mut wide, spacer] = wide_pair('界', |_| {});
        wide.push_zerowidth('\u{301}');
        cells[3] = wide;
        cells[4] = spacer;
        // A wide character in the last column of the explicit cells whose spacer is the tail.
        let [wide, spacer] = wide_pair('文', |_| {});
        cells[38] = wide;
        cells[39] = spacer;
        // A leading spacer and a lone wide character.
        cells[6].flags.insert(Flags::LEADING_WIDE_CHAR_SPACER);
        cells[8].c = '字';
        cells[8].flags.insert(Flags::WIDE_CHAR);
        assert_round_trip(&cells, 40).expect("packed");

        // The flag that marks pairs in the encoding is not one that cells have; such a row stays
        // as it is.
        let mut cells = text_row("abc", 40);
        cells[1].flags = Flags::from_bits_retain(1 << 15);
        assert!(pack(&cells, 3).is_none());
    }

    #[test]
    fn rows_with_a_colored_tail_and_no_wrap_survive() {
        let mut cells = vec![Cell::default(); 20];
        cells[3].c = 'x';
        for cell in &mut cells[8..] {
            cell.bg = Color::Indexed(4);
        }
        let packed = assert_round_trip(&cells, 4).expect("packed");
        // Cells from occupancy 4 on are not blank background cells with the tail's color.
        assert!(unpack_reset(&packed, &Cell::default()).is_none());
    }

    #[test]
    fn unpack_reset_matches_reset() {
        use crate::grid::Row;
        let mut rng = Rng(0x5eed);
        for _ in 0..500 {
            let columns = 2 + rng.below(30);
            let mut cells = vec![Cell::default(); columns];
            let occ = rng.below(columns + 1);
            for cell in &mut cells[..occ] {
                if rng.chance(70) {
                    cell.c = char::from(b'a' + rng.below(26) as u8);
                }
            }
            if rng.chance(30) {
                let color = Color::Indexed(rng.below(256) as u8);
                for cell in &mut cells[occ..] {
                    cell.bg = color;
                }
            }
            if rng.chance(20) {
                let index = rng.below(columns);
                cells[index].fg = Color::Indexed(1);
            }
            let Some(packed) = pack(&cells, occ) else { continue };
            let template = if rng.chance(50) {
                Cell::default()
            } else {
                Cell::from(Color::Indexed(rng.below(256) as u8))
            };
            if let Some(reset) = unpack_reset(&packed, &template) {
                let mut row = Row::from_vec(cells.clone(), occ);
                row.reset(&template);
                assert_eq!(&row[..], &reset[..]);
            }
        }
    }

    fn random_cell(rng: &mut Rng, links: &[crate::term::cell::Hyperlink]) -> Cell {
        let mut cell = Cell::default();
        if rng.chance(85) {
            cell.c = match rng.below(10) {
                0..=6 => char::from(b' ' + rng.below(95) as u8),
                7 => '世',
                8 => 'é',
                _ => '🙂',
            };
        }
        if rng.chance(15) {
            cell.fg = match rng.below(3) {
                0 => Color::Named(NAMED_COLORS[rng.below(NAMED_COLORS.len())]),
                1 => Color::Indexed(rng.below(256) as u8),
                _ => Color::Spec(Rgb { r: rng.below(256) as u8, g: 7, b: 9 }),
            };
        }
        if rng.chance(10) {
            cell.bg = Color::Indexed(rng.below(256) as u8);
        }
        if rng.chance(10) {
            cell.flags = Flags::from_bits_retain(rng.below(1 << 15) as u16);
        }
        if rng.chance(5) {
            cell.push_zerowidth('\u{300}');
        }
        if rng.chance(8) {
            cell.set_hyperlink(Some(links[rng.below(links.len())].clone()));
        }
        if rng.chance(3) {
            cell.set_underline_color(Some(Color::Indexed(rng.below(256) as u8)));
        }
        cell
    }

    /// `cargo test --release pack_speed -- --ignored --nocapture`
    #[test]
    #[ignore = "timing measurement"]
    fn pack_speed() {
        use std::time::Instant;
        let full = {
            let mut cells = text_row(&"the quick brown fox ".repeat(5)[..93], 93);
            cells[92].flags.insert(Flags::WRAPLINE);
            cells
        };
        let short = text_row("line 12345 the quick brown fox", 93);
        for (name, cells, occ) in [("full row", &full, 93), ("short row", &short, 30)] {
            let rounds = 200_000;
            let started = Instant::now();
            let mut bytes = 0;
            for _ in 0..rounds {
                let packed = pack(std::hint::black_box(cells), occ).unwrap();
                bytes += packed.heap_size();
                std::hint::black_box(&packed);
            }
            let pack_time = started.elapsed();
            let packed = pack(cells, occ).unwrap();
            let started = Instant::now();
            for _ in 0..rounds {
                let (cells, occ) = unpack(std::hint::black_box(&packed));
                std::hint::black_box((&cells, occ));
            }
            let unpack_time = started.elapsed();
            let started = Instant::now();
            for _ in 0..rounds {
                let cells = std::hint::black_box(cells).to_vec();
                std::hint::black_box(&cells);
            }
            let clone_time = started.elapsed();
            println!(
                "{name}: pack {:.0} ns, unpack {:.0} ns, plain clone {:.0} ns ({} bytes)",
                pack_time.as_nanos() as f64 / rounds as f64,
                unpack_time.as_nanos() as f64 / rounds as f64,
                clone_time.as_nanos() as f64 / rounds as f64,
                bytes / rounds,
            );
        }
    }

    /// `cargo test --release pack_sizes -- --ignored --nocapture`
    #[test]
    #[ignore = "measurement"]
    fn pack_sizes() {
        let raw = 93 * std::mem::size_of::<Cell>();
        let mut rows: Vec<(&str, Vec<Cell>)> = Vec::new();
        rows.push(("ascii text", text_row(&"the quick brown fox ".repeat(5)[..93], 93)));
        // 45 wide characters and their spacers.
        let mut cjk = vec![Cell::default(); 93];
        for pair in 0..45 {
            let [wide, spacer] =
                wide_pair(char::from_u32(0x4E00 + pair as u32 * 7).unwrap(), |_| {});
            cjk[pair * 2] = wide;
            cjk[pair * 2 + 1] = spacer;
        }
        rows.push(("cjk text", cjk));
        // Words in alternating colors, like colored command output.
        let mut colored = text_row(&"error: something failed ".repeat(4)[..93], 93);
        for (index, cell) in colored.iter_mut().enumerate() {
            if index / 6 % 2 == 0 {
                cell.fg = Color::Named(NamedColor::Red);
                cell.flags.insert(Flags::BOLD);
            }
        }
        rows.push(("colored words", colored));
        // A different truecolor foreground in every cell.
        let mut gradient = text_row(&"gradient ".repeat(11)[..93], 93);
        for (index, cell) in gradient.iter_mut().enumerate() {
            cell.fg = Color::Spec(Rgb { r: index as u8, g: 255 - index as u8, b: 7 });
        }
        rows.push(("truecolor per cell", gradient));
        for (name, cells) in &rows {
            match pack(cells, 93) {
                Some(packed) => println!(
                    "{name}: {} bytes ({:.1}x smaller than {raw})",
                    packed.heap_size(),
                    raw as f64 / packed.heap_size() as f64
                ),
                None => println!("{name}: not packed ({raw} bytes)"),
            }
        }
    }

    #[test]
    fn random_rows_round_trip() {
        let links: Vec<_> = (0..3)
            .map(|index| {
                crate::term::cell::Hyperlink::new(Some(format!("id{index}")), format!("https://x/{index}"))
            })
            .collect();
        let mut rng = Rng(0x1234_5678_9abc_def1);
        let mut packed_rows = 0;
        for _ in 0..4000 {
            let columns = 1 + rng.below(120);
            let mut cells = vec![Cell::default(); columns];
            // Mix of text-like prefixes, repeated tails and noise.
            let content = rng.below(columns + 1);
            let noisy = rng.chance(30);
            for cell in &mut cells[..content] {
                *cell = if noisy {
                    random_cell(&mut rng, &links)
                } else {
                    Cell { c: char::from(b'a' + rng.below(26) as u8), ..Cell::default() }
                };
            }
            if rng.chance(30) {
                let tail = random_cell(&mut rng, &links);
                for cell in &mut cells[content..] {
                    *cell = tail.clone();
                }
            }
            // Wide characters, mostly followed by the spacer that `Term::input` writes.
            for _ in 0..rng.below(4) * usize::from(columns > 3) {
                let index = rng.below(columns - 1);
                let mut wide = random_cell(&mut rng, &links);
                wide.flags.remove(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
                wide.flags.insert(Flags::WIDE_CHAR);
                wide.c = if rng.chance(90) { '世' } else { 'x' };
                let mut spacer = Cell { c: ' ', ..wide.clone() };
                spacer.flags = spacer_flags(wide.flags);
                match rng.below(10) {
                    0 => spacer.fg = Color::Indexed(1),
                    1 => spacer.c = 'y',
                    2 => spacer.extra = None,
                    _ => {},
                }
                cells[index] = wide;
                cells[index + 1] = spacer;
            }
            if rng.chance(20) {
                cells[columns - 1].flags.insert(Flags::WRAPLINE);
            }
            let occ = rng.below(columns + 2);
            if assert_round_trip(&cells, occ).is_some() {
                packed_rows += 1;
            }
        }
        assert!(packed_rows > 1000, "{packed_rows}");
    }
}
