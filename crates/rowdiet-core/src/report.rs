//! The public result model, and the fold→layout assembly that fills it.

use crate::fold::{Addition, Folded, FoldedColumn, FoldedTable, Note, Origin};
use crate::layout::{self, ColumnKind, Move, Offsets, Place, Reorder, SAMPLE_ROWS, Tier};
use crate::version::Version;

/// The complete result of one analysis run. Prints as the text report.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct Analysis {
    /// The column orders to change, in the order of the migrations.
    pub findings: Vec<Finding>,
    /// What was checked.
    pub checked: Checked,
    /// Where the check began; see [`Config::after`](crate::Config::after).
    pub after: Option<Version>,
    /// The newest version with a finding or a warning. A check after it has none of them, for migrations that
    /// have run already. None when they have no versions, or when two folders use the same version, because each
    /// of them counts on its own then.
    pub clean_after: Option<Version>,
    /// One report per table as it stands after the last migration, in creation order.
    pub tables: Vec<TableReport>,
    /// What limits the analysis, and context, in encounter order.
    pub notes: Vec<Note>,
}

impl Analysis {
    /// Nothing to change, and nothing that rowdiet could not read.
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty() && !self.notes.iter().any(|note| note.kind.is_warning())
    }

    pub(crate) fn of(folded: Folded, migrations: usize, after: Option<Version>) -> Self {
        let (tables, columns): (Vec<&Addition>, Vec<&Addition>) = folded
            .additions
            .iter()
            .partition(|addition| addition.place == Place::NewTable);
        Self {
            findings: folded.additions.iter().filter_map(Finding::of).collect(),
            checked: Checked {
                migrations,
                tables: tables.len(),
                columns: columns.iter().map(|addition| addition.columns.len()).sum(),
            },
            after,
            clean_after: None,
            tables: folded.tables.into_iter().map(build).collect(),
            notes: folded.notes,
        }
    }
}

/// What the check looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct Checked {
    /// All migrations, or those after [`Analysis::after`].
    pub migrations: usize,
    /// The tables that they create with columns of their own.
    pub tables: usize,
    /// The columns that they add to existing tables.
    pub columns: usize,
}

/// Columns whose order wastes space, and the edit that saves it.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct Finding {
    /// The statement to edit.
    pub origin: Origin,
    /// The table, as SQL writes it.
    pub table: String,
    /// The columns join an existing table; false for a new one.
    pub added: bool,
    /// What the edit saves in a typical row, bytes. No row gets larger.
    pub bytes_per_row: f64,
    /// The edit in words, such as `move c above b`.
    pub fix: String,
    /// The columns in the order after the edit.
    pub order: Vec<String>,
}

impl Finding {
    pub(crate) fn of(addition: &Addition) -> Option<Self> {
        let better = addition.better.as_ref()?;
        Some(Self {
            origin: addition.origin.clone(),
            table: addition.table.clone(),
            added: addition.place != Place::NewTable,
            bytes_per_row: per_row(better.saved),
            fix: fix(addition, better),
            order: better
                .order
                .iter()
                .map(|&column| addition.columns[column].display.clone())
                .collect(),
        })
    }
}

/// Columns of a statement other than the first come with their line.
fn fix(addition: &Addition, better: &Reorder) -> String {
    let elsewhere = |column: &FoldedColumn| {
        let line = column.added_by.as_ref()?.line;
        (line != addition.origin.line).then_some(line)
    };
    let name = |&column: &usize| {
        let column = &addition.columns[column];
        match elsewhere(column) {
            Some(line) => format!("{} (line {line})", column.display),
            None => column.display.clone(),
        }
    };
    let step = |step: &Move| {
        let columns: Vec<String> = step.columns.iter().map(name).collect();
        let columns = columns.join(", ");
        if let Some(above) = &step.above {
            return format!("move {columns} above {}", name(above));
        }
        let last = &better.order[better.order.len() - step.columns.len() - 1];
        match elsewhere(&addition.columns[*last]) {
            Some(_) => format!("move {columns} below {}", name(last)),
            None => format!("move {columns} to the end"),
        }
    };
    let steps: Vec<String> = better.moves.iter().map(step).collect();
    format!("{}{}", steps.join("; "), adapt(addition))
}

/// The statements that would mix up the columns after the edit.
fn adapt(addition: &Addition) -> String {
    const NAMED: usize = 3;
    let uses = &addition.used_by_position;
    if uses.is_empty() {
        return String::new();
    }
    let mut places: Vec<String> = uses
        .iter()
        .take(NAMED)
        .map(|(part, statement)| match statement.source == addition.origin.source {
            true => format!("the {part} at line {}", statement.line),
            false => format!("the {part} at {statement}"),
        })
        .collect();
    if uses.len() > NAMED {
        places.push(format!("{} more", uses.len() - NAMED));
    }
    format!("; then name the columns in their old order in {}", places.join(", "))
}

/// One table's full analysis: identity, provenance, per-column layout, and what the best order
/// would save if the table were created anew.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct TableReport {
    /// What identifies the table: its name in lower case, unless the DDL quotes it, and without the schema
    /// `public`.
    pub name: String,
    /// The name as SQL writes it, the same as in [`Finding::table`].
    pub display: String,
    /// The statement that created the table.
    pub origin: Origin,
    /// The CREATE TABLE carries `rowdiet:ignore`.
    pub ignored: bool,
    /// The model is known partial: skipped or unexpanded DDL touched this table.
    pub incomplete: bool,
    /// How solid the numbers are; see [`Tier`].
    pub tier: Tier,
    /// Live column count (dropped attribute slots are in `dropped_columns`).
    pub natts: usize,
    /// Per-column detail, in current physical order.
    pub columns: Vec<ColumnReport>,
    /// Numbers for the order as written.
    pub current: OrderStats,
    /// Numbers for the suggested order, dropped columns included; identical to `current` when nothing
    /// is avoidable.
    pub suggested: OrderStats,
    /// Column names (display spelling) in suggested order; the original order when nothing is
    /// avoidable.
    pub suggested_order: Vec<String>,
    /// What the suggested order saves in a typical row, bytes. 0 when nothing is worth an edit, or
    /// when the table is incomplete.
    pub avoidable_bytes_per_row: f64,
    /// Type spellings that resolved by assumption, sorted and deduplicated — the table's
    /// numbers are only as good as those assumptions.
    pub assumed_types: Vec<String>,
    /// Columns dropped across the migration series. When nonzero, every NEW row still carries
    /// a null bitmap sized by the original attribute count (Postgres keeps dropped attribute
    /// slots), and the footprint includes that header cost.
    pub dropped_columns: usize,
}

/// One column, as placed in the table's current physical order.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct ColumnReport {
    /// Column name (display spelling).
    pub name: String,
    /// Declared type as written.
    pub type_display: String,
    /// Declared or implied NOT NULL.
    pub not_null: bool,
    /// Resolved storage class.
    pub kind: ColumnKind,
    /// Padding before this column in a typical row, bytes.
    pub pad_before: f64,
}

/// Layout numbers for one column order — [`TableReport::current`] and
/// [`TableReport::suggested`] each hold one.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct OrderStats {
    /// Padding in a typical row, bytes: between columns, and at the end up to a multiple of 8.
    pub padding: f64,
    /// Whole-row on-disk size, header and padding included, bytes. Known at the exact tier only.
    pub footprint: Option<u64>,
    /// Rows of that footprint per 8 kB heap page.
    pub rows_per_page: Option<u64>,
}

fn build(table: FoldedTable) -> TableReport {
    let kinds: Vec<ColumnKind> = table.columns.iter().map(|c| c.kind).collect();
    let tier = if table.incomplete {
        Tier::Unknown
    } else {
        layout::tier(&kinds)
    };
    // Dropped attributes are stored as NULL in every subsequent row, so the bitmap (sized by
    // the ORIGINAL natts) is unconditionally present; a row without NULLs otherwise starts its
    // data at MAXALIGN(23) = 24.
    let t_hoff = if table.dropped_count > 0 {
        layout::null_thoff(kinds.len() + table.dropped_count)
    } else {
        layout::bare_thoff()
    };
    let walk = layout::walk(kinds.iter().copied(), Offsets::ROW_START);
    let stats = |padding: u64| {
        let data: u64 = kinds.iter().map(ColumnKind::fixed_len).sum();
        let footprint = (tier == Tier::Exact).then(|| t_hoff + data + padding / SAMPLE_ROWS);
        OrderStats {
            padding: per_row(padding),
            footprint,
            rows_per_page: footprint.map(layout::rows_per_page),
        }
    };
    let better = match tier {
        Tier::Exact | Tier::Estimate => layout::better_order(&kinds, &[], Place::NewTable),
        Tier::Unknown => None,
    };
    let Reorder { order, saved, .. } = better.unwrap_or_else(|| Reorder {
        order: (0..kinds.len()).collect(),
        moves: Vec::new(),
        saved: 0,
    });
    let columns = table
        .columns
        .iter()
        .zip(&walk.before)
        .map(|(c, &padding)| ColumnReport {
            name: c.display.clone(),
            type_display: c.type_display.clone(),
            not_null: c.not_null,
            kind: c.kind,
            pad_before: per_row(padding),
        })
        .collect();
    let mut assumed_types: Vec<String> = table
        .columns
        .iter()
        .filter(|c| !c.known_type)
        .map(|c| c.type_display.clone())
        .collect();
    assumed_types.sort();
    assumed_types.dedup();
    TableReport {
        suggested_order: order.iter().map(|&i| table.columns[i].display.clone()).collect(),
        name: table.key,
        display: table.display,
        origin: table.origin,
        ignored: table.ignored,
        incomplete: table.incomplete,
        tier,
        natts: kinds.len(),
        columns,
        current: stats(walk.padding),
        suggested: stats(walk.padding - saved),
        avoidable_bytes_per_row: per_row(saved),
        assumed_types,
        dropped_columns: table.dropped_count,
    }
}

/// The average over the sampled rows.
fn per_row(sampled: u64) -> f64 {
    sampled as f64 / SAMPLE_ROWS as f64
}
