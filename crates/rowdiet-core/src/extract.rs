//! What a statement does to the tables, as [`DdlOp`]s, and what the words of an unreadable one still tell.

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

/// A type name as extracted from DDL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    /// Normalized lookup key: unquoted names lowercased, qualification stripped to the last
    /// component (the catalog is unqualified).
    pub key: String,
    /// The full spelling as written, for reports.
    pub display: String,
    /// The first number in parentheses, which is the length of a `char(n)`.
    pub char_len: Option<u64>,
    /// Postgres stores an array in the same way for any number of `[]`.
    pub is_array: bool,
}

/// One effect of a statement on one table or type.
#[derive(Debug, Clone, PartialEq)]
pub enum DdlOp {
    CreateTable(CreateTable),
    AddColumn {
        table: RawName,
        column: RawColumn,
        /// `IF NOT EXISTS`: an existing column stays as it is, without a note.
        if_not_exists: bool,
    },
    DropColumn {
        table: RawName,
        column: String,
        /// `IF EXISTS`: a missing column gets no note.
        if_exists: bool,
    },
    RenameColumn {
        table: RawName,
        old: String,
        new: String,
    },
    RenameTable {
        table: RawName,
        new: RawName,
    },
    SetColumnType {
        table: RawName,
        column: String,
        type_ref: TypeRef,
    },
    /// `SET NOT NULL` / `DROP NOT NULL`; also the per-column effect of `ADD PRIMARY KEY`.
    SetNotNull {
        table: RawName,
        column: String,
        value: bool,
    },
    DropTable {
        name: RawName,
        /// `IF EXISTS`: a missing table gets no note.
        if_exists: bool,
    },
    CreateEnum {
        name: String,
    },
    CreateComposite {
        name: String,
    },
    CreateRange {
        name: String,
        /// The `SUBTYPE =` option; without it the range counts as an unknown type.
        subtype: Option<TypeRef>,
    },
    CreateDomain {
        name: String,
        base: TypeRef,
    },
    /// `DROP TYPE` / `DROP DOMAIN`
    DropType {
        name: String,
    },
    RenameType {
        name: String,
        new: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateTable {
    pub name: RawName,
    /// In physical order.
    pub columns: Vec<RawColumn>,
    /// `IF NOT EXISTS`: a known table stays as it is.
    pub if_not_exists: bool,
    /// `CREATE TABLE AS SELECT`, whose columns are unknown.
    pub is_ctas: bool,
    /// It has other columns too, from INHERITS, from OF, or from a LIKE next to them.
    pub incomplete_columns: bool,
    /// CREATE TEMPORARY TABLE — session-lived, excluded from analysis.
    pub temporary: bool,
    /// The table that gives it all of its columns: the parent of a partition, or the one behind a LIKE.
    pub copy_of: Option<RawName>,
}

impl DdlOp {
    /// The existing table that the op works on.
    pub(crate) fn altered_table(&self) -> Option<&RawName> {
        match self {
            Self::RenameTable { table, .. } => Some(table),
            Self::CreateTable(_) => None,
            _ => self.changed_table(),
        }
    }

    /// The table that the op changes, by the name that the op leaves it. None for temporary and for
    /// dropped tables.
    pub(crate) fn changed_table(&self) -> Option<&RawName> {
        match self {
            Self::CreateTable(table) => (!table.temporary).then_some(&table.name),
            Self::AddColumn { table, .. }
            | Self::DropColumn { table, .. }
            | Self::RenameColumn { table, .. }
            | Self::RenameTable { new: table, .. }
            | Self::SetColumnType { table, .. }
            | Self::SetNotNull { table, .. } => Some(table),
            Self::DropTable { .. }
            | Self::CreateEnum { .. }
            | Self::CreateComposite { .. }
            | Self::CreateRange { .. }
            | Self::CreateDomain { .. }
            | Self::DropType { .. }
            | Self::RenameType { .. } => None,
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
