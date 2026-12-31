//! One statement's text → [`DdlOp`]s, with the grammar of PostgreSQL 17 from libpg_query (the
//! `pg_query` crate). The only module that touches its tree.
//!
//! Raw-parse-tree facts this mapping relies on: the scanner has already case-folded unquoted
//! identifiers; SQL-standard keyword types arrive catalog-qualified (`pg_catalog.int4`), plain
//! names (uuid, serial, timestamptz) arrive unqualified; the keyword `char` arrives as
//! `pg_catalog.bpchar` with no typmod (meaning char(1)) while a literal `bpchar` arrives
//! unqualified (meaning unlimited).

use crate::extract::{CreateTable, DdlOp, RawColumn, RawName, TypeRef, spelled};
use pg_query::NodeEnum;
use pg_query::protobuf as pb;

/// `text` → its [`DdlOp`]s.
///
/// # Errors
///
/// libpg_query's parse error message; the analysis loop surfaces it as a skipped-statement note.
pub fn extract(text: &str) -> Result<Vec<DdlOp>, String> {
    let parsed = pg_query::parse(text).map_err(|error| match error.to_string() {
        // The message names each of the hundred levels.
        message if message.ends_with("recursion limit reached") => "it is nested too deeply".to_string(),
        message => message,
    })?;
    let statements = parsed.protobuf.stmts.into_iter().filter_map(|raw| raw.stmt?.node);
    Ok(statements.flat_map(map_statement).collect())
}

/// Empty for a statement without a consequence for the layout, such as an index, a view or a function.
fn map_statement(node: NodeEnum) -> Vec<DdlOp> {
    let op = match &node {
        NodeEnum::CreateSchemaStmt(schema) => return tables_of(schema),
        NodeEnum::AlterTableStmt(at) => return map_alter_table(at),
        NodeEnum::DropStmt(ds) => return map_drop(ds),
        NodeEnum::CreateStmt(cs) => map_create_table(cs),
        NodeEnum::CreateTableAsStmt(ctas) => map_ctas(ctas),
        NodeEnum::RenameStmt(rs) => map_rename(rs),
        NodeEnum::CreateEnumStmt(ce) => type_key(&ce.type_name).map(|name| DdlOp::CreateEnum { name }),
        NodeEnum::CompositeTypeStmt(ct) => ct.typevar.as_ref().map(|name| DdlOp::CreateComposite {
            name: name.relname.clone(),
        }),
        NodeEnum::CreateRangeStmt(cr) => type_key(&cr.type_name).map(|name| DdlOp::CreateRange {
            name,
            subtype: cr.params.iter().find_map(range_subtype),
        }),
        NodeEnum::CreateDomainStmt(cd) => {
            let base = cd.type_name.as_ref().map(map_type);
            type_key(&cd.domainname)
                .zip(base)
                .map(|(name, base)| DdlOp::CreateDomain { name, base })
        }
        _ => None,
    };
    op.into_iter().collect()
}

/// `CREATE SCHEMA app CREATE TABLE t (…) CREATE TABLE u (…)`
fn tables_of(schema: &pb::CreateSchemaStmt) -> Vec<DdlOp> {
    let elements = schema.schema_elts.iter().filter_map(|element| element.node.as_ref());
    let tables = elements.filter_map(|element| {
        let NodeEnum::CreateStmt(table) = element else {
            return None;
        };
        let mut table = table.clone();
        let name = table.relation.as_mut()?;
        if name.schemaname.is_empty() {
            name.schemaname.clone_from(&schema.schemaname);
        }
        map_create_table(&table)
    });
    tables.collect()
}

fn map_create_table(cs: &pb::CreateStmt) -> Option<DdlOp> {
    let relation = cs.relation.as_ref()?;
    let parents = cs.inh_relations.iter().filter_map(|n| match n.node.as_ref()? {
        NodeEnum::RangeVar(rv) => Some(rangevar_name(rv)),
        _ => None,
    });
    // The grammar puts the parent of a partition where INHERITS has its tables.
    let is_partition = cs.partbound.is_some();
    let inherits = !is_partition && !cs.inh_relations.is_empty();
    let mut copied: Vec<RawName> = parents.filter(|_| is_partition).collect();
    let mut columns = Vec::new();
    let mut pk_columns: Vec<String> = Vec::new();
    for elt in &cs.table_elts {
        match elt.node.as_ref() {
            // Without a type it only sets options for a column of the parent, or of the type behind `OF`.
            Some(NodeEnum::ColumnDef(cd)) => columns.extend(map_column(cd)),
            Some(NodeEnum::Constraint(c)) => pk_columns.extend(pk_keys(c)),
            Some(NodeEnum::TableLikeClause(tlc)) => copied.extend(tlc.relation.as_ref().map(rangevar_name)),
            _ => {}
        }
    }
    for column in &mut columns {
        column.not_null |= pk_columns.contains(&column.key);
    }
    let whole = copied.len() == 1 && columns.is_empty();
    Some(DdlOp::CreateTable(CreateTable {
        name: rangevar_name(relation),
        columns,
        if_not_exists: cs.if_not_exists,
        is_ctas: false,
        incomplete_columns: inherits || cs.of_typename.is_some() || (!copied.is_empty() && !whole),
        temporary: is_temporary(relation),
        copy_of: copied.pop().filter(|_| whole),
    }))
}

fn map_ctas(ctas: &pb::CreateTableAsStmt) -> Option<DdlOp> {
    let relation = ctas.into.as_ref()?.rel.as_ref()?;
    (ctas.objtype() == pb::ObjectType::ObjectTable).then(|| {
        DdlOp::CreateTable(CreateTable {
            name: rangevar_name(relation),
            columns: Vec::new(),
            if_not_exists: ctas.if_not_exists,
            is_ctas: true,
            incomplete_columns: false,
            temporary: is_temporary(relation),
            copy_of: None,
        })
    })
}

fn is_temporary(relation: &pb::RangeVar) -> bool {
    relation.relpersistence == "t"
}

fn pk_keys(c: &pb::Constraint) -> Vec<String> {
    if c.contype() == pb::ConstrType::ConstrPrimary {
        c.keys.iter().filter_map(string_node).map(str::to_string).collect()
    } else {
        Vec::new()
    }
}

fn map_column(cd: &pb::ColumnDef) -> Option<RawColumn> {
    const SERIALS: [&str; 6] = ["smallserial", "serial2", "serial", "serial4", "bigserial", "serial8"];
    let type_ref = map_type(cd.type_name.as_ref()?);
    let constrained = |types: &[pb::ConstrType]| {
        cd.constraints.iter().any(|n| match n.node.as_ref() {
            Some(NodeEnum::Constraint(c)) => types.contains(&c.contype()),
            _ => false,
        })
    };
    Some(RawColumn {
        at: usize::try_from(cd.location).unwrap_or_default(),
        display: spelled(&cd.colname),
        key: cd.colname.clone(),
        not_null: SERIALS.contains(&type_ref.display.as_str())
            || constrained(&[
                pb::ConstrType::ConstrNotnull,
                pb::ConstrType::ConstrPrimary,
                pb::ConstrType::ConstrIdentity,
            ]),
        type_ref,
        generated: constrained(&[pb::ConstrType::ConstrGenerated]),
    })
}

fn map_alter_table(at: &pb::AlterTableStmt) -> Vec<DdlOp> {
    let Some(table) = at.relation.as_ref().map(rangevar_name) else {
        return Vec::new();
    };
    // `ALTER INDEX`, `ALTER VIEW` and others have the same node.
    let commands = at.cmds.iter().filter(|_| at.objtype() == pb::ObjectType::ObjectTable);
    commands
        .flat_map(|n| match n.node.as_ref() {
            Some(NodeEnum::AlterTableCmd(cmd)) => map_alter_cmd(&table, cmd),
            _ => Vec::new(),
        })
        .collect()
}

fn map_alter_cmd(table: &RawName, cmd: &pb::AlterTableCmd) -> Vec<DdlOp> {
    let set_not_null = |column: String, value: bool| DdlOp::SetNotNull {
        table: table.clone(),
        column,
        value,
    };
    let definition = cmd.def.as_ref().and_then(|n| n.node.as_ref());
    match (cmd.subtype(), definition) {
        (pb::AlterTableType::AtAddColumn, Some(NodeEnum::ColumnDef(cd))) => map_column(cd)
            .map(|column| DdlOp::AddColumn {
                table: table.clone(),
                column,
                if_not_exists: cmd.missing_ok,
            })
            .into_iter()
            .collect(),
        (pb::AlterTableType::AtDropColumn, _) => vec![DdlOp::DropColumn {
            table: table.clone(),
            column: cmd.name.clone(),
            if_exists: cmd.missing_ok,
        }],
        (pb::AlterTableType::AtAlterColumnType, Some(NodeEnum::ColumnDef(cd))) => cd
            .type_name
            .iter()
            .map(|name| DdlOp::SetColumnType {
                table: table.clone(),
                column: cmd.name.clone(),
                type_ref: map_type(name),
            })
            .collect(),
        (pb::AlterTableType::AtSetNotNull, _) => vec![set_not_null(cmd.name.clone(), true)],
        (pb::AlterTableType::AtDropNotNull, _) => vec![set_not_null(cmd.name.clone(), false)],
        // ADD PRIMARY KEY forces NOT NULL on its columns.
        (pb::AlterTableType::AtAddConstraint, Some(NodeEnum::Constraint(c))) => pk_keys(c)
            .into_iter()
            .map(|column| set_not_null(column, true))
            .collect(),
        _ => Vec::new(),
    }
}

fn map_rename(rs: &pb::RenameStmt) -> Option<DdlOp> {
    match rs.rename_type() {
        pb::ObjectType::ObjectColumn if rs.relation_type() == pb::ObjectType::ObjectTable => {
            Some(DdlOp::RenameColumn {
                table: rangevar_name(rs.relation.as_ref()?),
                old: rs.subname.clone(),
                new: rs.newname.clone(),
            })
        }
        pb::ObjectType::ObjectTable => {
            let table = rs.relation.as_ref()?;
            // The new name comes without a schema, and the table stays in its own.
            let new = pb::RangeVar {
                relname: rs.newname.clone(),
                ..table.clone()
            };
            Some(DdlOp::RenameTable {
                table: rangevar_name(table),
                new: rangevar_name(&new),
            })
        }
        pb::ObjectType::ObjectType | pb::ObjectType::ObjectDomain => match rs.object.as_ref()?.node.as_ref()? {
            NodeEnum::List(name) => Some(DdlOp::RenameType {
                name: type_key(&name.items)?,
                new: rs.newname.clone(),
            }),
            _ => None,
        },
        _ => None,
    }
}

fn map_drop(ds: &pb::DropStmt) -> Vec<DdlOp> {
    let objects = ds.objects.iter().filter_map(|object| object.node.as_ref());
    let drop = |object: &NodeEnum| match (ds.remove_type(), object) {
        (pb::ObjectType::ObjectTable, NodeEnum::List(name)) => Some(DdlOp::DropTable {
            name: table_name(&name.items.iter().filter_map(string_node).collect::<Vec<_>>()),
            if_exists: ds.missing_ok,
        }),
        (pb::ObjectType::ObjectType | pb::ObjectType::ObjectDomain, NodeEnum::TypeName(tn)) => {
            type_key(&tn.names).map(|name| DdlOp::DropType { name })
        }
        _ => None,
    };
    objects.filter_map(drop).collect()
}

fn range_subtype(param: &pb::Node) -> Option<TypeRef> {
    let NodeEnum::DefElem(option) = param.node.as_ref()? else {
        return None;
    };
    match option.arg.as_ref()?.node.as_ref()? {
        NodeEnum::TypeName(tn) if option.defname == "subtype" => Some(map_type(tn)),
        _ => None,
    }
}

fn map_type(tn: &pb::TypeName) -> TypeRef {
    let parts: Vec<&str> = tn.names.iter().filter_map(string_node).collect();
    let parts = match parts.as_slice() {
        ["pg_catalog", name] => &[*name],
        parts => parts,
    };
    let numbers: Vec<i32> = tn.typmods.iter().filter_map(int_node).collect();
    let mut display = parts.iter().map(|part| spelled(part)).collect::<Vec<_>>().join(".");
    if !numbers.is_empty() {
        let numbers: Vec<String> = numbers.iter().map(i32::to_string).collect();
        display += &format!("({})", numbers.join(","));
    }
    TypeRef {
        // The catalog name of the quoted one-byte `"char"` type is literally `char`. The keyword `char` is a
        // `bpchar` here, and the grammar gives it the length 1.
        key: match parts.last() {
            Some(&"char") => "pgchar".to_string(),
            name => name.copied().unwrap_or_default().to_string(),
        },
        display: display + &"[]".repeat(tn.array_bounds.len()),
        char_len: numbers.first().and_then(|&length| u64::try_from(length).ok()),
        is_array: !tn.array_bounds.is_empty(),
    }
}

/// Table identity keeps its qualification (the scanner already folded unquoted parts).
fn rangevar_name(rv: &pb::RangeVar) -> RawName {
    let schema = Some(rv.schemaname.as_str()).filter(|schema| !schema.is_empty());
    table_name(&schema.into_iter().chain([rv.relname.as_str()]).collect::<Vec<_>>())
}

fn table_name(parts: &[&str]) -> RawName {
    let display: Vec<String> = parts.iter().map(|part| spelled(part)).collect();
    RawName {
        display: display.join("."),
        key: parts.join("."),
    }
}

/// The catalog knows types by their names without a schema.
fn type_key(name: &[pb::Node]) -> Option<String> {
    name.last().and_then(string_node).map(str::to_string)
}

fn string_node(n: &pb::Node) -> Option<&str> {
    match n.node.as_ref()? {
        NodeEnum::String(s) => Some(&s.sval),
        _ => None,
    }
}

fn int_node(n: &pb::Node) -> Option<i32> {
    match n.node.as_ref()? {
        NodeEnum::AConst(constant) => match constant.val.as_ref()? {
            pb::a_const::Val::Ival(number) => Some(number.ival),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests;
