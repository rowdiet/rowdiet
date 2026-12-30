//! The only module that touches the sqlparser AST: one statement's text → dialect-neutral
//! [`DdlOp`]s, or the error of the parser.

use crate::catalog::TypeRef;
use crate::split::{find_words, words};
use sqlparser::ast as sq;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use std::borrow::Cow;

/// An object name as parsed: display spelling plus normalized identity key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawName {
    /// As written in the DDL (rendering is backend-dependent).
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

/// One layout-relevant DDL effect, dialect- and backend-neutral: both parser backends emit this
/// vocabulary and everything downstream consumes only it. A multi-command `ALTER TABLE` becomes
/// several ops.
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

/// One statement's text → its [`DdlOp`]s, via sqlparser's Postgres dialect. Feed
/// [`preprocessed`] text, as the analysis loop does. Otherwise sqlparser 0.62 rejects
/// `CREATE UNLOGGED TABLE`.
///
/// # Errors
///
/// The parse error message when sqlparser cannot parse `text`; the analysis loop surfaces it as
/// a [`NoteKind::SkippedStatement`](crate::fold::NoteKind::SkippedStatement) note.
pub fn extract(text: &str) -> Result<Vec<DdlOp>, String> {
    // The time doubles with each level of nested calls, and 18 levels take half a second.
    const NESTING: usize = 20;
    let parser = Parser::new(&PostgreSqlDialect {}).with_recursion_limit(NESTING);
    let parsed = parser
        .try_with_sql(text)
        .and_then(|mut parser| parser.parse_statements());
    let statements = parsed.map_err(|e| e.to_string())?;
    Ok(statements.into_iter().flat_map(map_statement).collect())
}

fn map_statement(stmt: sq::Statement) -> Vec<DdlOp> {
    match stmt {
        sq::Statement::CreateTable(ct) => vec![map_create_table(ct)],
        sq::Statement::AlterTable(at) => map_alter_table(at),
        sq::Statement::CreateType { name, representation } => vec![map_create_type(&name, representation)],
        sq::Statement::AlterType(at) => match at.operation {
            sq::AlterTypeOperation::Rename(rename) => vec![DdlOp::RenameType {
                name: raw_name(&at.name),
                new: RawName {
                    display: rename.new_name.value.clone(),
                    key: ident_key(&rename.new_name),
                },
            }],
            _ => vec![DdlOp::Irrelevant],
        },
        sq::Statement::CreateDomain(cd) => {
            vec![DdlOp::CreateDomain {
                name: raw_name(&cd.name),
                base: map_type(&cd.data_type),
            }]
        }
        sq::Statement::Drop {
            object_type,
            names,
            if_exists,
            ..
        } => match object_type {
            sq::ObjectType::Table => {
                vec![DdlOp::DropTables {
                    names: names.iter().map(table_name).collect(),
                    if_exists,
                }]
            }
            sq::ObjectType::Type => vec![DdlOp::DropTypes {
                names: names.iter().map(raw_name).collect(),
            }],
            _ => vec![DdlOp::Irrelevant],
        },
        _ => vec![DdlOp::Irrelevant],
    }
}

fn map_create_table(ct: sq::CreateTable) -> DdlOp {
    let is_ctas = ct.query.is_some() && ct.columns.is_empty();
    let incomplete_columns = ct.inherits.is_some();
    let partition_of = ct.partition_of.as_ref().map(table_name);
    // sqlparser takes `LIKE base` behind a column for a column of the type `base`.
    let (likes, columns): (Vec<&sq::ColumnDef>, Vec<&sq::ColumnDef>) = ct
        .columns
        .iter()
        .partition(|column| column.name.quote_style.is_none() && ident_key(&column.name) == "like");
    let like_source = match &ct.like {
        Some(sq::CreateTableLikeKind::Parenthesized(like) | sq::CreateTableLikeKind::Plain(like)) => {
            Some(table_name(&like.name))
        }
        None => likes.first().map(|column| RawName {
            display: column.data_type.to_string(),
            key: column.data_type.to_string().to_ascii_lowercase(),
        }),
    };
    let pk_columns = ct.constraints.iter().flat_map(pk_constraint_columns).collect();
    let columns = columns.into_iter().map(map_column).collect();
    DdlOp::CreateTable {
        name: table_name(&ct.name),
        columns,
        pk_columns,
        if_not_exists: ct.if_not_exists,
        is_ctas,
        incomplete_columns,
        temporary: ct.temporary,
        partition_of,
        like_source,
    }
}

fn pk_constraint_columns(constraint: &sq::TableConstraint) -> Vec<String> {
    match constraint {
        sq::TableConstraint::PrimaryKey(pk) => pk.columns.iter().filter_map(index_column_key).collect(),
        _ => Vec::new(),
    }
}

fn index_column_key(ic: &sq::IndexColumn) -> Option<String> {
    match &ic.column.expr {
        sq::Expr::Identifier(id) => Some(ident_key(id)),
        sq::Expr::CompoundIdentifier(ids) => ids.last().map(ident_key),
        _ => None,
    }
}

fn map_column(cd: &sq::ColumnDef) -> RawColumn {
    let not_null = cd.options.iter().any(|od| match &od.option {
        sq::ColumnOption::NotNull
        | sq::ColumnOption::PrimaryKey(_)
        // Identity columns (no generation expression) are implicitly NOT NULL.
        | sq::ColumnOption::Generated {
            generation_expr: None, ..
        } => true,
        _ => false,
    });
    let is_expression = |od: &sq::ColumnOptionDef| match &od.option {
        sq::ColumnOption::Generated { generation_expr, .. } => generation_expr.is_some(),
        _ => false,
    };
    RawColumn {
        display: ident_display(&cd.name),
        key: ident_key(&cd.name),
        type_ref: map_type(&cd.data_type),
        not_null,
        generated: cd.options.iter().any(is_expression),
    }
}

fn map_alter_table(at: sq::AlterTable) -> Vec<DdlOp> {
    let table = table_name(&at.name);
    at.operations
        .into_iter()
        .flat_map(|op| map_alter_op(&at.name, &table, op))
        .collect()
}

fn map_alter_op(name: &sq::ObjectName, table: &RawName, op: sq::AlterTableOperation) -> Vec<DdlOp> {
    match op {
        sq::AlterTableOperation::AddColumn {
            if_not_exists,
            column_def,
            ..
        } => {
            vec![DdlOp::AddColumn {
                table: table.clone(),
                column: map_column(&column_def),
                if_not_exists,
            }]
        }
        sq::AlterTableOperation::DropColumn {
            column_names,
            if_exists,
            ..
        } => {
            let columns = column_names.iter().map(ident_key).collect();
            vec![DdlOp::DropColumns {
                table: table.clone(),
                columns,
                if_exists,
            }]
        }
        sq::AlterTableOperation::RenameColumn {
            old_column_name,
            new_column_name,
        } => {
            vec![DdlOp::RenameColumn {
                table: table.clone(),
                old: ident_key(&old_column_name),
                new: ident_key(&new_column_name),
            }]
        }
        sq::AlterTableOperation::RenameTable { table_name: renamed } => {
            let (sq::RenameTableNameKind::As(new) | sq::RenameTableNameKind::To(new)) = renamed;
            // The new name comes without a schema, and the table stays in its own.
            let schema = &name.0[..name.0.len().saturating_sub(1)];
            let new = table_name(&sq::ObjectName([schema, &new.0].concat()));
            vec![DdlOp::RenameTable {
                table: table.clone(),
                new,
            }]
        }
        sq::AlterTableOperation::AlterColumn { column_name, op } => {
            map_alter_column(table, ident_key(&column_name), op)
        }
        // ADD PRIMARY KEY forces NOT NULL on its columns.
        sq::AlterTableOperation::AddConstraint { constraint, .. } => pk_constraint_columns(&constraint)
            .into_iter()
            .map(|column| DdlOp::SetNotNull {
                table: table.clone(),
                column,
                value: true,
            })
            .collect(),
        _ => vec![DdlOp::Irrelevant],
    }
}

fn map_alter_column(table: &RawName, column: String, op: sq::AlterColumnOperation) -> Vec<DdlOp> {
    match op {
        sq::AlterColumnOperation::SetNotNull => {
            vec![DdlOp::SetNotNull {
                table: table.clone(),
                column,
                value: true,
            }]
        }
        sq::AlterColumnOperation::DropNotNull => {
            vec![DdlOp::SetNotNull {
                table: table.clone(),
                column,
                value: false,
            }]
        }
        sq::AlterColumnOperation::SetDataType { data_type, .. } => {
            vec![DdlOp::SetColumnType {
                table: table.clone(),
                column,
                type_ref: map_type(&data_type),
            }]
        }
        sq::AlterColumnOperation::SetDefault { .. }
        | sq::AlterColumnOperation::DropDefault
        | sq::AlterColumnOperation::AddGenerated { .. } => vec![DdlOp::Irrelevant],
    }
}

fn map_create_type(name: &sq::ObjectName, representation: Option<sq::UserDefinedTypeRepresentation>) -> DdlOp {
    let name = raw_name(name);
    match representation {
        Some(sq::UserDefinedTypeRepresentation::Enum { .. }) => DdlOp::CreateEnum { name },
        Some(sq::UserDefinedTypeRepresentation::Composite { .. }) => DdlOp::CreateComposite { name },
        Some(sq::UserDefinedTypeRepresentation::Range { options }) => {
            let subtype = options.iter().find_map(|o| match o {
                sq::UserDefinedTypeRangeOption::Subtype(dt) => Some(map_type(dt)),
                _ => None,
            });
            DdlOp::CreateRange { name, subtype }
        }
        // The options say how a base type is stored. They are not read, so it stays unknown.
        Some(sq::UserDefinedTypeRepresentation::SqlDefinition { .. }) | None => DdlOp::Irrelevant,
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

fn ident_display(id: &sq::Ident) -> String {
    match id.quote_style {
        None => id.value.clone(),
        Some(_) => spelled(&id.value),
    }
}

/// Postgres folds the ASCII letters of unquoted identifiers to lowercase; quoted ones are verbatim.
fn ident_key(id: &sq::Ident) -> String {
    match id.quote_style {
        None => id.value.to_ascii_lowercase(),
        Some(_) => id.value.clone(),
    }
}

/// Type names (and other non-table objects) are keyed by their last component
/// (`pg_catalog.int4` resolves as `int4`; the type catalog is unqualified); the full original
/// spelling is kept for display. Tables go through `table_name` instead.
fn raw_name(name: &sq::ObjectName) -> RawName {
    let key = name
        .0
        .last()
        .and_then(|part| part.as_ident())
        .map(ident_key)
        .unwrap_or_else(|| name.to_string().to_ascii_lowercase());
    RawName {
        display: name.to_string(),
        key,
    }
}

/// The schema is part of a table's identity, so `a.things` and `b.things` are two tables. Each part
/// folds by its own quoting (`A.Things` → `a.things`, `a."Things"` → `a.Things`).
fn table_name(name: &sq::ObjectName) -> RawName {
    let joined = |part: fn(&sq::Ident) -> String| {
        let parts = name.0.iter().map(|named| match named.as_ident() {
            Some(ident) => part(ident),
            None => named.to_string().to_ascii_lowercase(),
        });
        parts.collect::<Vec<String>>().join(".")
    };
    RawName {
        display: joined(ident_display),
        key: joined(ident_key),
    }
}

fn map_type(dt: &sq::DataType) -> TypeRef {
    let display = dt.to_string();
    if let sq::DataType::Array(elem) = dt {
        let inner = match elem {
            sq::ArrayElemTypeDef::SquareBracket(inner, _)
            | sq::ArrayElemTypeDef::AngleBracket(inner)
            | sq::ArrayElemTypeDef::Parenthesis(inner) => Some(inner),
            sq::ArrayElemTypeDef::None => None,
        };
        return match inner {
            Some(inner) => {
                let base = map_type(inner);
                TypeRef {
                    key: base.key,
                    display,
                    char_len: None,
                    dims: base.dims.saturating_add(1),
                }
            }
            None => TypeRef {
                key: "array".into(),
                display,
                char_len: None,
                dims: 1,
            },
        };
    }
    let (key, char_len) = scalar_key(dt);
    TypeRef {
        key,
        display,
        char_len,
        dims: 0,
    }
}

fn scalar_key(dt: &sq::DataType) -> (String, Option<u64>) {
    use sq::DataType::*;
    let key = |s: &str| (s.to_string(), None);
    match dt {
        Boolean | Bool => key("bool"),
        SmallInt(_) | Int2(_) => key("int2"),
        Int(_) | Integer(_) | Int4(_) => key("int4"),
        // The int8 of Postgres has eight bytes.
        BigInt(_) | Int8(_) => key("int8"),
        Real | Float4 => key("float4"),
        DoublePrecision | Float8 => key("float8"),
        Float(info) => match info {
            sq::ExactNumberInfo::Precision(p) if *p <= 24 => key("float4"),
            _ => key("float8"),
        },
        Numeric(_) | Decimal(_) | Dec(_) => key("numeric"),
        // Bare `char` is char(1) in Postgres; bare varchar stays unlimited.
        Char(l) | Character(l) => ("bpchar".to_string(), char_len(l).or(Some(1))),
        Varchar(l) | CharacterVarying(l) | CharVarying(l) => ("varchar".to_string(), char_len(l)),
        Text => key("text"),
        Uuid => key("uuid"),
        Date => key("date"),
        Time(_, tz) => match tz {
            sq::TimezoneInfo::WithTimeZone | sq::TimezoneInfo::Tz => key("timetz"),
            _ => key("time"),
        },
        Timestamp(_, tz) => match tz {
            sq::TimezoneInfo::WithTimeZone | sq::TimezoneInfo::Tz => key("timestamptz"),
            _ => key("timestamp"),
        },
        Interval { .. } => key("interval"),
        JSON => key("json"),
        JSONB => key("jsonb"),
        Bytea => key("bytea"),
        Bit(_) => key("bit"),
        BitVarying(_) | VarBit(_) => key("varbit"),
        TsVector => key("tsvector"),
        TsQuery => key("tsquery"),
        Regclass => key("regclass"),
        GeometricType(g) => key(geometric_key(*g)),
        Custom(name, _) => (custom_key(name), None),
        other => (other.to_string().to_ascii_lowercase(), None),
    }
}

fn char_len(l: &Option<sq::CharacterLength>) -> Option<u64> {
    match l {
        Some(sq::CharacterLength::IntegerLength { length, .. }) => Some(*length),
        Some(sq::CharacterLength::Max) | None => None,
    }
}

fn geometric_key(g: sq::GeometricTypeKind) -> &'static str {
    match g {
        sq::GeometricTypeKind::Point => "point",
        sq::GeometricTypeKind::Line => "line",
        sq::GeometricTypeKind::LineSegment => "lseg",
        sq::GeometricTypeKind::GeometricBox => "box",
        sq::GeometricTypeKind::GeometricPath => "path",
        sq::GeometricTypeKind::Polygon => "polygon",
        sq::GeometricTypeKind::Circle => "circle",
    }
}

fn custom_key(name: &sq::ObjectName) -> String {
    match name.0.last().and_then(|part| part.as_ident()) {
        // The quoted one-byte `"char"` type is distinct from char(1)/bpchar.
        Some(id) if id.quote_style == Some('"') && id.value == "char" => "pgchar".to_string(),
        Some(id) => ident_key(id),
        None => name.to_string().to_ascii_lowercase(),
    }
}

/// sqlparser 0.62 cannot parse `CREATE UNLOGGED TABLE`, and the word changes no column.
pub fn preprocessed(text: &str) -> Cow<'_, str> {
    let mut first = words(text);
    let creates = first.next().is_some_and(|word| is(word, &["create"]));
    let unlogged = creates && first.next().is_some_and(|word| is(word, &["unlogged"]));
    match unlogged.then(|| find_words(text, &["unlogged"]).next()).flatten() {
        Some(start) => Cow::Owned([&text[..start], &text[start + "unlogged".len()..]].concat()),
        None => Cow::Borrowed(text),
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
