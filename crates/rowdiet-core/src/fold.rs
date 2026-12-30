//! Replays extracted DDL over an in-memory schema model, in version order: CREATE TABLE
//! establishes physical column order, ALTER TABLE ADD COLUMN appends (as Postgres does), later
//! type/nullability changes edit in place. What each new migration adds comes out as
//! [`Addition`]s, and what the model cannot absorb as [`Note`]s.

use crate::catalog::{AssumedKind, Catalog, Resolved, TypeRef};
use crate::extract::{DdlOp, RawColumn, RawName, Sniff, spelled};
use crate::layout::{self, Align, ColumnKind, Offsets, Place, Reorder, walk};
use std::collections::{BTreeMap, BTreeSet};

/// Where a statement came from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Origin {
    /// The [`SqlSource::name`](crate::SqlSource::name) the statement was read from (a path, for
    /// file-based callers).
    pub source: String,
    /// 1-based line of the statement's first content byte.
    pub line: u32,
}

impl Origin {
    /// The place behind `text`, which begins here.
    pub(crate) fn behind(&self, text: &str) -> Self {
        Self {
            source: self.source.clone(),
            line: self.line + text.matches('\n').count() as u32,
        }
    }
}

/// `source:line`.
impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.source, self.line)
    }
}

/// Stable category tag of a [`Note`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum NoteKind {
    /// A statement did not parse, so the table it creates or alters is incomplete.
    SkippedStatement,
    /// No migration creates the table that this ALTER or DROP names.
    AlterUnknownTable,
    /// The columns of a `CREATE TABLE AS SELECT` are unknown.
    CtasSkipped,
    /// The table has more columns than the statement shows (`INHERITS`, `OF`, `LIKE`, or a partition
    /// whose parent is unknown).
    IncompleteColumns,
    /// A column drop — every row written afterwards pays for a null bitmap sized by the original
    /// column count.
    DroppedColumn,
    /// A type that nothing describes. Noted once per type.
    UnknownType,
    /// A CREATE (or a rename landing on an existing name) replaced a table's prior definition.
    Redefined,
    /// A column name occurred twice: within one CREATE (Postgres rejects the statement) or via
    /// ADD COLUMN of an existing column.
    DuplicateColumn,
    /// An ALTER named a column the model does not have.
    UnknownColumn,
    /// A DO block changes a table on a condition, or builds DDL from strings.
    DoBlockDdl,
    /// A temporary table, which lives only as long as its session.
    TempTableSkipped,
}

impl NoteKind {
    /// Whether the report prints it, because something in a new migration was not checked, or only
    /// by a guess. The other kinds are for readers of the JSON.
    pub fn is_warning(self) -> bool {
        match self {
            Self::SkippedStatement | Self::UnknownType => true,
            Self::AlterUnknownTable
            | Self::CtasSkipped
            | Self::IncompleteColumns
            | Self::DroppedColumn
            | Self::Redefined
            | Self::DuplicateColumn
            | Self::UnknownColumn
            | Self::DoBlockDdl
            | Self::TempTableSkipped => false,
        }
    }
}

/// Something that limits the analysis, or that explains a number in it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct Note {
    /// The statement that caused it.
    pub origin: Origin,
    /// Category for renderers.
    pub kind: NoteKind,
    /// Ready-to-print explanation.
    pub detail: String,
}

/// A column after folding: resolved storage class plus the strings reports need.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldedColumn {
    /// Name as written in the DDL.
    pub display: String,
    /// Case-folded name — the identity later ALTERs address.
    pub key: String,
    /// The declared type's spelling, for reports (tracks `SET TYPE`).
    pub type_display: String,
    /// Resolved storage class for the layout walk.
    pub kind: ColumnKind,
    /// False when the type resolved by fallback ([`NoteKind::UnknownType`]).
    pub known_type: bool,
    /// Declared or implied NOT NULL (explicit, PRIMARY KEY, identity, serial).
    pub not_null: bool,
    /// Computed from other columns.
    pub generated: bool,
    /// The statement of the current migration that added the column. None for older columns, for
    /// those copied from another table, and when the statement carries `rowdiet:ignore`.
    pub(crate) added_by: Option<Origin>,
    /// The number of its slot. A dropped column keeps its own.
    slot: usize,
}

/// One table's modeled state after the replay — what [`Folder::finish`] hands to reporting.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldedTable {
    /// Name as written (tracks renames).
    pub display: String,
    /// Fold key: case-folded, qualification kept. The identity that ALTERs address.
    pub key: String,
    /// The statement that created the table (the latest CREATE when redefined).
    pub origin: Origin,
    /// The creating statement carried `rowdiet:ignore`.
    pub ignored: bool,
    /// The model is known partial: skipped or unexpanded DDL touched this table.
    pub incomplete: bool,
    /// Slots in front of which there may be more columns, from changes that cannot be read.
    unread: Vec<usize>,
    /// Live columns in physical order.
    pub columns: Vec<FoldedColumn>,
    /// Columns dropped over the series. Postgres keeps dropped attributes (attisdropped), so
    /// every row written after the drop stores a NULL for each — the null bitmap is present
    /// and sized by the ORIGINAL attribute count. Layout math must include that header cost.
    pub dropped_count: usize,
    /// Counts the tables in creation order; survives a rename.
    id: usize,
    stage: Stage,
}

/// What the current migration did to a table so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Created it, so its first known column starts the row.
    Created,
    /// Changed what its rows store.
    Changed,
    /// Only dropped columns.
    Shrunk,
    /// Left its rows alone.
    Settled,
}

impl FoldedTable {
    fn next_slot(&self) -> usize {
        self.columns.len() + self.dropped_count
    }

    fn push(&mut self, mut column: FoldedColumn) {
        column.slot = self.next_slot();
        self.columns.push(column);
        self.change();
    }

    /// Something changes the table in a way that cannot be read.
    fn lose_track(&mut self) {
        self.incomplete = true;
        self.unread.push(self.next_slot());
        self.change();
    }

    fn change(&mut self) {
        if self.stage != Stage::Created {
            self.stage = Stage::Changed;
        }
    }

    /// A better order for these neighbouring columns, by what their slots and those behind them hold
    /// now.
    fn better_order(&self, run: &[FoldedColumn], place: Place) -> Option<Reorder> {
        let last = run.last()?.slot;
        let unread = self.unread.iter().map(|&slot| (slot, MAYBE_COLUMNS));
        let columns = self.columns.iter().map(|column| (column.slot, column.kind));
        let mut behind: Vec<(usize, ColumnKind)> = unread.chain(columns).filter(|&(slot, _)| slot > last).collect();
        behind.sort_by_key(|&(slot, _)| slot);
        let behind: Vec<ColumnKind> = behind.into_iter().map(|(_, kind)| kind).collect();
        let now = |column: &FoldedColumn| self.columns.iter().find(|now| now.slot == column.slot);
        let run: Vec<ColumnKind> = run
            .iter()
            .map(|column| now(column).map_or(DROPPED, |now| now.kind))
            .collect();
        layout::better_order(&run, &behind, place)
    }

    /// End a migration that changed the table. Orders to improve from earlier ones are judged again, and
    /// what this one added joins them, in one block per run without other columns in between.
    fn settle(&mut self, additions: &mut Vec<Addition>) {
        // An order that is fine stays so: nothing that comes later can turn a green migration red.
        for addition in additions
            .iter_mut()
            .filter(|addition| addition.table_id == self.id && addition.better.is_some())
        {
            if let (Place::Appended(end), true) = (&mut addition.place, addition.front_known) {
                let first = addition.columns[0].slot;
                let front = self.columns.iter().filter(|column| column.slot < first);
                *end = walk(front.map(|column| column.kind), Offsets::ROW_START).end;
            }
            let better = self.better_order(&addition.columns, addition.place);
            // A file that only drops columns can be an undo file that its name does not give away.
            if better.is_some() || self.stage == Stage::Changed {
                addition.better = better;
            }
        }
        let mut new_table = self.stage == Stage::Created;
        let mut end = if self.incomplete {
            Offsets::ANYWHERE
        } else {
            Offsets::ROW_START
        };
        // An ALTER TABLE adds its columns one by one, so a generated one has to come after those it uses.
        let depends = |column: &FoldedColumn| column.generated && column.added_by.as_ref() != Some(&self.origin);
        let unread = |a: usize, b: usize| self.unread.iter().any(|slot| (a + 1..=b).contains(slot));
        for run in self
            .columns
            .chunk_by(|a, b| a.added_by.is_some() == b.added_by.is_some() && !depends(b) && !unread(a.slot, b.slot))
        {
            if let Some(origin) = &run[0].added_by {
                let place = if new_table {
                    Place::NewTable
                } else {
                    Place::Appended(end)
                };
                additions.push(Addition {
                    table: self.display.clone(),
                    table_id: self.id,
                    origin: origin.clone(),
                    place,
                    front_known: !self.incomplete,
                    columns: run.to_vec(),
                    better: self.better_order(run, place),
                    used_by_position: Vec::new(),
                });
            }
            new_table = false;
            if !self.incomplete {
                end = walk(run.iter().map(|column| column.kind), end).end;
            }
        }
        for column in &mut self.columns {
            column.added_by = None;
        }
        self.stage = Stage::Settled;
    }
}

/// Neighbouring columns that one migration adds to one table, as they stand when it ends.
#[derive(Debug, Clone, PartialEq)]
pub struct Addition {
    /// The table, as written.
    pub table: String,
    table_id: usize,
    /// The statement that added the first of the columns.
    pub origin: Origin,
    /// Where the columns stand in the row.
    pub place: Place,
    /// Every column in front of them was known when the migration ended.
    front_known: bool,
    /// The columns, in physical order.
    pub columns: Vec<FoldedColumn>,
    /// The order that would be better, both when the migration ends and after each later one that adds columns
    /// to the table or changes them.
    pub better: Option<Reorder>,
    /// The later statements that use the columns of the table by position, each behind the parts that need
    /// column names.
    pub used_by_position: Vec<(&'static str, Origin)>,
}

/// A statement that uses the columns of a table by position.
#[derive(Debug)]
struct PositionalUse {
    table_id: usize,
    /// How many slots the table had then.
    slots: usize,
    part: &'static str,
    origin: Origin,
}

/// What a replay leaves behind; see [`Folder::finish`].
#[derive(Debug, Clone, PartialEq)]
pub struct Folded {
    /// What the new migrations add, in their order. It stays when a later one drops the table, because that
    /// can be an undo file that its name does not give away.
    pub additions: Vec<Addition>,
    /// The tables that are left, in creation order. A redefinition re-positions its table.
    pub tables: Vec<FoldedTable>,
    /// Every note, in encounter order.
    pub notes: Vec<Note>,
    /// The files with a warning, also those that only repeat an unknown type.
    pub warned: BTreeSet<String>,
}

/// The replay state machine: feed each statement through [`Self::apply`] (parsed) or
/// [`Self::skipped`] (not), in version order, between [`Self::start_migration`] and
/// [`Self::end_migration`], then [`Self::finish`].
#[derive(Debug)]
pub struct Folder {
    catalog: Catalog,
    /// Keys of the tables with a readable CREATE, in creation order. `tables` also holds
    /// stand-ins for those that are only altered.
    order: Vec<String>,
    tables: BTreeMap<String, FoldedTable>,
    next_id: usize,
    /// The temporary tables of the current migration, which hide others of the same name.
    temporary: BTreeSet<String>,
    additions: Vec<Addition>,
    /// Where the additions of the current migration begin.
    first_addition: usize,
    /// What the current migration uses by position.
    positional: Vec<PositionalUse>,
    /// The current migration is to be judged.
    new: bool,
    /// So is the current statement; `rowdiet:ignore` turns this off.
    judging: bool,
    notes: Vec<Note>,
    warned: BTreeSet<String>,
    unknown_types_noted: BTreeSet<String>,
}

impl Folder {
    /// A folder with an empty model; `assume` seeds the type catalog's user layer.
    pub fn new(assume: BTreeMap<String, AssumedKind>) -> Self {
        Self {
            catalog: Catalog::new(assume),
            order: Vec::new(),
            tables: BTreeMap::new(),
            next_id: 0,
            temporary: BTreeSet::new(),
            additions: Vec::new(),
            first_addition: 0,
            positional: Vec::new(),
            new: true,
            judging: true,
            notes: Vec::new(),
            warned: BTreeSet::new(),
            unknown_types_noted: BTreeSet::new(),
        }
    }

    /// Open the next migration. One that is not `new` shapes the tables, but has no additions and
    /// leaves no notes.
    pub fn start_migration(&mut self, new: bool) {
        self.new = new;
        self.judging = new;
        self.temporary.clear();
        self.first_addition = self.additions.len();
    }

    /// Fold one parsed statement's ops. `ignored` says the statement carries `rowdiet:ignore`: the
    /// columns it adds are in no [`Addition`], and it leaves no notes.
    pub fn apply(&mut self, mut ops: Vec<DdlOp>, origin: &Origin, ignored: bool) {
        // Whatever their written order, one ALTER TABLE drops columns before it adds any.
        ops.sort_by_key(|op| !matches!(op, DdlOp::DropColumns { .. }));
        self.judging = self.new && !ignored;
        for op in ops {
            self.apply_one(op, origin, ignored);
        }
        self.judging = self.new;
    }

    /// Fold an op out of a DO block as if it ran, because the condition around it tests what it needs.
    /// The table is only partly known from here on.
    pub fn apply_conditional(&mut self, mut op: DdlOp, origin: &Origin, ignored: bool) {
        match &mut op {
            DdlOp::CreateTable {
                if_not_exists: tested, ..
            }
            | DdlOp::AddColumn {
                if_not_exists: tested, ..
            }
            | DdlOp::DropColumns { if_exists: tested, .. }
            | DdlOp::DropTables { if_exists: tested, .. } => *tested = true,
            _ => {}
        }
        let table = op.changed_table().filter(|table| !self.is_temporary(table)).cloned();
        self.apply(vec![op], origin, ignored);
        if let Some(table) = table {
            if let Some(entry) = self.tables.get_mut(table.table_key()) {
                entry.incomplete = true;
            }
            if !ignored {
                let detail = format!(
                    "a DO block changes {} on a condition, so the table is only partly known",
                    table.display
                );
                self.note(origin, NoteKind::DoBlockDdl, detail);
            }
        }
    }

    /// The parts of a statement use the columns of these tables by position.
    pub fn used_by_position(&mut self, uses: &[(&'static str, RawName)], origin: &Origin) {
        for (part, name) in uses {
            let table = self.tables.get(name.table_key()).filter(|_| !self.is_temporary(name));
            self.positional.extend(table.map(|table| PositionalUse {
                table_id: table.id,
                slots: table.next_slot(),
                part,
                origin: origin.clone(),
            }));
        }
    }

    /// End the migration, and record what it added.
    pub fn end_migration(&mut self) {
        for table in self.tables.values_mut().filter(|table| table.stage != Stage::Settled) {
            table.settle(&mut self.additions);
        }
        self.additions[self.first_addition..].sort_by_key(|addition| addition.origin.line);
        for used in std::mem::take(&mut self.positional) {
            for addition in &mut self.additions {
                if addition.table_id == used.table_id && addition.columns[0].slot < used.slots {
                    addition.used_by_position.push((used.part, used.origin.clone()));
                }
            }
        }
    }

    /// Record a statement that did not parse. Only one that creates or alters a table matters:
    /// that table is incomplete from here on.
    pub fn skipped(&mut self, origin: &Origin, error: &str, sniff: Option<Sniff>, ignored: bool) {
        let detail = match sniff {
            Some(Sniff::CreateTable(table)) => {
                self.known_or_stand_in(&table, origin).incomplete = true;
                let name = table.display;
                format!("table {name} is not checked, its CREATE TABLE cannot be read: {error}")
            }
            Some(Sniff::AlterTable(table)) if self.is_temporary(&table) => return,
            Some(Sniff::AlterTable(table)) => {
                self.known_or_stand_in(&table, origin).lose_track();
                let name = table.display;
                format!("a change to table {name} is not checked, it cannot be read: {error}")
            }
            None => return,
        };
        if !ignored {
            self.note(origin, NoteKind::SkippedStatement, detail);
        }
    }

    /// End the replay.
    pub fn finish(mut self) -> Folded {
        Folded {
            additions: self.additions,
            tables: self.order.iter().filter_map(|key| self.tables.remove(key)).collect(),
            notes: self.notes,
            warned: self.warned,
        }
    }

    /// Whether the name stands for a temporary table.
    fn is_temporary(&self, name: &RawName) -> bool {
        self.temporary.contains(&name.key)
    }

    fn apply_one(&mut self, op: DdlOp, origin: &Origin, ignored: bool) {
        if op.altered_table().is_some_and(|table| self.is_temporary(table)) {
            return;
        }
        match op {
            DdlOp::CreateTable {
                name,
                columns,
                pk_columns,
                if_not_exists,
                is_ctas,
                incomplete_columns,
                temporary,
                partition_of,
                like_source,
            } => {
                if temporary || name.key.starts_with("pg_temp.") {
                    let detail = format!("table {} is temporary, so its columns do not count", name.display);
                    self.note(origin, NoteKind::TempTableSkipped, detail);
                    self.temporary.insert(name.key);
                } else {
                    self.create_table(
                        name,
                        columns,
                        pk_columns,
                        if_not_exists,
                        is_ctas,
                        incomplete_columns,
                        partition_of,
                        like_source,
                        origin,
                        ignored,
                    );
                }
            }
            DdlOp::AddColumn {
                table,
                column,
                if_not_exists,
            } => self.add_column(table, column, if_not_exists, origin),
            DdlOp::DropColumns {
                table,
                columns,
                if_exists,
            } => self.drop_columns(table, columns, if_exists, origin),
            DdlOp::RenameColumn { table, old, new } => self.rename_column(table, old, new, origin),
            DdlOp::RenameTable { table, new } => self.rename_table(table, new, origin),
            DdlOp::SetColumnType {
                table,
                column,
                type_ref,
            } => self.set_column_type(table, column, type_ref, origin),
            DdlOp::SetNotNull { table, column, value } => self.set_not_null(table, column, value, origin),
            DdlOp::DropTables { names, if_exists } => self.drop_tables(names, if_exists, origin),
            DdlOp::CreateEnum { name } => self.catalog.define_enum(name.key),
            DdlOp::CreateComposite { name } => self.catalog.define_composite(name.key),
            DdlOp::CreateRange { name, subtype } => self.catalog.define_range(name.key, subtype.as_ref()),
            DdlOp::CreateDomain { name, base } => self.catalog.define_domain(name.key, &base),
            DdlOp::DropTypes { names } => {
                for name in names {
                    self.catalog.drop_type(&name.key);
                }
            }
            DdlOp::RenameType { name, new } => self.catalog.rename_type(&name.key, new.key),
            DdlOp::Irrelevant => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_table(
        &mut self,
        name: RawName,
        columns: Vec<RawColumn>,
        pk_columns: Vec<String>,
        if_not_exists: bool,
        is_ctas: bool,
        incomplete_columns: bool,
        partition_of: Option<RawName>,
        like_source: Option<RawName>,
        origin: &Origin,
        ignored: bool,
    ) {
        let key = name.table_key().to_string();
        let exists = self.tables.contains_key(&key) && self.order.contains(&key);
        if exists && if_not_exists {
            return;
        }
        if is_ctas {
            let detail = format!(
                "table {}: the columns of CREATE TABLE AS SELECT are unknown",
                name.display
            );
            self.note(origin, NoteKind::CtasSkipped, detail);
            self.make_room(&key);
            self.known_or_stand_in(&name, origin);
            return;
        }
        if exists {
            self.note(
                origin,
                NoteKind::Redefined,
                format!("table {} redefined, replacing the prior definition", name.display),
            );
        }
        if incomplete_columns {
            let detail = format!(
                "table {}: INHERITS, OF or a second LIKE gives it columns that are unknown",
                name.display
            );
            self.note(origin, NoteKind::IncompleteColumns, detail);
        }
        // A new partition has its parent's live columns, and no slots for the dropped ones (children
        // cannot add columns). Inherit them when the parent is in the set.
        let mut incomplete = incomplete_columns;
        let mut inherited: Vec<FoldedColumn> = Vec::new();
        if let Some(parent) = &partition_of {
            match self.tables.get(parent.table_key()) {
                Some(parent_table) => {
                    inherited.clone_from(&parent_table.columns);
                    incomplete = incomplete || parent_table.incomplete;
                }
                None => {
                    let detail = format!(
                        "table {}: its columns are unknown, because no migration creates its parent {}",
                        name.display, parent.display
                    );
                    self.note(origin, NoteKind::IncompleteColumns, detail);
                    incomplete = true;
                }
            }
        } else if let Some(source) = &like_source {
            // Plain `(LIKE source)` reproduces the source's column names, types, and NOT-NULL, so
            // the copy's physical layout is the source's — expand it when the source is a known
            // table and nothing was declared alongside the LIKE. A LIKE mixed with explicit
            // columns loses its positional order across backends, so it stays incomplete.
            if columns.is_empty() {
                match self
                    .tables
                    .get(source.table_key())
                    .filter(|_| !self.is_temporary(source))
                {
                    Some(src) => {
                        inherited.clone_from(&src.columns);
                        incomplete = incomplete || src.incomplete;
                    }
                    None => {
                        let detail = format!(
                            "table {}: its columns are unknown, because no migration creates {}",
                            name.display, source.display
                        );
                        self.note(origin, NoteKind::IncompleteColumns, detail);
                        incomplete = true;
                    }
                }
            } else {
                let detail = format!(
                    "table {}: the place of the columns from LIKE {} is unknown",
                    name.display, source.display
                );
                self.note(origin, NoteKind::IncompleteColumns, detail);
                incomplete = true;
            }
        }
        let copied = inherited.len();
        let mut table = FoldedTable {
            display: name.display,
            key: key.clone(),
            origin: origin.clone(),
            unread: Vec::new(),
            ignored,
            incomplete,
            columns: Vec::new(),
            dropped_count: 0,
            id: self.new_id(),
            stage: Stage::Created,
        };
        for mut column in inherited {
            column.added_by = None;
            table.push(column);
        }
        let mut seen: std::collections::HashSet<String> = table.columns.iter().map(|c| c.key.clone()).collect();
        for raw in columns {
            let mut column = self.resolve_column(raw, origin);
            if pk_columns.contains(&column.key) {
                column.not_null = true;
            }
            // Postgres rejects the whole statement over a repeated name, so a layout modeled
            // from it describes no applyable table: keep the first occurrence and say so.
            if !seen.insert(column.key.clone()) {
                let detail = format!(
                    "table {}: column {} specified more than once, Postgres rejects this \
                     statement; first occurrence kept",
                    table.display, column.display
                );
                self.note(origin, NoteKind::DuplicateColumn, detail);
                table.incomplete = true;
                continue;
            }
            table.push(column);
        }
        if table.incomplete {
            table.stage = Stage::Settled;
        } else if self.judging {
            for column in &mut table.columns[copied..] {
                column.added_by = Some(origin.clone());
            }
        }
        self.make_room(&key);
        self.order.push(key.clone());
        self.tables.insert(key, table);
    }

    /// Another table gets this name. What the current migration added to the old one still counts,
    /// because it can live in another schema.
    fn make_room(&mut self, key: &str) {
        if let Some(mut table) = self.tables.remove(key) {
            self.order.retain(|other| other != key);
            table.settle(&mut self.additions);
        }
    }

    fn add_column(&mut self, table: RawName, column: RawColumn, if_not_exists: bool, origin: &Origin) {
        let entry = self.altered_table(&table, origin);
        if entry.columns.iter().any(|c| c.key == column.key) {
            if !if_not_exists {
                let detail = format!(
                    "ALTER TABLE {} ADD COLUMN {}: column already exists",
                    table.display, column.display
                );
                self.note(origin, NoteKind::DuplicateColumn, detail);
            }
            return;
        }
        let mut folded = self.resolve_column(column, origin);
        folded.added_by = self.judging.then(|| origin.clone());
        let entry = self.altered_table(&table, origin);
        entry.push(folded);
    }

    fn drop_columns(&mut self, table: RawName, columns: Vec<String>, if_exists: bool, origin: &Origin) {
        for column in columns {
            let entry = self.altered_table(&table, origin);
            let existed = entry.columns.iter().any(|c| c.key == column);
            if existed {
                entry.columns.retain(|c| c.key != column);
                entry.dropped_count += 1;
                if entry.stage == Stage::Settled {
                    entry.stage = Stage::Shrunk;
                }
                let detail = format!(
                    "table {}: column {column} dropped, Postgres keeps the attribute slot, so \
                     every row written from now on carries a null bitmap sized by the original \
                     column count (included in the footprint)",
                    table.display
                );
                self.note(origin, NoteKind::DroppedColumn, detail);
            } else if !if_exists {
                self.unknown_column(&table, &column, origin);
            }
        }
    }

    fn rename_column(&mut self, table: RawName, old: String, new: String, origin: &Origin) {
        let entry = self.altered_table(&table, origin);
        match entry.columns.iter_mut().find(|c| c.key == old) {
            Some(column) => {
                column.display = spelled(&new);
                column.key = new;
            }
            None => self.unknown_column(&table, &old, origin),
        }
    }

    fn rename_table(&mut self, table: RawName, new: RawName, origin: &Origin) {
        // With IF EXISTS the table may be missing because it has its new name already.
        let Some(mut entry) = self.tables.remove(table.table_key()) else {
            self.unknown_table(&table, origin);
            return;
        };
        // Postgres would reject a rename onto an existing name; replaying it here replaces the
        // target, which must not happen in silence.
        if self.tables.contains_key(new.table_key()) {
            self.note(
                origin,
                NoteKind::Redefined,
                format!(
                    "rename of {} to {} replaces an existing table of that name (Postgres would \
                     reject this rename)",
                    table.display, new.display
                ),
            );
            self.make_room(new.table_key());
        }
        entry.key = new.table_key().to_string();
        entry.display = new.display;
        for slot in &mut self.order {
            if slot == table.table_key() {
                slot.clone_from(&entry.key);
            }
        }
        self.tables.insert(entry.key.clone(), entry);
    }

    fn set_column_type(&mut self, table: RawName, column: String, type_ref: TypeRef, origin: &Origin) {
        let resolved = self.resolve_type(&type_ref, origin);
        let entry = self.altered_table(&table, origin);
        match entry.columns.iter_mut().find(|c| c.key == column) {
            Some(col) => {
                col.kind = resolved.kind;
                col.known_type = resolved.known;
                col.type_display = type_ref.display;
                entry.change();
            }
            None => self.unknown_column(&table, &column, origin),
        }
    }

    fn set_not_null(&mut self, table: RawName, column: String, value: bool, origin: &Origin) {
        let entry = self.altered_table(&table, origin);
        match entry.columns.iter_mut().find(|c| c.key == column) {
            Some(col) => {
                col.not_null = value;
            }
            None => self.unknown_column(&table, &column, origin),
        }
    }

    fn drop_tables(&mut self, names: Vec<RawName>, if_exists: bool, origin: &Origin) {
        for name in names {
            if self.temporary.remove(&name.key) {
                continue;
            }
            if self.tables.remove(name.table_key()).is_some() {
                self.order.retain(|key| key != name.table_key());
            } else if !if_exists {
                let detail = format!("DROP TABLE {}: no migration creates this table", name.display);
                self.note(origin, NoteKind::AlterUnknownTable, detail);
            }
        }
    }

    /// The table an ALTER names, with a note when the analyzed files do not create it.
    fn altered_table(&mut self, name: &RawName, origin: &Origin) -> &mut FoldedTable {
        if !self.tables.contains_key(name.table_key()) {
            self.unknown_table(name, origin);
        }
        self.known_or_stand_in(name, origin)
    }

    fn unknown_table(&mut self, name: &RawName, origin: &Origin) {
        let detail = format!("ALTER TABLE {}: no migration creates this table", name.display);
        self.note(origin, NoteKind::AlterUnknownTable, detail);
    }

    /// The table `name`, or an empty stand-in: columns added to a table can be judged without
    /// knowing the older ones.
    fn known_or_stand_in(&mut self, name: &RawName, origin: &Origin) -> &mut FoldedTable {
        let id = self.new_id();
        let key = name.table_key().to_string();
        self.tables.entry(key.clone()).or_insert_with(|| FoldedTable {
            display: name.display.clone(),
            key,
            origin: origin.clone(),
            unread: Vec::new(),
            ignored: false,
            incomplete: true,
            columns: Vec::new(),
            dropped_count: 0,
            id,
            stage: Stage::Settled,
        })
    }

    fn new_id(&mut self) -> usize {
        self.next_id += 1;
        self.next_id
    }

    /// Record a DO block without a body in dollar quotes.
    pub fn skipped_block(&mut self, origin: &Origin) {
        let detail = "a DO block is not checked, its body is not in dollar quotes".to_string();
        self.note(origin, NoteKind::SkippedStatement, detail);
    }

    fn unknown_column(&mut self, table: &RawName, column: &str, origin: &Origin) {
        if self.tables.get(table.table_key()).is_some_and(|table| table.incomplete) {
            return;
        }
        let detail = format!("table {}: column {column} not found", table.display);
        self.note(origin, NoteKind::UnknownColumn, detail);
    }

    fn resolve_column(&mut self, raw: RawColumn, origin: &Origin) -> FoldedColumn {
        let resolved = self.resolve_type(&raw.type_ref, origin);
        FoldedColumn {
            display: raw.display,
            key: raw.key,
            type_display: raw.type_ref.display,
            kind: resolved.kind,
            known_type: resolved.known,
            not_null: raw.not_null || resolved.implicit_not_null,
            generated: raw.generated,
            added_by: None,
            slot: 0,
        }
    }

    fn resolve_type(&mut self, type_ref: &TypeRef, origin: &Origin) -> Resolved {
        let resolved = self.catalog.resolve(type_ref);
        if resolved.known || !self.judging {
            return resolved;
        }
        self.warned.insert(origin.source.clone());
        if self.unknown_types_noted.insert(type_ref.key.clone()) {
            let detail = format!(
                "type {} is unknown and counts as text (describe it with --assume-type, with assumeTypes in \
                 Gradle and Maven, or with Config::assume)",
                type_ref.display
            );
            self.note(origin, NoteKind::UnknownType, detail);
        }
        resolved
    }

    fn note(&mut self, origin: &Origin, kind: NoteKind, detail: String) {
        if self.judging {
            if kind.is_warning() {
                self.warned.insert(origin.source.clone());
            }
            self.notes.push(Note {
                origin: origin.clone(),
                kind,
                detail,
            });
        }
    }
}

/// Stands for columns that an unreadable change may have added. It takes no space, and keeps out every
/// move that would be wrong if one of them needs the widest alignment.
const MAYBE_COLUMNS: ColumnKind = ColumnKind::Fixed {
    len: 0,
    align: Align::Double,
};

/// A dropped column is NULL in every row to come.
const DROPPED: ColumnKind = ColumnKind::Fixed {
    len: 0,
    align: Align::Char,
};

#[cfg(test)]
mod tests;
