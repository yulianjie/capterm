use std::cmp::max;
use std::fmt;
use std::mem;
use std::ops::{Deref, Index, IndexMut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{GridCell, Row};
use crate::index::Line;
use crate::term::cell::{Flags, ResetDiscriminant};

/// Maximum number of buffered lines outside of the grid for performance optimization.
const MAX_CACHE_SIZE: usize = 1_000;

/// Number of expanded rows that share one lazily allocated page of the expansion cache.
const PAGE: usize = 32;

/// A row of the ring buffer, either expanded into cells or stored compactly.
///
/// Only rows far in the scrollback are ever stored compactly, see [`Storage::compact`].
#[derive(Clone, Debug)]
enum Slot<T: GridCell> {
    Hot(Row<T>),
    Cold { id: u64, packed: T::Packed },
}

impl<T: GridCell> Slot<T> {
    #[inline]
    fn id(&self) -> u64 {
        match self {
            Slot::Hot(row) => row.id,
            Slot::Cold { id, .. } => *id,
        }
    }

    fn into_row(self) -> Row<T> {
        match self {
            Slot::Hot(row) => row,
            Slot::Cold { id, packed } => unpack_row(id, &packed),
        }
    }

    /// Unpack without storing the result anywhere.
    fn to_row(&self) -> RowRef<'_, T> {
        match self {
            Slot::Hot(row) => RowRef::Borrowed(row),
            Slot::Cold { id, packed } => RowRef::Owned(unpack_row(*id, packed)),
        }
    }
}

fn unpack_row<T: GridCell>(id: u64, packed: &T::Packed) -> Row<T> {
    let (cells, occ) = T::unpack(packed);
    Row::from_parts(cells, occ, id)
}

/// A row that is either borrowed from the storage or unpacked into a temporary.
pub enum RowRef<'a, T> {
    Borrowed(&'a Row<T>),
    Owned(Row<T>),
}

impl<T> Deref for RowRef<'_, T> {
    type Target = Row<T>;

    #[inline]
    fn deref(&self) -> &Row<T> {
        match self {
            RowRef::Borrowed(row) => row,
            RowRef::Owned(row) => row,
        }
    }
}

type Page<T> = [OnceLock<Row<T>>; PAGE];

fn new_page<T>() -> Box<Page<T>> {
    Box::new(std::array::from_fn(|_| OnceLock::new()))
}

/// Rows unpacked by shared (`&self`) accesses.
///
/// `Index::index` has to return a reference to a `Row`, so reading a compact row unpacks it into
/// this cache, which lives as long as the storage borrow. The cache never evicts on its own:
/// entries are only dropped through `&mut self` methods, which proves that no reference into them
/// is alive, so the code is entirely safe. Memory is bounded by calling
/// [`Storage::release_expanded`] regularly, or by using [`Storage::row_ref`], which does not cache.
///
/// Invariant: an entry exists only for a slot that currently is `Slot::Cold`, and holds exactly
/// the expansion of that slot. Every `&mut self` method that replaces, moves or removes a cold
/// slot clears the entry first.
struct Expanded<T> {
    pages: Vec<OnceLock<Box<Page<T>>>>,
    live: AtomicUsize,
}

impl<T> Expanded<T> {
    fn new() -> Self {
        Self { pages: Vec::new(), live: AtomicUsize::new(0) }
    }

    #[inline]
    fn live(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    /// Make sure there is a page for each of `slots` slots.
    fn cover(&mut self, slots: usize) {
        let pages = slots.div_ceil(PAGE);
        if pages < self.pages.len() {
            self.clear_all();
        }
        self.pages.resize_with(pages, OnceLock::new);
    }

    fn get_or_expand(&self, slot: usize, expand: impl FnOnce() -> Row<T>) -> &Row<T> {
        debug_assert!(slot / PAGE < self.pages.len());
        let page = self.pages[slot / PAGE].get_or_init(new_page);
        page[slot % PAGE].get_or_init(|| {
            self.live.fetch_add(1, Ordering::Relaxed);
            expand()
        })
    }

    fn clear_slot(&mut self, slot: usize) {
        if *self.live.get_mut() == 0 {
            return;
        }
        let page = self.pages.get_mut(slot / PAGE).and_then(OnceLock::get_mut);
        if page.is_some_and(|page| page[slot % PAGE].take().is_some()) {
            *self.live.get_mut() -= 1;
        }
    }

    fn clear_all(&mut self) {
        if *self.live.get_mut() != 0 {
            for page in &mut self.pages {
                page.take();
            }
            *self.live.get_mut() = 0;
        }
    }
}

impl<T> fmt::Debug for Expanded<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Expanded").field("live", &self.live()).finish_non_exhaustive()
    }
}

/// Memory statistics of the scrollback history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryStats {
    /// History rows stored as plain cells.
    pub hot_rows: usize,
    /// History rows stored compactly.
    pub packed_rows: usize,
    /// Heap bytes of the compact rows, without their slots.
    pub packed_bytes: usize,
    /// Compact rows currently unpacked by shared accesses.
    pub expanded_rows: usize,
    /// Bytes of the table with a slot for every row, active or spare.
    pub slot_bytes: usize,
}

/// A ring buffer for optimizing indexing and rotation.
///
/// The [`Storage::rotate`] and [`Storage::rotate_down`] functions are fast modular additions on
/// the internal [`zero`] field. As compared with [`slice::rotate_left`] which must rearrange items
/// in memory.
///
/// As a consequence, both [`Index`] and [`IndexMut`] are reimplemented for this type to account
/// for the zeroth element not always being at the start of the allocation.
///
/// Because certain [`Vec`] operations are no longer valid on this type, no [`Deref`]
/// implementation is provided. Anything from [`Vec`] that should be exposed must be done so
/// manually.
///
/// [`slice::rotate_left`]: https://doc.rust-lang.org/std/primitive.slice.html#method.rotate_left
/// [`Deref`]: std::ops::Deref
/// [`zero`]: #structfield.zero
#[derive(Debug)]
pub struct Storage<T: GridCell> {
    inner: Vec<Slot<T>>,

    /// Starting point for the storage of rows.
    ///
    /// This value represents the starting line offset within the ring buffer. The value of this
    /// offset may be larger than the `len` itself, and will wrap around to the start to form the
    /// ring buffer. It represents the bottommost line of the terminal.
    zero: usize,

    /// Number of visible lines.
    visible_lines: usize,

    /// Total number of lines currently active in the terminal (scrollback + visible)
    ///
    /// Shrinking this length allows reducing the number of lines in the scrollback buffer without
    /// having to truncate the raw `inner` buffer.
    /// As long as `len` is bigger than `inner`, it is also possible to grow the scrollback buffer
    /// without any additional insertions.
    len: usize,

    /// Identity of the next row this storage creates.
    next_id: u64,

    /// Rows unpacked by shared accesses.
    expanded: Expanded<T>,
}

impl<T: GridCell + Clone> Clone for Storage<T> {
    fn clone(&self) -> Self {
        let mut expanded = Expanded::new();
        expanded.cover(self.inner.len());
        Storage {
            inner: self.inner.clone(),
            zero: self.zero,
            visible_lines: self.visible_lines,
            len: self.len,
            next_id: self.next_id,
            expanded,
        }
    }
}

impl<T: GridCell + PartialEq> PartialEq for Storage<T> {
    fn eq(&self, other: &Self) -> bool {
        // Both storage buffers need to be truncated and zeroed.
        assert_eq!(self.zero, 0);
        assert_eq!(other.zero, 0);

        self.len == other.len
            && self.inner.len() == other.inner.len()
            && self.inner.iter().zip(&other.inner).all(|(a, b)| *a.to_row() == *b.to_row())
    }
}

impl<T: GridCell> Storage<T> {
    /// Create the storage for a grid of `visible_lines` rows.
    ///
    /// Row identities of this storage start at `id_base`.
    #[inline]
    pub fn with_capacity(visible_lines: usize, columns: usize, id_base: u64) -> Storage<T>
    where
        T: Default,
    {
        // Initialize visible lines; the scrollback buffer is initialized dynamically.
        let mut inner = Vec::with_capacity(visible_lines);
        for id in id_base..id_base + visible_lines as u64 {
            inner.push(Slot::Hot(Row::with_id(columns, id)));
        }

        let mut expanded = Expanded::new();
        expanded.cover(inner.len());
        Storage {
            inner,
            zero: 0,
            visible_lines,
            len: visible_lines,
            next_id: id_base + visible_lines as u64,
            expanded,
        }
    }

    /// Identity for a row created by the owner of this storage.
    #[inline]
    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Increase the number of lines in the buffer.
    #[inline]
    pub fn grow_visible_lines(&mut self, next: usize)
    where
        T: Default,
    {
        // Number of lines the buffer needs to grow.
        let additional_lines = next - self.visible_lines;

        let columns = self[Line(0)].len();
        self.initialize(additional_lines, columns);

        // Update visible lines.
        self.visible_lines = next;
    }

    /// Decrease the number of lines in the buffer.
    #[inline]
    pub fn shrink_visible_lines(&mut self, next: usize) {
        // Shrink the size without removing any lines.
        let shrinkage = self.visible_lines - next;
        self.shrink_lines(shrinkage);

        // Update visible lines.
        self.visible_lines = next;
    }

    /// Shrink the number of lines in the buffer.
    #[inline]
    pub fn shrink_lines(&mut self, shrinkage: usize) {
        self.len -= shrinkage;

        // Free memory.
        if self.inner.len() > self.len + MAX_CACHE_SIZE {
            self.truncate();
        }
    }

    /// Truncate the invisible elements from the raw buffer.
    #[inline]
    pub fn truncate(&mut self) {
        self.rezero();

        self.inner.truncate(self.len);
        self.inner.shrink_to_fit();
        // Entries of removed slots must not survive to meet the slots that get these indices next.
        self.expanded.clear_all();
        self.expanded.cover(self.inner.len());
    }

    /// Dynamically grow the storage buffer at runtime.
    #[inline]
    pub fn initialize(&mut self, additional_rows: usize, columns: usize)
    where
        T: Default,
    {
        if self.len + additional_rows > self.inner.len() {
            self.rezero();

            let realloc_size = self.inner.len() + max(additional_rows, MAX_CACHE_SIZE);
            self.inner.reserve_exact(realloc_size - self.inner.len());
            while self.inner.len() < realloc_size {
                // Pristine spare rows do not need any memory besides their slot.
                let id = self.alloc_id();
                self.inner.push(match T::pack_blank(columns) {
                    Some(packed) => Slot::Cold { id, packed },
                    None => Slot::Hot(Row::with_id(columns, id)),
                });
            }
            self.expanded.cover(self.inner.len());
        }

        self.len += additional_rows;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Swap two rows.
    pub fn swap(&mut self, a: Line, b: Line) {
        let a = self.compute_index(a);
        let b = self.compute_index(b);

        self.inner.swap(a, b);

        // The expansion cache is keyed by slot, a cold row may just have moved.
        self.expanded.clear_slot(a);
        self.expanded.clear_slot(b);
    }

    /// Rotate the grid, moving all lines up/down in history.
    #[inline]
    pub fn rotate(&mut self, count: isize) {
        debug_assert!(count.unsigned_abs() <= self.inner.len());

        let len = self.inner.len();
        self.zero = (self.zero as isize + count + len as isize) as usize % len;
    }

    /// Rotate all existing lines down in history.
    ///
    /// This is a faster, specialized version of [`rotate_left`].
    ///
    /// [`rotate_left`]: https://doc.rust-lang.org/std/vec/struct.Vec.html#method.rotate_left
    #[inline]
    pub fn rotate_down(&mut self, count: usize) {
        self.zero = (self.zero + count) % self.inner.len();
    }

    /// Update the raw storage buffer.
    #[inline]
    pub fn replace_inner(&mut self, vec: Vec<Row<T>>) {
        self.len = vec.len();
        self.inner = vec.into_iter().map(Slot::Hot).collect();
        self.zero = 0;
        self.expanded.clear_all();
        self.expanded.cover(self.inner.len());
    }

    /// Remove all rows from storage.
    #[inline]
    pub fn take_all(&mut self) -> Vec<Row<T>> {
        self.truncate();

        let rows = mem::take(&mut self.inner).into_iter().map(Slot::into_row).collect();
        self.len = 0;
        self.expanded.cover(0);

        rows
    }

    /// Identity of the row at `line`, without unpacking it.
    #[inline]
    pub fn row_id(&self, line: Line) -> u64 {
        self.inner[self.compute_index(line)].id()
    }

    /// Whether the last cell of the row at `line` is flagged as wrapping, without unpacking it.
    #[inline]
    pub fn row_wraps(&self, line: Line) -> bool {
        match &self.inner[self.compute_index(line)] {
            Slot::Hot(row) => row.last().is_some_and(|cell| cell.flags().contains(Flags::WRAPLINE)),
            Slot::Cold { packed, .. } => T::packed_wraps(packed),
        }
    }

    /// The row at `line`; compact rows are unpacked into a temporary instead of the cache.
    #[inline]
    pub fn row_ref(&self, line: Line) -> RowRef<'_, T> {
        self.inner[self.compute_index(line)].to_row()
    }

    /// Reset a row, without unpacking compact rows when that is not necessary.
    #[inline]
    pub fn reset_line<D>(&mut self, line: Line, template: &T)
    where
        T: ResetDiscriminant<D> + Default,
        D: PartialEq,
    {
        let index = self.compute_index(line);
        if let Slot::Cold { id, packed } = &self.inner[index] {
            if let Some(cells) = T::unpack_reset(packed, template) {
                let row = Row::from_parts(cells, 0, *id);
                self.inner[index] = Slot::Hot(row);
                self.expanded.clear_slot(index);
                return;
            }
        }
        self.hot_row_mut(index).reset(template);
    }

    /// Pack history rows except the newest `keep_hot` ones, at most `max_rows` of them. Returns
    /// the number of rows that were packed.
    pub fn compact(&mut self, keep_hot: usize, max_rows: usize) -> usize {
        let first = self.visible_lines.saturating_add(keep_hot);
        let mut packed_rows = 0;
        for position in first..self.len {
            if packed_rows >= max_rows {
                break;
            }
            let index = self.index_of_position(position);
            let Slot::Hot(row) = &self.inner[index] else {
                continue;
            };
            if let Some(packed) = T::pack(&row.inner, row.occ) {
                self.inner[index] = Slot::Cold { id: row.id, packed };
                packed_rows += 1;
            }
        }
        packed_rows
    }

    /// Drop the unpacked copies of compact rows made by shared accesses.
    #[inline]
    pub fn release_expanded(&mut self) {
        self.expanded.clear_all();
    }

    /// Release the capacity rows keep beyond their cells.
    pub fn trim(&mut self) {
        for slot in &mut self.inner {
            if let Slot::Hot(row) = slot {
                row.inner.shrink_to_fit();
            }
        }
    }

    /// Memory statistics of the rows above the visible area.
    pub fn history_stats(&self) -> HistoryStats {
        let mut stats = HistoryStats {
            expanded_rows: self.expanded.live(),
            slot_bytes: self.inner.capacity() * mem::size_of::<Slot<T>>(),
            ..Default::default()
        };
        for position in self.visible_lines..self.len {
            match &self.inner[self.index_of_position(position)] {
                Slot::Hot(_) => stats.hot_rows += 1,
                Slot::Cold { packed, .. } => {
                    stats.packed_rows += 1;
                    stats.packed_bytes += T::packed_heap_size(packed);
                },
            }
        }
        stats
    }

    /// Compute actual index in underlying storage given the requested index.
    #[inline]
    fn compute_index(&self, requested: Line) -> usize {
        debug_assert!(requested.0 < self.visible_lines as i32);

        let positive = -(requested - self.visible_lines).0 as usize - 1;

        debug_assert!(positive < self.len);

        self.index_of_position(positive)
    }

    /// Slot of the row `position` rows above the bottommost line of the terminal.
    #[inline]
    fn index_of_position(&self, position: usize) -> usize {
        let zeroed = self.zero + position;

        // Use if/else instead of remainder here to improve performance.
        //
        // Requires `zeroed` to be smaller than `self.inner.len() * 2`,
        // but both `self.zero` and `requested` are always smaller than `self.inner.len()`.
        if zeroed >= self.inner.len() { zeroed - self.inner.len() } else { zeroed }
    }

    /// Rotate the ringbuffer to reset `self.zero` back to index `0`.
    #[inline]
    fn rezero(&mut self) {
        if self.zero == 0 {
            return;
        }

        self.inner.rotate_left(self.zero);
        self.zero = 0;
        self.expanded.clear_all();
    }

    /// The row in `index`, unpacked in place if necessary.
    #[inline]
    fn hot_row_mut(&mut self, index: usize) -> &mut Row<T> {
        match &mut self.inner[index] {
            Slot::Hot(row) => row,
            slot @ Slot::Cold { .. } => Self::unpack_slot(slot, &mut self.expanded, index),
        }
    }

    /// Replace a compact row by its cells.
    #[cold]
    #[inline(never)]
    fn unpack_slot<'a>(
        slot: &'a mut Slot<T>,
        expanded: &mut Expanded<T>,
        index: usize,
    ) -> &'a mut Row<T> {
        if let Slot::Cold { id, packed } = slot {
            *slot = Slot::Hot(unpack_row(*id, packed));
            expanded.clear_slot(index);
        }

        match slot {
            Slot::Hot(row) => row,
            // Replaced above.
            Slot::Cold { .. } => unreachable!("cold row after unpacking it"),
        }
    }

    #[cold]
    #[inline(never)]
    fn expand(&self, index: usize) -> &Row<T> {
        match &self.inner[index] {
            Slot::Hot(row) => row,
            Slot::Cold { id, packed } => {
                self.expanded.get_or_expand(index, || unpack_row(*id, packed))
            },
        }
    }
}

impl<T: GridCell> Index<Line> for Storage<T> {
    type Output = Row<T>;

    #[inline]
    fn index(&self, index: Line) -> &Self::Output {
        let index = self.compute_index(index);
        match &self.inner[index] {
            Slot::Hot(row) => row,
            Slot::Cold { .. } => self.expand(index),
        }
    }
}

impl<T: GridCell> IndexMut<Line> for Storage<T> {
    #[inline]
    fn index_mut(&mut self, index: Line) -> &mut Self::Output {
        let index = self.compute_index(index);
        self.hot_row_mut(index)
    }
}

#[cfg(test)]
mod tests {
    use crate::grid::GridCell;
    use crate::grid::row::Row;
    use crate::grid::storage::{MAX_CACHE_SIZE, Slot, Storage};
    use crate::index::{Column, Line};
    use crate::term::cell::Flags;

    impl GridCell for char {
        type Packed = ();

        fn is_empty(&self) -> bool {
            *self == ' ' || *self == '\t'
        }

        fn reset(&mut self, template: &Self) {
            *self = *template;
        }

        fn flags(&self) -> &Flags {
            unimplemented!();
        }

        fn flags_mut(&mut self) -> &mut Flags {
            unimplemented!();
        }
    }

    impl Storage<char> {
        fn from_rows(rows: Vec<Row<char>>, zero: usize, visible_lines: usize, len: usize) -> Self {
            let mut storage = Storage::with_capacity(0, 1, 0);
            storage.inner = rows.into_iter().map(Slot::Hot).collect();
            storage.zero = zero;
            storage.visible_lines = visible_lines;
            storage.len = len;
            storage.expanded.cover(storage.inner.len());
            storage
        }

        fn rows(&self) -> Vec<Row<char>> {
            self.inner.iter().map(|slot| slot.to_row().clone()).collect()
        }
    }

    #[test]
    fn with_capacity() {
        let storage = Storage::<char>::with_capacity(3, 1, 0);

        assert_eq!(storage.inner.len(), 3);
        assert_eq!(storage.len, 3);
        assert_eq!(storage.zero, 0);
        assert_eq!(storage.visible_lines, 3);
    }

    #[test]
    fn indexing() {
        let mut storage = Storage::<char>::with_capacity(3, 1, 0);

        storage[Line(0)] = filled_row('0');
        storage[Line(1)] = filled_row('1');
        storage[Line(2)] = filled_row('2');

        storage.zero += 1;

        assert_eq!(storage[Line(0)], filled_row('2'));
        assert_eq!(storage[Line(1)], filled_row('0'));
        assert_eq!(storage[Line(2)], filled_row('1'));
    }

    #[test]
    #[should_panic]
    #[cfg(debug_assertions)]
    fn indexing_above_inner_len() {
        let storage = Storage::<char>::with_capacity(1, 1, 0);
        let _ = &storage[Line(-1)];
    }

    #[test]
    fn rotate() {
        let mut storage = Storage::<char>::with_capacity(3, 1, 0);
        storage.rotate(2);
        assert_eq!(storage.zero, 2);
        storage.shrink_lines(2);
        assert_eq!(storage.len, 1);
        assert_eq!(storage.inner.len(), 3);
        assert_eq!(storage.zero, 2);
    }

    /// Grow the buffer one line at the end of the buffer.
    ///
    /// Before:
    ///   0: 0 <- Zero
    ///   1: 1
    ///   2: -
    /// After:
    ///   0: 0 <- Zero
    ///   1: 1
    ///   2: -
    ///   3: \0
    ///   ...
    ///   MAX_CACHE_SIZE: \0
    #[test]
    fn grow_after_zero() {
        // Setup storage area.
        let mut storage =
            Storage::from_rows(vec![filled_row('0'), filled_row('1'), filled_row('-')], 0, 3, 3);

        // Grow buffer.
        storage.grow_visible_lines(4);

        // Make sure the result is correct.
        let mut expected_rows = vec![filled_row('0'), filled_row('1'), filled_row('-')];
        expected_rows.append(&mut vec![filled_row('\0'); MAX_CACHE_SIZE]);
        let expected = Storage::from_rows(expected_rows, 0, 4, 4);

        assert_eq!(storage.visible_lines, expected.visible_lines);
        assert_eq!(storage.rows(), expected.rows());
        assert_eq!(storage.zero, expected.zero);
        assert_eq!(storage.len, expected.len);
    }

    /// Grow the buffer one line at the start of the buffer.
    ///
    /// Before:
    ///   0: -
    ///   1: 0 <- Zero
    ///   2: 1
    /// After:
    ///   0: 0 <- Zero
    ///   1: 1
    ///   2: -
    ///   3: \0
    ///   ...
    ///   MAX_CACHE_SIZE: \0
    #[test]
    fn grow_before_zero() {
        // Setup storage area.
        let mut storage =
            Storage::from_rows(vec![filled_row('-'), filled_row('0'), filled_row('1')], 1, 3, 3);

        // Grow buffer.
        storage.grow_visible_lines(4);

        // Make sure the result is correct.
        let mut expected_rows = vec![filled_row('0'), filled_row('1'), filled_row('-')];
        expected_rows.append(&mut vec![filled_row('\0'); MAX_CACHE_SIZE]);
        let expected = Storage::from_rows(expected_rows, 0, 4, 4);

        assert_eq!(storage.visible_lines, expected.visible_lines);
        assert_eq!(storage.rows(), expected.rows());
        assert_eq!(storage.zero, expected.zero);
        assert_eq!(storage.len, expected.len);
    }

    /// Shrink the buffer one line at the start of the buffer.
    ///
    /// Before:
    ///   0: 2
    ///   1: 0 <- Zero
    ///   2: 1
    /// After:
    ///   0: 2 <- Hidden
    ///   0: 0 <- Zero
    ///   1: 1
    #[test]
    fn shrink_before_zero() {
        // Setup storage area.
        let mut storage =
            Storage::from_rows(vec![filled_row('2'), filled_row('0'), filled_row('1')], 1, 3, 3);

        // Shrink buffer.
        storage.shrink_visible_lines(2);

        // Make sure the result is correct.
        let expected =
            Storage::from_rows(vec![filled_row('2'), filled_row('0'), filled_row('1')], 1, 2, 2);
        assert_eq!(storage.visible_lines, expected.visible_lines);
        assert_eq!(storage.rows(), expected.rows());
        assert_eq!(storage.zero, expected.zero);
        assert_eq!(storage.len, expected.len);
    }

    /// Shrink the buffer one line at the end of the buffer.
    ///
    /// Before:
    ///   0: 0 <- Zero
    ///   1: 1
    ///   2: 2
    /// After:
    ///   0: 0 <- Zero
    ///   1: 1
    ///   2: 2 <- Hidden
    #[test]
    fn shrink_after_zero() {
        // Setup storage area.
        let mut storage =
            Storage::from_rows(vec![filled_row('0'), filled_row('1'), filled_row('2')], 0, 3, 3);

        // Shrink buffer.
        storage.shrink_visible_lines(2);

        // Make sure the result is correct.
        let expected =
            Storage::from_rows(vec![filled_row('0'), filled_row('1'), filled_row('2')], 0, 2, 2);
        assert_eq!(storage.visible_lines, expected.visible_lines);
        assert_eq!(storage.rows(), expected.rows());
        assert_eq!(storage.zero, expected.zero);
        assert_eq!(storage.len, expected.len);
    }

    /// Shrink the buffer at the start and end of the buffer.
    ///
    /// Before:
    ///   0: 4
    ///   1: 5
    ///   2: 0 <- Zero
    ///   3: 1
    ///   4: 2
    ///   5: 3
    /// After:
    ///   0: 4 <- Hidden
    ///   1: 5 <- Hidden
    ///   2: 0 <- Zero
    ///   3: 1
    ///   4: 2 <- Hidden
    ///   5: 3 <- Hidden
    #[test]
    fn shrink_before_and_after_zero() {
        let rows = || {
            vec![
                filled_row('4'),
                filled_row('5'),
                filled_row('0'),
                filled_row('1'),
                filled_row('2'),
                filled_row('3'),
            ]
        };
        // Setup storage area.
        let mut storage = Storage::from_rows(rows(), 2, 6, 6);

        // Shrink buffer.
        storage.shrink_visible_lines(2);

        // Make sure the result is correct.
        let expected = Storage::from_rows(rows(), 2, 2, 2);
        assert_eq!(storage.visible_lines, expected.visible_lines);
        assert_eq!(storage.rows(), expected.rows());
        assert_eq!(storage.zero, expected.zero);
        assert_eq!(storage.len, expected.len);
    }

    /// Check that when truncating all hidden lines are removed from the raw buffer.
    ///
    /// Before:
    ///   0: 4 <- Hidden
    ///   1: 5 <- Hidden
    ///   2: 0 <- Zero
    ///   3: 1
    ///   4: 2 <- Hidden
    ///   5: 3 <- Hidden
    /// After:
    ///   0: 0 <- Zero
    ///   1: 1
    #[test]
    fn truncate_invisible_lines() {
        // Setup storage area.
        let mut storage = Storage::from_rows(
            vec![
                filled_row('4'),
                filled_row('5'),
                filled_row('0'),
                filled_row('1'),
                filled_row('2'),
                filled_row('3'),
            ],
            2,
            1,
            2,
        );

        // Truncate buffer.
        storage.truncate();

        // Make sure the result is correct.
        let expected = Storage::from_rows(vec![filled_row('0'), filled_row('1')], 0, 1, 2);
        assert_eq!(storage.visible_lines, expected.visible_lines);
        assert_eq!(storage.rows(), expected.rows());
        assert_eq!(storage.zero, expected.zero);
        assert_eq!(storage.len, expected.len);
    }

    /// Truncate buffer only at the beginning.
    ///
    /// Before:
    ///   0: 1
    ///   1: 2 <- Hidden
    ///   2: 0 <- Zero
    /// After:
    ///   0: 1
    ///   0: 0 <- Zero
    #[test]
    fn truncate_invisible_lines_beginning() {
        // Setup storage area.
        let mut storage =
            Storage::from_rows(vec![filled_row('1'), filled_row('2'), filled_row('0')], 2, 1, 2);

        // Truncate buffer.
        storage.truncate();

        // Make sure the result is correct.
        let expected = Storage::from_rows(vec![filled_row('0'), filled_row('1')], 0, 1, 2);
        assert_eq!(storage.visible_lines, expected.visible_lines);
        assert_eq!(storage.rows(), expected.rows());
        assert_eq!(storage.zero, expected.zero);
        assert_eq!(storage.len, expected.len);
    }

    /// First shrink the buffer and then grow it again.
    ///
    /// Before:
    ///   0: 4
    ///   1: 5
    ///   2: 0 <- Zero
    ///   3: 1
    ///   4: 2
    ///   5: 3
    /// After Shrinking:
    ///   0: 4 <- Hidden
    ///   1: 5 <- Hidden
    ///   2: 0 <- Zero
    ///   3: 1
    ///   4: 2
    ///   5: 3 <- Hidden
    /// After Growing:
    ///   0: 4
    ///   1: 5
    ///   2: -
    ///   3: 0 <- Zero
    ///   4: 1
    ///   5: 2
    ///   6: 3
    #[test]
    fn shrink_then_grow() {
        let rows = || {
            vec![
                filled_row('4'),
                filled_row('5'),
                filled_row('0'),
                filled_row('1'),
                filled_row('2'),
                filled_row('3'),
            ]
        };
        // Setup storage area.
        let mut storage = Storage::from_rows(rows(), 2, 0, 6);

        // Shrink buffer.
        storage.shrink_lines(3);

        // Make sure the result after shrinking is correct.
        let shrinking_expected = Storage::from_rows(rows(), 2, 0, 3);
        assert_eq!(storage.rows(), shrinking_expected.rows());
        assert_eq!(storage.zero, shrinking_expected.zero);
        assert_eq!(storage.len, shrinking_expected.len);

        // Grow buffer.
        storage.initialize(1, 1);

        // Make sure the previously freed elements are reused.
        let growing_expected = Storage::from_rows(rows(), 2, 0, 4);

        assert_eq!(storage.rows(), growing_expected.rows());
        assert_eq!(storage.zero, growing_expected.zero);
        assert_eq!(storage.len, growing_expected.len);
    }

    #[test]
    fn initialize() {
        // Setup storage area.
        let mut storage = Storage::from_rows(
            vec![
                filled_row('4'),
                filled_row('5'),
                filled_row('0'),
                filled_row('1'),
                filled_row('2'),
                filled_row('3'),
            ],
            2,
            0,
            6,
        );

        // Initialize additional lines.
        let init_size = 3;
        storage.initialize(init_size, 1);

        // Generate expected grid.
        let mut expected_inner = vec![
            filled_row('0'),
            filled_row('1'),
            filled_row('2'),
            filled_row('3'),
            filled_row('4'),
            filled_row('5'),
        ];
        let expected_init_size = std::cmp::max(init_size, MAX_CACHE_SIZE);
        expected_inner.append(&mut vec![filled_row('\0'); expected_init_size]);
        let expected_storage = Storage::from_rows(expected_inner, 0, 0, 9);

        assert_eq!(storage.len, expected_storage.len);
        assert_eq!(storage.zero, expected_storage.zero);
        assert_eq!(storage.rows(), expected_storage.rows());
    }

    #[test]
    fn rotate_wrap_zero() {
        let mut storage =
            Storage::from_rows(vec![filled_row('-'), filled_row('-'), filled_row('-')], 2, 0, 3);

        storage.rotate(2);

        assert!(storage.zero < storage.inner.len());
    }

    fn filled_row(content: char) -> Row<char> {
        let mut row = Row::new(1);
        row[Column(0)] = content;
        row
    }
}
