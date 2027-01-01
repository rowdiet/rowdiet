//! The public result model, and the fold→layout assembly that fills it.

use crate::fix::{Edit, edit};
use crate::fold::{Addition, Folded, FoldedColumn, FoldedTable, Note, Origin};
use crate::layout::{self, ColumnKind, Move, Offsets, Place, Reorder, SAMPLE_ROWS, Tier};
use crate::positional::{Line, NAMED, Places, Uses};
use crate::series::Migration;
use crate::version::Version;
use std::collections::BTreeSet;

/// The complete result of one analysis run. Prints as the text report.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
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
    /// The newest version in front of all findings, but not before [`after`](Self::after). None when there is none,
    /// when a finding has no version, or when two folders use the same version.
    #[serde(skip)]
    pub(crate) edits_after: Option<Version>,
    /// One report per table as it stands after the last migration, in creation order.
    pub tables: Vec<TableReport>,
    /// What limits the analysis, and context, in encounter order.
    pub notes: Vec<Note>,
}

impl Analysis {
    /// Nothing to change, and nothing that rowdiet could not read.
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty() && !self.notes.iter().any(|note| note.warning)
    }

    /// The version of each finding. None comes before all versions.
    pub(crate) fn versions(&self) -> impl Iterator<Item = Option<Version>> {
        let findings = self.findings.iter();
        findings.map(|finding| Version::of_path(&finding.origin.source))
    }

    pub(crate) fn of(
        folded: Folded,
        uses: &Uses,
        series: &[Migration],
        checked: usize,
        after: Option<Version>,
    ) -> Self {
        let (tables, columns): (Vec<&Addition>, Vec<&Addition>) = folded
            .additions
            .iter()
            .partition(|addition| addition.place == Place::NewTable);
        let mut edited = BTreeSet::new();
        Self {
            findings: folded
                .additions
                .iter()
                .filter_map(|addition| Finding::of(addition, uses, series, &mut edited))
                .collect(),
            checked: Checked {
                migrations: checked,
                tables: tables.len(),
                columns: columns.iter().map(|addition| addition.columns.len()).sum(),
            },
            after,
            clean_after: None,
            edits_after: None,
            tables: folded.tables.into_iter().map(build).collect(),
            notes: folded.notes,
        }
    }
}

/// What the check looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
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
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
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
    /// The same edit in the source. None when it has to be made by hand: something uses the columns by position, a
    /// comment, a comma or a second column of the same name is in the way, several statements add them, or they stand
    /// in a `DO` block, in a `CREATE SCHEMA` or in a source with the character U+FFFD, which stands for bytes that are
    /// not UTF-8. None also while another finding has an edit in the same statement: make that one, then check again.
    pub edit: Option<Edit>,
    /// The columns in the order after the edit.
    pub order: Vec<String>,
}

impl Finding {
    pub(crate) fn of(
        addition: &Addition,
        uses: &Uses,
        series: &[Migration],
        edited: &mut BTreeSet<(usize, usize)>,
    ) -> Option<Self> {
        let better = addition.better.as_ref()?;
        let uses = uses.of(&addition.table);
        Some(Self {
            origin: addition.origin.clone(),
            table: addition.table.clone(),
            added: addition.place != Place::NewTable,
            bytes_per_row: per_row(better.saved),
            fix: fix(addition, better) + &places_to_check(&uses, series, &addition.origin.source),
            edit: match uses.is_empty() {
                true => edit(addition, better, series, edited),
                false => None,
            },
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
        let last = better.beside(step);
        match elsewhere(&addition.columns[last]) {
            Some(_) => format!("move {columns} below {}", name(&last)),
            None => format!("move {columns} to the end"),
        }
    };
    let steps: Vec<String> = better.moves.iter().map(step).collect();
    steps.join("; ")
}

/// The places that can mix up the columns after the edit. Those in the file of the finding come without its name.
fn places_to_check(uses: &Places, series: &[Migration], source: &str) -> String {
    if uses.is_empty() {
        return String::new();
    }
    let place = |(&(migration, line), part): (&Line, &&str)| match &series[migration].source.name {
        name if name == source => format!("the {part} at line {line}"),
        name => format!("the {part} at {name}:{line}"),
    };
    let mut places: Vec<String> = uses.iter().take(NAMED).map(place).collect();
    if uses.len() > NAMED {
        places.push("and more".to_string());
    }
    format!("; then check what uses the columns by position: {}", places.join(", "))
}

/// One table's full analysis: identity, provenance, per-column layout, and what the best order
/// would save if the table were created anew.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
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
    /// Live column count.
    pub natts: usize,
    /// What each row has in front of its first column, bytes. A dropped column makes it larger: Postgres keeps the
    /// slot, so every new row has a null bitmap for all columns there ever were.
    pub header: u64,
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
}

/// One column, as placed in the table's current physical order.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct ColumnReport {
    /// Column name (display spelling).
    pub name: String,
    /// Declared type, with the name that the grammar of PostgreSQL gives it, such as `int8`.
    pub type_display: String,
    /// Declared or implied NOT NULL.
    pub not_null: bool,
    /// Resolved storage class.
    pub kind: ColumnKind,
}

/// Layout numbers for one column order — [`TableReport::current`] and
/// [`TableReport::suggested`] each hold one.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub struct OrderStats {
    /// Padding in front of each column in a typical row, and at the end up to a multiple of 8, bytes.
    pub gaps: Vec<f64>,
    /// All of it.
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
    let header = if table.dropped_count > 0 {
        layout::null_thoff(kinds.len() + table.dropped_count)
    } else {
        layout::bare_thoff()
    };
    let stats = |order: &[usize]| {
        let walk = layout::walk(order.iter().map(|&column| kinds[column]), Offsets::ROW_START);
        let data: u64 = kinds.iter().map(ColumnKind::fixed_len).sum();
        let footprint = (tier == Tier::Exact).then(|| header + data + walk.padding / SAMPLE_ROWS);
        OrderStats {
            gaps: walk.gaps.into_iter().map(per_row).collect(),
            padding: per_row(walk.padding),
            footprint,
            rows_per_page: footprint.map(layout::rows_per_page),
        }
    };
    let better = match tier {
        Tier::Exact | Tier::Estimate => layout::better_order(&kinds, &[], Place::NewTable),
        Tier::Unknown => None,
    };
    let written: Vec<usize> = (0..kinds.len()).collect();
    let (order, saved) = better.map_or_else(|| (written.clone(), 0), |better| (better.order, better.saved));
    let columns = table
        .columns
        .iter()
        .map(|c| ColumnReport {
            name: c.display.clone(),
            type_display: c.type_display.clone(),
            not_null: c.not_null,
            kind: c.kind,
        })
        .collect();
    TableReport {
        suggested_order: order.iter().map(|&i| table.columns[i].display.clone()).collect(),
        name: table.key,
        display: table.display,
        origin: table.origin,
        ignored: table.ignored,
        incomplete: table.incomplete,
        tier,
        natts: kinds.len(),
        header,
        columns,
        current: stats(&written),
        suggested: stats(&order),
        avoidable_bytes_per_row: per_row(saved),
    }
}

/// The average over the sampled rows.
fn per_row(sampled: u64) -> f64 {
    sampled as f64 / SAMPLE_ROWS as f64
}
