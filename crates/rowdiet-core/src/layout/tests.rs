use super::*;
use proptest::prelude::*;

const BOOL: ColumnKind = fixed(1, Align::Char);
const INT2: ColumnKind = fixed(2, Align::Short);
const INT4: ColumnKind = fixed(4, Align::Int);
const INT8: ColumnKind = fixed(8, Align::Double);
const UUID: ColumnKind = fixed(16, Align::Char);
const INTERVAL: ColumnKind = fixed(16, Align::Double);
const TIMETZ: ColumnKind = fixed(12, Align::Double);
const MACADDR: ColumnKind = fixed(6, Align::Int);
const TEXT: ColumnKind = varlena(Align::Int, None);
const CHAR3: ColumnKind = varlena(Align::Int, Some(4));
const FLOAT8_ARRAY: ColumnKind = varlena(Align::Double, None);

const POOL: [ColumnKind; 11] = [
    BOOL,
    INT2,
    INT4,
    INT8,
    UUID,
    INTERVAL,
    TIMETZ,
    MACADDR,
    TEXT,
    CHAR3,
    FLOAT8_ARRAY,
];

const fn fixed(len: u64, align: Align) -> ColumnKind {
    ColumnKind::Fixed { len, align }
}

const fn varlena(align: Align, usual_len: Option<u64>) -> ColumnKind {
    ColumnKind::Varlena { align, usual_len }
}

/// A value as Postgres writes it into the row.
#[derive(Debug, Clone, Copy)]
enum Stored {
    Null,
    /// A short value with its 1-byte header, or the pointer to one that is stored out of line.
    Unaligned(u64),
    /// A fixed-width value, or a long or compressed one with its 4-byte header.
    Aligned(u64, u64),
}

/// Every way to store a value of this kind that makes a difference to the columns behind it.
fn values(kind: ColumnKind) -> Vec<Stored> {
    match kind {
        ColumnKind::Fixed { len, align } => vec![Stored::Null, Stored::Aligned(len, align.bytes())],
        ColumnKind::Varlena { align, .. } => std::iter::once(Stored::Null)
            .chain((1..=8).map(Stored::Unaligned))
            .chain((5..=12).map(|len| Stored::Aligned(len, align.bytes())))
            .collect(),
    }
}

/// Where a row ends on its page when its columns start at `start`.
fn row_end(start: u64, row: impl IntoIterator<Item = Stored>) -> u64 {
    row.into_iter()
        .fold(start, |offset, value| match value {
            Stored::Null => offset,
            Stored::Unaligned(len) => offset + len,
            Stored::Aligned(len, align) => offset.next_multiple_of(align) + len,
        })
        .next_multiple_of(8)
}

/// All ways to pick one item of every list.
fn product<T: Copy>(lists: &[Vec<T>]) -> Vec<Vec<T>> {
    lists.iter().fold(vec![Vec::new()], |rows, list| {
        rows.iter()
            .flat_map(|row| list.iter().map(|&item| [row.as_slice(), &[item]].concat()))
            .collect()
    })
}

/// All column lists with up to `longest` columns.
fn column_lists(longest: usize) -> impl Iterator<Item = Vec<ColumnKind>> {
    (0..=longest).flat_map(|n| product(&vec![POOL.to_vec(); n]))
}

fn reordered<T: Copy>(row: &[T], order: &[usize]) -> Vec<T> {
    order.iter().map(|&column| row[column]).collect()
}

/// Checks one row against every order that an edit of its first `judged` columns can make: in a new
/// table, and as columns that an existing table gets, wherever its older ones end.
fn assert_never_larger(kinds: &[ColumnKind], judged: usize, row: &[Stored]) {
    for (new, starts) in [(true, 0..1), (false, 0..8)] {
        for goes in edits(judged, new, judged == kinds.len()) {
            let order = aligned_order(kinds, new, &goes);
            assert!((judged..kinds.len()).all(|column| order[column] == column), "{order:?}");
            for start in starts.clone() {
                let (before, after) = (row_end(start, row.to_vec()), row_end(start, reordered(row, &order)));
                assert!(
                    after <= before,
                    "{kinds:?} {row:?} at {start} to {order:?}: {before} to {after}"
                );
            }
        }
    }
}

#[test]
fn no_row_gets_larger_with_up_to_three_columns() {
    for kinds in column_lists(3) {
        let values: Vec<Vec<Stored>> = kinds.iter().map(|&kind| values(kind)).collect();
        for row in product(&values) {
            for judged in 0..=kinds.len() {
                assert_never_larger(&kinds, judged, &row);
            }
        }
    }
}

#[test]
fn padding_is_the_average_over_text_lengths() {
    for kinds in column_lists(3) {
        let lengths: Vec<Vec<Stored>> = kinds
            .iter()
            .map(|kind| match *kind {
                ColumnKind::Fixed { len, align } => vec![Stored::Aligned(len, align.bytes())],
                ColumnKind::Varlena { usual_len, .. } => {
                    let lengths = usual_len.map_or(1..=8, |len| len..=len);
                    lengths.map(Stored::Unaligned).collect()
                }
            })
            .collect();
        let rows = product(&lengths);
        let padding = |row: &Vec<Stored>| {
            let data: u64 = row
                .iter()
                .map(|value| match value {
                    Stored::Null => 0,
                    Stored::Unaligned(len) | Stored::Aligned(len, _) => *len,
                })
                .sum();
            row_end(0, row.clone()) - data
        };
        let total: u64 = rows.iter().map(padding).sum();
        let walked = walk(kinds.iter().copied(), Offsets::ROW_START);
        assert_eq!(walked.padding * rows.len() as u64, total * SAMPLE_ROWS, "{kinds:?}");
    }
}

fn applied(moves: &[Move], columns: usize) -> Vec<usize> {
    let moved: Vec<usize> = moves.iter().flat_map(|step| step.columns.clone()).collect();
    let mut order: Vec<usize> = (0..columns).filter(|column| !moved.contains(column)).collect();
    for step in moves {
        let at = step.above.map_or(order.len(), |above| {
            order
                .iter()
                .position(|&column| column == above)
                .expect("a column that stays")
        });
        order.splice(at..at, step.columns.iter().copied());
    }
    order
}

fn columns() -> impl Strategy<Value = Vec<ColumnKind>> {
    proptest::collection::vec(proptest::sample::select(POOL.to_vec()), 0..12)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn no_row_gets_larger_with_many_columns(
        cells in proptest::collection::vec(
            proptest::sample::select(POOL.to_vec())
                .prop_flat_map(|kind| (Just(kind), proptest::sample::select(values(kind)))),
            0..12,
        ),
        judged in 0usize..12,
    ) {
        let (kinds, row): (Vec<ColumnKind>, Vec<Stored>) = cells.into_iter().unzip();
        let judged = judged.min(kinds.len());
        assert_never_larger(&kinds, judged, &row);
        let (kinds, behind) = kinds.split_at(judged);
        for (place, starts) in [(Place::NewTable, 0..1), (Place::Appended(Offsets::ANYWHERE), 0..8)] {
            let Some(better) = better_order(kinds, behind, place) else {
                continue;
            };
            let after = [reordered(&row, &better.order).as_slice(), &row[judged..]].concat();
            for start in starts {
                prop_assert!(row_end(start, after.clone()) <= row_end(start, row.clone()));
            }
        }
    }

    #[test]
    fn a_better_order_saves_what_it_says(kinds in columns(), behind in columns(), appended in any::<bool>()) {
        let (place, start) = if appended {
            (Place::Appended(Offsets::ANYWHERE), Offsets::ANYWHERE)
        } else {
            (Place::NewTable, Offsets::ROW_START)
        };
        for behind in [&[], behind.as_slice()] {
            let Some(better) = better_order(&kinds, behind, place) else {
                continue;
            };
            let padding = |kinds: Vec<ColumnKind>| walk([kinds.as_slice(), behind].concat(), start).padding;
            let saved = padding(kinds.clone()) - padding(reordered(&kinds, &better.order));
            prop_assert_eq!(better.saved, saved);
            prop_assert!(better.saved >= WORTH_AN_EDIT);
            prop_assert_eq!(applied(&better.moves, kinds.len()), better.order);
        }
    }
}

#[test]
fn an_order_is_made_with_as_few_moves_as_possible() {
    for order in product(&vec![(0..6).collect::<Vec<usize>>(); 6]) {
        if (0..6).any(|column| !order.contains(&column)) {
            continue;
        }
        let keeps = |kept: u32| {
            let run: Vec<usize> = order.iter().copied().filter(|column| kept >> column & 1 == 1).collect();
            run.is_sorted()
        };
        let longest = (0..1u32 << 6)
            .filter(|&kept| keeps(kept))
            .map(u32::count_ones)
            .max()
            .unwrap();
        let moves = moves(&order);
        let moved: usize = moves.iter().map(|step| step.columns.len()).sum();
        assert_eq!(moved, 6 - longest as usize, "{order:?}");
        assert_eq!(applied(&moves, 6), order);
    }
}

/// The edit for a new table, and the bytes it saves.
fn edit(kinds: &[ColumnKind]) -> Option<(Vec<Move>, f64)> {
    edit_in_front_of(kinds, &[])
}

fn edit_in_front_of(kinds: &[ColumnKind], behind: &[ColumnKind]) -> Option<(Vec<Move>, f64)> {
    let better = better_order(kinds, behind, Place::NewTable)?;
    Some((better.moves, better.saved as f64 / SAMPLE_ROWS as f64))
}

fn step(columns: &[usize], above: Option<usize>) -> Move {
    Move {
        columns: columns.to_vec(),
        above,
    }
}

#[test]
fn padding_that_the_row_end_takes_anyway_is_fine() {
    // The boolean costs 7 bytes in front of the bigint and 7 behind it.
    assert_eq!(edit(&[BOOL, INT8]), None);
    assert_eq!(edit(&[UUID, TEXT, TEXT, TEXT, BOOL, INT8, INT8]), None);
    assert_eq!(edit(&[INT8, INT4, INT2, BOOL, TEXT]), None);
}

#[test]
fn a_gap_that_nothing_else_fills_is_closed() {
    assert_eq!(edit(&[BOOL, INT8, BOOL, INT8]), Some((vec![step(&[2], Some(1))], 8.0)));
    assert_eq!(edit(&[INT4, INT8, INT4, INT8]), Some((vec![step(&[2], Some(1))], 8.0)));
    assert_eq!(edit(&[UUID, TEXT, INT8, BOOL]), Some((vec![step(&[2], Some(1))], 7.0)));
}

#[test]
fn three_bytes_are_worth_an_edit() {
    assert_eq!(edit(&[BOOL, INT4, TEXT]), Some((vec![step(&[2], Some(1))], 3.0)));
    assert_eq!(edit(&[INT2, INT4, TEXT]), None);
}

#[test]
fn a_table_that_postgres_refuses_is_left_out() {
    let columns = [BOOL, INT8].repeat(MOST_COLUMNS / 2);
    assert!(edit(&columns).is_some());
    assert_eq!(edit(&[columns, vec![INT4]].concat()), None);
}

#[test]
fn the_first_column_stays_first_when_that_costs_nothing() {
    let (moves, _) = edit(&[BOOL, INT8, TEXT, INT8]).unwrap();
    assert_eq!(moves, [step(&[2], Some(1))]);
}

#[test]
fn columns_go_to_the_front_rather_than_to_the_end() {
    // To the end would be as good today, but every column added later would bring a gap back.
    let (moves, _) = edit(&[UUID, TEXT, TEXT, INT8, TEXT]).unwrap();
    assert_eq!(moves, [step(&[3], Some(1))]);
}

#[test]
fn one_column_moves_where_that_is_enough() {
    let edited = edit(&[INT4, INT4, INT8, INT8, INT4, INT8, INT4]);
    assert_eq!(edited, Some((vec![step(&[6], Some(5))], 8.0)));
}

#[test]
fn the_edit_has_the_fewest_places() {
    // Both bigints can go above the first boolean, or each to a place of its own.
    let (moves, _) = edit(&[BOOL, INT8, BOOL, INT8, BOOL, TEXT]).unwrap();
    assert_eq!(moves.len(), 1, "{moves:?}");
}

#[test]
fn columns_behind_keep_their_gaps_closed() {
    // With a bigint at the end of these columns, the boolean behind them would take 8 bytes.
    assert_eq!(
        edit_in_front_of(&[BOOL, INT8, BOOL, INT8], &[BOOL]),
        Some((vec![step(&[1, 3], Some(0))], 16.0))
    );
    // An integer in front shifts a bigint behind it.
    assert_eq!(edit_in_front_of(&[TEXT, INT4], &[INT8, BOOL]), None);
    assert_eq!(
        better_order(&[BOOL, INT8, BOOL, INT8], &[BOOL], Place::Appended(Offsets::ANYWHERE)),
        None
    );
}

#[test]
fn a_char_takes_its_declared_length() {
    let payment = |currency| [INT8, currency, INT4, INT8, BOOL];
    assert_eq!(edit(&payment(CHAR3)), None);
    assert_eq!(edit(&payment(TEXT)), Some((vec![step(&[4], Some(2))], 7.0)));
}

#[test]
fn texts_keep_their_order() {
    let kinds = [TEXT, BOOL, INT8, FLOAT8_ARRAY, CHAR3, INT8, TEXT];
    let better = better_order(&kinds, &[], Place::NewTable).unwrap();
    let texts: Vec<usize> = better
        .order
        .iter()
        .copied()
        .filter(|&column| !kinds[column].is_fixed())
        .collect();
    assert_eq!(texts, [0, 3, 4, 6]);
}

#[test]
fn added_columns_go_to_the_end_of_the_row() {
    let anywhere = Place::Appended(Offsets::ANYWHERE);
    let better = better_order(&[BOOL, INT8, BOOL, INT8], &[], anywhere).unwrap();
    assert_eq!((better.order, better.saved), (vec![0, 2, 1, 3], 7 * SAMPLE_ROWS));
    let better = better_order(&[INT8, TEXT], &[], anywhere).unwrap();
    assert_eq!((better.order, better.saved), (vec![1, 0], 28));
    assert_eq!(better_order(&[TEXT, INT8], &[], anywhere), None);
    // Behind a bigint the offset is known, and the two orders cost the same.
    assert_eq!(
        better_order(&[INT8, TEXT], &[], Place::Appended(Offsets::ROW_START)),
        None
    );
}

#[test]
fn an_older_column_can_leave_room_for_an_added_one() {
    // Behind a bigint and a boolean, an integer fits in front of the next bigint.
    let end = walk([INT8, BOOL], Offsets::ROW_START).end;
    assert_eq!(walk([INT4, INT8], end).padding, 3 * SAMPLE_ROWS);
    assert_eq!(walk([INT8, INT4], end).padding, 11 * SAMPLE_ROWS);
}

#[test]
fn pad_and_maxalign() {
    assert_eq!(pad(0, 8), 0);
    assert_eq!(pad(1, 8), 7);
    assert_eq!(pad(8, 8), 0);
    assert_eq!(pad(9, 4), 3);
    assert_eq!(maxalign(23), 24);
    assert_eq!(maxalign(24), 24);
    assert_eq!(maxalign(41), 48);
}

#[test]
fn page_capacity() {
    assert_eq!(rows_per_page(56), 136);
    assert_eq!(rows_per_page(48), 157);
}

#[test]
fn tiers() {
    assert_eq!(tier(&[INT4]), Tier::Exact);
    assert_eq!(tier(&[INT4, TEXT]), Tier::Estimate);
    assert_eq!(tier(&[]), Tier::Exact);
}

#[test]
fn null_bitmap_thresholds() {
    assert_eq!(bare_thoff(), 24);
    assert_eq!(null_thoff(8), 24);
    assert_eq!(null_thoff(9), 32);
    assert_eq!(null_thoff(72), 32);
    assert_eq!(null_thoff(73), 40);
}

#[cfg(feature = "serde")]
#[test]
fn storage_keeps_its_names_in_json() {
    for (tier, name) in [
        (Tier::Exact, "exact"),
        (Tier::Estimate, "estimate"),
        (Tier::Unknown, "unknown"),
    ] {
        assert_eq!(serde_json::to_value(tier).unwrap(), name);
    }
    let kinds = [INT2, UUID, INT4, INT8, TEXT, CHAR3];
    assert_eq!(
        serde_json::to_value(kinds).unwrap(),
        serde_json::json!([
            { "fixed": { "len": 2, "align": "short" } },
            { "fixed": { "len": 16, "align": "char" } },
            { "fixed": { "len": 4, "align": "int" } },
            { "fixed": { "len": 8, "align": "double" } },
            { "varlena": { "align": "int", "usual_len": null } },
            { "varlena": { "align": "int", "usual_len": 4 } },
        ])
    );
}
