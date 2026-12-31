//! On-disk row layout. Assumes 64-bit PostgreSQL (MAXALIGN = 8, `d` alignment = 8 bytes).
//!
//! All numbers describe a typical row: every column is stored, and every variable-length value is
//! short, so it needs no alignment and ends at any offset with the same chance. The page rounds
//! each row up to 8 bytes, and that rounding counts as padding too.

use std::ops::Range;

/// The 64-bit PostgreSQL MAXALIGN: tuple headers, data starts, and footprints all round to
/// 8-byte boundaries.
pub const MAXALIGN: u64 = 8;
const TUPLE_HEADER: u64 = 23;
const PAGE_SIZE: u64 = 8192;
const PAGE_HEADER: u64 = 24;
const LINE_POINTER: u64 = 4;

/// pg_type.typalign storage alignment class — the boundary a value's first byte must sit on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    /// `c`: byte-aligned — never causes padding.
    Char,
    /// `s`: 2-byte.
    Short,
    /// `i`: 4-byte.
    Int,
    /// `d`: 8-byte (= MAXALIGN on 64-bit).
    Double,
}

impl Align {
    /// The alignment boundary in bytes: 1, 2, 4, or 8.
    pub fn bytes(self) -> u64 {
        match self {
            Self::Char => 1,
            Self::Short => 2,
            Self::Int => 4,
            Self::Double => 8,
        }
    }
}

/// A column's storage class — the only fact about a column the layout math consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnKind {
    /// Fixed-width type: always `len` bytes on disk.
    #[non_exhaustive]
    Fixed {
        /// pg_type.typlen, bytes.
        len: u64,
        /// Storage alignment.
        align: Align,
    },
    /// Variable-length type; its size is unknowable from DDL.
    #[non_exhaustive]
    Varlena {
        /// Alignment of the long form; the short form never aligns.
        align: Align,
        /// Bytes that nearly every value takes, with its header: `char(n)` fills up to n
        /// characters. None when a value can have any length.
        usual_len: Option<u64>,
    },
}

impl ColumnKind {
    /// True for [`ColumnKind::Fixed`] — a table of only fixed columns is what earns [`Tier::Exact`].
    pub fn is_fixed(&self) -> bool {
        matches!(self, Self::Fixed { .. })
    }

    /// The declared alignment for either form (for a varlena it governs the long form only).
    pub fn align(&self) -> Align {
        match self {
            Self::Fixed { align, .. } | Self::Varlena { align, .. } => *align,
        }
    }

    /// The size of a fixed-width value, zero for the others.
    pub(crate) fn fixed_len(&self) -> u64 {
        match self {
            Self::Fixed { len, .. } => *len,
            Self::Varlena { .. } => 0,
        }
    }

    /// A fixed width that keeps every offset aligned as it was, so [`better_order`] can move the
    /// column. `timetz` (12 bytes, 8-aligned) and `macaddr` (6 bytes, 4-aligned) shift what follows.
    fn keeps_alignment(&self, align: Align) -> bool {
        self.is_fixed() && self.align() == align && self.fixed_len().is_multiple_of(align.bytes())
    }
}

/// Bytes to insert so `offset` lands on a multiple of `align`; 0 when it already does.
pub fn pad(offset: u64, align: u64) -> u64 {
    (align - offset % align) % align
}

/// `n` rounded up to the next 8-byte boundary.
pub fn maxalign(n: u64) -> u64 {
    n + pad(n, MAXALIGN)
}

/// Rows in the sample that [`Walk`] adds up: one per offset a variable-length value can end at.
/// Counting eight rows keeps all averages whole numbers.
pub const SAMPLE_ROWS: u64 = 8;

/// How many of the [`SAMPLE_ROWS`] are at each offset modulo 8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offsets([u64; MAXALIGN as usize]);

impl Offsets {
    /// The start of a row.
    pub const ROW_START: Self = Self([SAMPLE_ROWS, 0, 0, 0, 0, 0, 0, 0]);
    /// Behind columns of unknown size.
    pub const ANYWHERE: Self = Self([1; MAXALIGN as usize]);

    /// Moves past one column and returns the padding in front of it, summed over the sample.
    fn pass(&mut self, kind: ColumnKind) -> u64 {
        let (len, align) = match kind {
            ColumnKind::Fixed { len, align } => (len, align),
            ColumnKind::Varlena {
                usual_len: Some(len), ..
            } => (len, Align::Char),
            ColumnKind::Varlena { usual_len: None, .. } => {
                *self = Self::ANYWHERE;
                return 0;
            }
        };
        let mut padding = 0;
        let mut after = [0; MAXALIGN as usize];
        for (offset, rows) in (0..).zip(self.0) {
            let gap = pad(offset, align.bytes());
            padding += rows * gap;
            after[((offset + gap + len) % MAXALIGN) as usize] += rows;
        }
        *self = Self(after);
        padding
    }
}

/// The padding of one column order, summed over [`SAMPLE_ROWS`] typical rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walk {
    /// Padding in front of each column, and at the end up to a multiple of 8.
    pub gaps: Vec<u64>,
    /// All of it.
    pub padding: u64,
    /// Where the last column ends.
    pub end: Offsets,
}

/// Place `kinds` one behind the other from `start`.
pub fn walk(kinds: impl IntoIterator<Item = ColumnKind>, start: Offsets) -> Walk {
    let mut end = start;
    let mut gaps: Vec<u64> = kinds.into_iter().map(|kind| end.pass(kind)).collect();
    gaps.push(
        (0..)
            .zip(end.0)
            .map(|(offset, rows)| rows * pad(offset, MAXALIGN))
            .sum(),
    );
    Walk {
        padding: gaps.iter().sum(),
        gaps,
        end,
    }
}

/// Where the columns to order stand in the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// They start the row.
    NewTable,
    /// They follow the columns of an existing table, which end at these offsets.
    Appended(Offsets),
}

/// A better column order; see [`better_order`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reorder {
    /// The new order, as positions in the written one.
    pub order: Vec<usize>,
    /// The edit that turns the written order into the new one.
    pub moves: Vec<Move>,
    /// Bytes saved, summed over [`SAMPLE_ROWS`] typical rows.
    pub saved: u64,
}

impl Reorder {
    /// The column that a move goes next to: the one that it names, or the last one that stays.
    pub fn beside(&self, step: &Move) -> usize {
        step.above
            .unwrap_or_else(|| self.order[self.order.len() - step.columns.len() - 1])
    }
}

/// Neighbouring columns that move to one place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    /// Positions in the written order, listed in the new one.
    pub columns: Vec<usize>,
    /// The column they go above; None puts them last.
    pub above: Option<usize>,
}

/// Postgres takes no table with more columns.
const MOST_COLUMNS: usize = 1600;

/// The least saving that is worth an edit. Hardly a real table saves more than 1.5 and less than 3
/// bytes, so a bar anywhere in between gives nearly the same result.
const WORTH_AN_EDIT: u64 = 3 * SAMPLE_ROWS;

/// An order of `kinds` that wastes less space in a typical row and makes no row larger, whatever its
/// values are. None when they are fine as written. The columns `behind` them stay where they are.
///
/// Fixed-width columns move to the start or the end of the row, where they cost nothing, and the
/// others keep their order. Of equally good orders the one that moves the fewest columns wins, then
/// the one that moves them to the fewest places, then the one that keeps the first column first, and
/// then the one that puts more in front, because it loses less when a column is added later.
pub fn better_order(kinds: &[ColumnKind], behind: &[ColumnKind], place: Place) -> Option<Reorder> {
    if kinds.len() + behind.len() > MOST_COLUMNS {
        return None;
    }
    let (start, front) = match place {
        Place::NewTable => (Offsets::ROW_START, true),
        Place::Appended(offsets) => (offsets, false),
    };
    let end = behind.is_empty();
    let all = [kinds, behind].concat();
    let written = walk(all.iter().copied(), start).padding;
    let orders: Vec<(Vec<usize>, u64)> = edits(kinds.len(), front, end)
        .map(|goes| {
            let mut order = aligned_order(&all, front, &goes);
            let padding = walk(order.iter().map(|&column| all[column]), start).padding;
            order.truncate(kinds.len());
            (order, written.saturating_sub(padding))
        })
        .collect();
    let saved = orders.iter().map(|&(_, saved)| saved).max()?;
    if saved < WORTH_AN_EDIT {
        return None;
    }
    orders
        .into_iter()
        .filter(|&(_, other)| other == saved)
        .map(|(order, saved)| Reorder {
            moves: moves(&order),
            order,
            saved,
        })
        .min_by_key(|reorder| {
            let moved: usize = reorder.moves.iter().map(|step| step.columns.len()).sum();
            (moved, reorder.moves.len(), reorder.order.first() != Some(&0))
        })
}

/// The columns that leave their place, as far as their alignment allows it.
#[derive(Debug, Clone)]
struct Goes {
    to_front: Range<usize>,
    to_end: Range<usize>,
}

/// The edits to try: every column moves, those up to some point to the front and the rest to the end, or
/// a single one does.
fn edits(columns: usize, front: bool, end: bool) -> impl Iterator<Item = Goes> {
    let splits = match (front, end) {
        (true, true) => 0..columns + 1,
        (true, false) => columns..columns + 1,
        (false, true) => 0..1,
        (false, false) => 0..0,
    };
    let split = move |split| Goes {
        to_front: 0..split,
        to_end: split..columns,
    };
    let single_to_front = (0..columns).filter(move |_| front).map(|column| Goes {
        to_front: column..column + 1,
        to_end: 0..0,
    });
    let single_to_end = (0..columns).filter(move |_| end).map(|column| Goes {
        to_front: 0..0,
        to_end: column..column + 1,
    });
    splits.rev().map(split).chain(single_to_front).chain(single_to_end)
}

/// Moves the columns that need alignment, widest first, to the front or the end of the row. In a `new`
/// table the front is behind the leading columns whose size is a multiple of 8. A narrower alignment
/// only follows while no column that stays needs a wider one. Together this can only shrink a row:
///
/// - In front, a column of alignment `a` starts aligned and shifts the rest by a multiple of `a`,
///   so the rest is padded as if the column were absent.
/// - At the end, it fills space that the rounding of the row to 8 bytes takes anyway.
fn aligned_order(kinds: &[ColumnKind], new: bool, goes: &Goes) -> Vec<usize> {
    let in_place = |kind: &&ColumnKind| new && kind.is_fixed() && kind.fixed_len().is_multiple_of(MAXALIGN);
    let lead = kinds.iter().take_while(in_place).count();
    let mut front: Vec<usize> = (0..lead).collect();
    let mut between: Vec<usize> = (lead..kinds.len()).collect();
    let mut end: Vec<usize> = Vec::new();
    for align in [Align::Double, Align::Int, Align::Short] {
        if between.iter().any(|&column| kinds[column].align() > align) {
            break;
        }
        let leaves =
            |range: &Range<usize>, column: usize| range.contains(&column) && kinds[column].keeps_alignment(align);
        front.extend(between.iter().filter(|&&column| leaves(&goes.to_front, column)));
        let wider = std::mem::take(&mut end);
        end.extend(between.iter().filter(|&&column| leaves(&goes.to_end, column)));
        end.extend(wider);
        between.retain(|&column| !leaves(&goes.to_front, column) && !leaves(&goes.to_end, column));
    }
    [front, between, end].concat()
}

/// The shortest edit from the written order to `order`: the longest run of columns that keep their
/// relative order stays, the others move.
fn moves(order: &[usize]) -> Vec<Move> {
    // Patience sorting: `ends[n]` is the smallest column that ends a run of n + 1 columns.
    let mut ends: Vec<usize> = Vec::new();
    let mut previous: Vec<Option<usize>> = vec![None; order.len()];
    for &column in order {
        let length = ends.partition_point(|&end| end < column);
        previous[column] = length.checked_sub(1).map(|shorter| ends[shorter]);
        if length == ends.len() {
            ends.push(column);
        } else {
            ends[length] = column;
        }
    }
    let mut stays = vec![false; order.len()];
    let mut next = ends.last().copied();
    while let Some(column) = next {
        stays[column] = true;
        next = previous[column];
    }
    let mut moves = Vec::new();
    for run in order.chunk_by(|&a, &b| stays[a] == stays[b]) {
        if !stays[run[0]] {
            moves.push(Move {
                columns: run.to_vec(),
                above: None,
            });
        } else if let Some(last) = moves.last_mut().filter(|m: &&mut Move| m.above.is_none()) {
            last.above = Some(run[0]);
        }
    }
    moves
}

/// Rows of this footprint per 8192-byte heap page, after the 24-byte page header and one 4-byte
/// line pointer per row (fillfactor 100, no special space).
pub fn rows_per_page(footprint: u64) -> u64 {
    (PAGE_SIZE - PAGE_HEADER) / (LINE_POINTER + footprint)
}

/// t_hoff for rows with no null bitmap: MAXALIGN(23) = 24.
pub fn bare_thoff() -> u64 {
    maxalign(TUPLE_HEADER)
}

/// t_hoff for rows that carry a null bitmap: header + one bitmap bit per table column.
/// Order-invariant, so it never changes reorder advice.
pub fn null_thoff(natts: usize) -> u64 {
    maxalign(TUPLE_HEADER + (natts as u64).div_ceil(8))
}

/// How solid the numbers of a table are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Only fixed-width columns: every row without NULLs has exactly this layout.
    Exact,
    /// At least one variable-length column: averages over typical rows.
    Estimate,
    /// The table's columns are not fully known (an unexpanded LIKE/INHERITS/typed table): no
    /// footprint is claimed. Assigned when the table is incomplete, never inferred from `kinds`
    /// — an empty but complete table is still [`Exact`](Self::Exact).
    Unknown,
}

/// The tier `kinds` report at: [`Tier::Exact`] iff every column is fixed-width.
pub fn tier(kinds: &[ColumnKind]) -> Tier {
    if kinds.iter().all(ColumnKind::is_fixed) {
        Tier::Exact
    } else {
        Tier::Estimate
    }
}

#[cfg(test)]
mod tests;
