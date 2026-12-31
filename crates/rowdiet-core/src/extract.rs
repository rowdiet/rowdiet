//! What a statement does to the tables, as [`DdlOp`]s, and what the words of an unreadable one still tell.

use crate::catalog::TypeRef;
use crate::split::{find_words, words};

/// An object name as parsed: display spelling plus normalized identity key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawName {
    /// As SQL writes it.
    pub display: String,
    /// Identity: unquoted parts case-folded. Tables keep their qualification (`a.things`);
    /// type names are keyed by their last component.
    pub key: String,
}

impl RawName {
    /// The identity of a table. Without a schema it is the one in `public`, as with the default
    /// `search_path`.
    pub(crate) fn table_key(&self) -> &str {
        self.key.strip_prefix("public.").unwrap_or(&self.key)
    }
}

/// One column definition as parsed from `CREATE TABLE` / `ADD COLUMN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawColumn {
    /// Column name as written.
    pub display: String,
    /// Case-folded column identity within its table.
    pub key: String,
    /// The declared type, ready for catalog resolution.
    pub type_ref: TypeRef,
    /// The definition itself forces NOT NULL: explicit constraint, PRIMARY KEY, or identity.
    pub not_null: bool,
    /// `GENERATED ALWAYS AS (…) STORED`: computed from other columns.
    pub generated: bool,
}

/// One layout-relevant DDL effect. A multi-command `ALTER TABLE` becomes several ops.
#[derive(Debug, Clone, PartialEq)]
pub enum DdlOp {
    /// `CREATE TABLE`, all forms — plain, `AS SELECT`, `PARTITION OF`, temporary.
    CreateTable {
        /// The table being created.
        name: RawName,
        /// Column definitions in declared (= physical) order.
        columns: Vec<RawColumn>,
        /// Column keys named by a table-level `PRIMARY KEY` constraint — folded as NOT NULL.
        pk_columns: Vec<String>,
        /// `IF NOT EXISTS`: a known table stays as it is.
        if_not_exists: bool,
        /// `CREATE TABLE AS SELECT`, whose columns are unknown.
        is_ctas: bool,
        /// INHERITS / typed table — declared columns are not the whole story. LIKE is carried
        /// separately in `like_source`, since a same-run source can be expanded.
        incomplete_columns: bool,
        /// CREATE TEMPORARY TABLE — session-lived, excluded from analysis.
        temporary: bool,
        /// `PARTITION OF parent`: the child's physical layout is the parent's, verbatim.
        partition_of: Option<RawName>,
        /// `(LIKE source)`: plain LIKE copies the source's columns verbatim, so when the source
        /// is a known table and no columns were declared alongside it, the fold expands to its
        /// layout instead of leaving the copy incomplete.
        like_source: Option<RawName>,
    },
    /// `ALTER TABLE .. ADD COLUMN` — appends to the physical order, as Postgres does.
    AddColumn {
        /// Target table.
        table: RawName,
        /// The appended column.
        column: RawColumn,
        /// `IF NOT EXISTS`: an existing column stays as it is, without a note.
        if_not_exists: bool,
    },
    /// `ALTER TABLE .. DROP COLUMN` — the fold removes the columns but keeps counting the
    /// dropped attribute slots (null-bitmap cost).
    DropColumns {
        /// Target table.
        table: RawName,
        /// Keys of the columns to drop.
        columns: Vec<String>,
        /// `IF EXISTS`: a missing column gets no note.
        if_exists: bool,
    },
    /// `ALTER TABLE .. RENAME COLUMN` — layout-inert; tracked so reports name columns as the
    /// DDL now does.
    RenameColumn {
        /// Target table.
        table: RawName,
        /// Current column key.
        old: String,
        /// New name (becomes both key and display).
        new: String,
    },
    /// `ALTER TABLE .. RENAME TO` — moves the model entry; a rename onto an existing table is
    /// noted as a redefinition.
    RenameTable {
        /// Target table.
        table: RawName,
        /// The new table name.
        new: RawName,
    },
    /// `ALTER TABLE .. ALTER COLUMN .. TYPE` — re-resolves the column's storage class in place
    /// (position unchanged, as in Postgres).
    SetColumnType {
        /// Target table.
        table: RawName,
        /// Key of the altered column.
        column: String,
        /// The new type.
        type_ref: TypeRef,
    },
    /// `SET NOT NULL` / `DROP NOT NULL`; also the per-column effect of `ADD PRIMARY KEY`.
    SetNotNull {
        /// Target table.
        table: RawName,
        /// Key of the altered column.
        column: String,
        /// The new nullability: true for SET, false for DROP.
        value: bool,
    },
    /// `DROP TABLE` — removes tables from the model.
    DropTables {
        /// Tables to drop.
        names: Vec<RawName>,
        /// `IF EXISTS`: a missing table gets no note.
        if_exists: bool,
    },
    /// `CREATE TYPE .. AS ENUM` — a fixed 4-byte, int-aligned type.
    CreateEnum {
        /// The type (keyed unqualified).
        name: RawName,
    },
    /// `CREATE TYPE .. AS (..)` — columns of a composite type are varlena, double-aligned.
    CreateComposite {
        /// The type (keyed unqualified).
        name: RawName,
    },
    /// `CREATE TYPE .. AS RANGE` — varlena; alignment follows the subtype.
    CreateRange {
        /// The type (keyed unqualified).
        name: RawName,
        /// The `SUBTYPE =` option; without it the range counts as an unknown type.
        subtype: Option<TypeRef>,
    },
    /// `CREATE DOMAIN .. AS base` — storage inherited from the base type verbatim.
    CreateDomain {
        /// The domain (keyed unqualified).
        name: RawName,
        /// The domain's base type.
        base: TypeRef,
    },
    /// `DROP TYPE` / `DROP DOMAIN` — forgets session type definitions.
    DropTypes {
        /// Types to drop (keyed unqualified).
        names: Vec<RawName>,
    },
    /// `ALTER TYPE .. RENAME TO` — moves a session type definition.
    RenameType {
        /// Current type name.
        name: RawName,
        /// New type name.
        new: RawName,
    },
    /// Parsed fine, without a consequence for the layout (indexes, views, functions, …).
    Irrelevant,
}

impl DdlOp {
    /// The existing table that the op works on.
    pub(crate) fn altered_table(&self) -> Option<&RawName> {
        match self {
            Self::RenameTable { table, .. } => Some(table),
            Self::CreateTable { .. } => None,
            _ => self.changed_table(),
        }
    }

    /// The table that the op changes, by the name that the op leaves it. None for temporary and for
    /// dropped tables.
    pub(crate) fn changed_table(&self) -> Option<&RawName> {
        match self {
            Self::CreateTable {
                name: table,
                temporary: false,
                ..
            }
            | Self::AddColumn { table, .. }
            | Self::DropColumns { table, .. }
            | Self::RenameColumn { table, .. }
            | Self::RenameTable { new: table, .. }
            | Self::SetColumnType { table, .. }
            | Self::SetNotNull { table, .. } => Some(table),
            Self::CreateTable { temporary: true, .. }
            | Self::DropTables { .. }
            | Self::CreateEnum { .. }
            | Self::CreateComposite { .. }
            | Self::CreateRange { .. }
            | Self::CreateDomain { .. }
            | Self::DropTypes { .. }
            | Self::RenameType { .. }
            | Self::Irrelevant => None,
        }
    }
}

/// A name as SQL has to write it, in quotes when it needs them. Keywords come without.
pub(crate) fn spelled(name: &str) -> String {
    let plain = |c: char| c == '_' || c == '$' || c.is_ascii_lowercase() || c.is_ascii_digit() || !c.is_ascii();
    let starts_plain = name.starts_with(|c: char| c != '$' && !c.is_ascii_digit());
    if starts_plain && name.chars().all(plain) {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// What [`sniff`] recognized: the table that an unreadable statement is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sniff {
    /// The statement creates this table.
    CreateTable(RawName),
    /// The statement may change the columns of this table.
    AlterTable(RawName),
}

/// Best-effort identification of the table an *unparseable* statement targets, so the warning can say
/// what is not checked. The `CREATE` or `ALTER` can stand behind other text, such as the line of a
/// template. None for temporary tables.
pub fn sniff(text: &str) -> Option<Sniff> {
    find_words(text, &["create", "alter"]).find_map(|start| sniff_table(&text[start..]))
}

/// Where an INSERT or a COPY begins, and the tables whose columns it uses by position, each behind the parts
/// that need column names: the table that it fills without them, and the one behind its `SELECT * FROM`.
pub(crate) fn used_by_position(text: &str) -> Option<(usize, Vec<(&'static str, RawName)>)> {
    let start = find_words(text, &["insert", "copy"]).next()?;
    let mut words = words(&text[start..]);
    let copies = is(words.next()?, &["copy"]);
    let filled = words.find(|word| !is(word, &["into"]))?;
    let behind = match words.next()? {
        alias if is(alias, &["as"]) => words.nth(1)?,
        word => word,
    };
    let nameless = match copies {
        true => is(behind, &["from"]),
        false => is(behind, &["values", "select", "with", "table", "overriding"]),
    };
    let read = read_whole(std::iter::once(behind).chain(words));
    let part = match (nameless, read) {
        _ if copies => "COPY",
        (true, None) => "INSERT",
        // One table can be a copy of the other, and then both get the new order.
        (true, Some(_)) => "INSERT and the SELECT *",
        (false, _) => "SELECT *",
    };
    let mut tables: Vec<&str> = [nameless.then_some(filled), read].into_iter().flatten().collect();
    tables.dedup();
    let uses = tables.into_iter().map(|table| (part, written_name(table)));
    Some((start, uses.collect()))
}

/// The table behind a `SELECT * FROM`.
fn read_whole<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let first = words.find(|word| is(word, &["values", "select"]))?;
    let mut columns = words.skip_while(|word| is(word, &["all", "distinct"]));
    let whole = is(first, &["select"]) && columns.next()? == "*" && is(columns.next()?, &["from"]);
    columns.next().filter(|_| whole)
}

fn is(word: &str, any: &[&str]) -> bool {
    any.iter().any(|other| word.eq_ignore_ascii_case(other))
}

/// A name in the spelling of SQL. Quoted parts keep their case.
pub(crate) fn written_name(name: &str) -> RawName {
    let fold = |(part, text): (usize, &str)| match part % 2 {
        0 => text.to_ascii_lowercase(),
        _ => text.to_string(),
    };
    RawName {
        display: name.to_string(),
        key: name.split('"').enumerate().map(fold).collect(),
    }
}

fn sniff_table(text: &str) -> Option<Sniff> {
    let mut words = words(text);
    let alters = is(words.next()?, &["alter"]);
    if !is(
        words.find(|word| !is(word, &["global", "local", "unlogged"]))?,
        &["table"],
    ) {
        return None;
    }
    let table = written_name(words.find(|word| !is(word, &["if", "not", "exists", "only"]))?);
    match alters {
        true if keeps_columns(&words.collect::<Vec<_>>()) => None,
        true => Some(Sniff::AlterTable(table)),
        false => Some(Sniff::CreateTable(table)),
    }
}

/// Whether an ALTER TABLE leaves the columns as they are, by the words behind the name of the table.
fn keeps_columns(words: &[&str]) -> bool {
    const ACTIONS: [&str; 17] = [
        "add", "alter", "attach", "cluster", "detach", "disable", "drop", "enable", "force", "inherit", "no", "not",
        "owner", "replica", "reset", "set", "validate",
    ];
    const CONSTRAINTS: [&str; 8] = [
        "check",
        "constraint",
        "exclude",
        "foreign",
        "generated",
        "not",
        "primary",
        "unique",
    ];
    const PROPERTIES: [&str; 5] = ["constraint", "default", "expression", "identity", "not"];
    let changes = |pair: &[&str]| match pair[0] {
        action if is(action, &["add"]) => !is(pair[1], &CONSTRAINTS),
        action if is(action, &["drop"]) => !is(pair[1], &PROPERTIES),
        action => is(action, &["type"]),
    };
    words.first().is_some_and(|action| is(action, &ACTIONS)) && !words.windows(2).any(changes)
}

#[cfg(test)]
mod tests;
