//! pg-exact backend: the real PostgreSQL 17 grammar via libpg_query (the `pg_query` crate,
//! pganalyze's Rust binding) → the same [`DdlOp`] vocabulary as the sqlparser backend.
//! Native / wasip1 targets only (C build); everything downstream is backend-agnostic, which
//! makes this both the web-tier parser and the differential oracle for the default backend.
//!
//! Raw-parse-tree facts this mapping relies on: the scanner has already case-folded unquoted
//! identifiers; SQL-standard keyword types arrive catalog-qualified (`pg_catalog.int4`), plain
//! names (uuid, serial, timestamptz) arrive unqualified; the keyword `char` arrives as
//! `pg_catalog.bpchar` with no typmod (meaning char(1)) while a literal `bpchar` arrives
//! unqualified (meaning unlimited).

use crate::catalog::TypeRef;
use crate::extract::{DdlOp, RawColumn, RawName, spelled};
use pg_query::NodeEnum;
use pg_query::protobuf as pb;

/// `text` → its [`DdlOp`]s via the PG17 grammar. No preprocessing needed (unlike the sqlparser
/// backend, this grammar takes `CREATE UNLOGGED TABLE` as-is).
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
    let mut ops = Vec::new();
    for raw in parsed.protobuf.stmts {
        match raw.stmt.and_then(|n| n.node) {
            Some(NodeEnum::CreateSchemaStmt(schema)) => ops.extend(tables_of(schema)),
            Some(node) => ops.extend(map_statement(node)),
            None => {}
        }
    }
    Ok(ops)
}

/// `CREATE SCHEMA app CREATE TABLE t (…) CREATE TABLE u (…)`
fn tables_of(schema: pb::CreateSchemaStmt) -> impl Iterator<Item = DdlOp> {
    let elements = schema.schema_elts.into_iter().filter_map(|element| element.node);
    elements.filter_map(move |element| {
        let NodeEnum::CreateStmt(mut table) = element else {
            return None;
        };
        let name = table.relation.as_mut()?;
        if name.schemaname.is_empty() {
            name.schemaname.clone_from(&schema.schemaname);
        }
        Some(map_create_table(&table))
    })
}

fn map_statement(node: NodeEnum) -> Vec<DdlOp> {
    match node {
        NodeEnum::CreateStmt(cs) => vec![map_create_table(&cs)],
        NodeEnum::AlterTableStmt(at) => map_alter_table(&at),
        NodeEnum::RenameStmt(rs) => map_rename(&rs),
        NodeEnum::CreateEnumStmt(ce) => vec![DdlOp::CreateEnum {
            name: name_from_nodes(&ce.type_name),
        }],
        NodeEnum::CreateRangeStmt(cr) => {
            let subtype = cr.params.iter().find_map(|n| match n.node.as_ref() {
                Some(NodeEnum::DefElem(de)) if de.defname == "subtype" => match de.arg.as_ref()?.node.as_ref() {
                    Some(NodeEnum::TypeName(tn)) => Some(map_type(tn)),
                    _ => None,
                },
                _ => None,
            });
            vec![DdlOp::CreateRange {
                name: name_from_nodes(&cr.type_name),
                subtype,
            }]
        }
        NodeEnum::CompositeTypeStmt(ct) => match &ct.typevar {
            Some(rv) => vec![DdlOp::CreateComposite {
                name: type_rangevar_name(rv),
            }],
            None => vec![DdlOp::Irrelevant],
        },
        NodeEnum::CreateDomainStmt(cd) => match &cd.type_name {
            Some(tn) => vec![DdlOp::CreateDomain {
                name: name_from_nodes(&cd.domainname),
                base: map_type(tn),
            }],
            None => vec![DdlOp::Irrelevant],
        },
        NodeEnum::DropStmt(ds) => map_drop(&ds),
        NodeEnum::CreateTableAsStmt(ctas) => map_ctas(&ctas),
        _ => vec![DdlOp::Irrelevant],
    }
}

fn map_create_table(cs: &pb::CreateStmt) -> DdlOp {
    let name = match &cs.relation {
        Some(rv) => rangevar_name(rv),
        None => return DdlOp::Irrelevant,
    };
    // The grammar reuses inh_relations for the PARTITION OF parent (partbound set) as well as
    // plain INHERITS (no partbound).
    let partition_of = if cs.partbound.is_some() {
        cs.inh_relations.iter().find_map(|n| match n.node.as_ref() {
            Some(NodeEnum::RangeVar(rv)) => Some(rangevar_name(rv)),
            _ => None,
        })
    } else {
        None
    };
    let mut incomplete_columns = cs.of_typename.is_some()
        || (cs.partbound.is_none() && !cs.inh_relations.is_empty())
        || (cs.partbound.is_some() && partition_of.is_none());
    let mut columns = Vec::new();
    let mut pk_columns: Vec<String> = Vec::new();
    let mut like_source = None;
    for elt in cs.table_elts.iter().chain(cs.constraints.iter()) {
        match elt.node.as_ref() {
            // A ColumnDef without a type is not a column: on a partition child the grammar
            // delivers `(col WITH OPTIONS ...)` option specs this way — they constrain
            // inherited columns and are layout-inert. Anywhere else a type-less def is
            // something we do not model, so the table is marked incomplete instead of
            // growing a phantom column of type "unknown".
            Some(NodeEnum::ColumnDef(cd)) if cd.type_name.is_some() => columns.push(map_column(cd)),
            Some(NodeEnum::ColumnDef(_)) => {
                if partition_of.is_none() {
                    incomplete_columns = true;
                }
            }
            Some(NodeEnum::Constraint(c)) => pk_columns.extend(pk_keys(c)),
            Some(NodeEnum::TableLikeClause(tlc)) => {
                incomplete_columns |= like_source.is_some();
                like_source = tlc.relation.as_ref().map(rangevar_name);
            }
            _ => {}
        }
    }
    DdlOp::CreateTable {
        name,
        columns,
        pk_columns,
        if_not_exists: cs.if_not_exists,
        is_ctas: false,
        incomplete_columns,
        temporary: cs.relation.as_ref().is_some_and(|rv| rv.relpersistence == "t"),
        partition_of,
        like_source,
    }
}

fn pk_keys(c: &pb::Constraint) -> Vec<String> {
    if c.contype() == pb::ConstrType::ConstrPrimary {
        c.keys.iter().filter_map(string_node).collect()
    } else {
        Vec::new()
    }
}

fn map_column(cd: &pb::ColumnDef) -> RawColumn {
    let constrained = |types: &[pb::ConstrType]| {
        cd.constraints.iter().any(|n| match n.node.as_ref() {
            Some(NodeEnum::Constraint(c)) => types.contains(&c.contype()),
            _ => false,
        })
    };
    let not_null = constrained(&[
        pb::ConstrType::ConstrNotnull,
        pb::ConstrType::ConstrPrimary,
        pb::ConstrType::ConstrIdentity,
    ]);
    let type_ref = match &cd.type_name {
        Some(tn) => map_type(tn),
        None => TypeRef {
            key: "unknown".into(),
            display: "unknown".into(),
            char_len: None,
            dims: 0,
        },
    };
    RawColumn {
        display: spelled(&cd.colname),
        key: cd.colname.clone(),
        type_ref,
        not_null,
        generated: constrained(&[pb::ConstrType::ConstrGenerated]),
    }
}

fn map_alter_table(at: &pb::AlterTableStmt) -> Vec<DdlOp> {
    if at.objtype() != pb::ObjectType::ObjectTable {
        return vec![DdlOp::Irrelevant];
    }
    let table = match &at.relation {
        Some(rv) => rangevar_name(rv),
        None => return vec![DdlOp::Irrelevant],
    };
    at.cmds
        .iter()
        .flat_map(|n| match n.node.as_ref() {
            Some(NodeEnum::AlterTableCmd(cmd)) => map_alter_cmd(&table, cmd),
            _ => vec![DdlOp::Irrelevant],
        })
        .collect()
}

fn map_alter_cmd(table: &RawName, cmd: &pb::AlterTableCmd) -> Vec<DdlOp> {
    match cmd.subtype() {
        pb::AlterTableType::AtAddColumn => match cmd_column_def(cmd) {
            Some(cd) => vec![DdlOp::AddColumn {
                table: table.clone(),
                column: map_column(cd),
                if_not_exists: cmd.missing_ok,
            }],
            None => vec![DdlOp::Irrelevant],
        },
        pb::AlterTableType::AtDropColumn => {
            vec![DdlOp::DropColumns {
                table: table.clone(),
                columns: vec![cmd.name.clone()],
                if_exists: cmd.missing_ok,
            }]
        }
        pb::AlterTableType::AtAlterColumnType => match cmd_column_def(cmd).and_then(|cd| cd.type_name.as_ref()) {
            Some(tn) => vec![DdlOp::SetColumnType {
                table: table.clone(),
                column: cmd.name.clone(),
                type_ref: map_type(tn),
            }],
            None => vec![DdlOp::Irrelevant],
        },
        pb::AlterTableType::AtSetNotNull => {
            vec![DdlOp::SetNotNull {
                table: table.clone(),
                column: cmd.name.clone(),
                value: true,
            }]
        }
        pb::AlterTableType::AtDropNotNull => {
            vec![DdlOp::SetNotNull {
                table: table.clone(),
                column: cmd.name.clone(),
                value: false,
            }]
        }
        // ADD PRIMARY KEY forces NOT NULL on its columns.
        pb::AlterTableType::AtAddConstraint => match cmd.def.as_ref().and_then(|n| n.node.as_ref()) {
            Some(NodeEnum::Constraint(c)) => pk_keys(c)
                .into_iter()
                .map(|column| DdlOp::SetNotNull {
                    table: table.clone(),
                    column,
                    value: true,
                })
                .collect(),
            _ => vec![DdlOp::Irrelevant],
        },
        _ => vec![DdlOp::Irrelevant],
    }
}

fn cmd_column_def(cmd: &pb::AlterTableCmd) -> Option<&pb::ColumnDef> {
    match cmd.def.as_ref()?.node.as_ref()? {
        NodeEnum::ColumnDef(cd) => Some(cd),
        _ => None,
    }
}

fn map_rename(rs: &pb::RenameStmt) -> Vec<DdlOp> {
    match (rs.rename_type(), &rs.relation) {
        (pb::ObjectType::ObjectColumn, Some(table)) => {
            vec![DdlOp::RenameColumn {
                table: rangevar_name(table),
                old: rs.subname.clone(),
                new: rs.newname.clone(),
            }]
        }
        (pb::ObjectType::ObjectTable, Some(table)) => {
            // The new name comes without a schema, and the table stays in its own.
            let new = pb::RangeVar {
                relname: rs.newname.clone(),
                ..table.clone()
            };
            vec![DdlOp::RenameTable {
                table: rangevar_name(table),
                new: rangevar_name(&new),
            }]
        }
        (pb::ObjectType::ObjectType | pb::ObjectType::ObjectDomain, _) => {
            let Some(NodeEnum::List(name)) = rs.object.as_ref().and_then(|object| object.node.as_ref()) else {
                return vec![DdlOp::Irrelevant];
            };
            let new = RawName {
                display: rs.newname.clone(),
                key: rs.newname.clone(),
            };
            vec![DdlOp::RenameType {
                name: name_from_nodes(&name.items),
                new,
            }]
        }
        _ => vec![DdlOp::Irrelevant],
    }
}

fn map_drop(ds: &pb::DropStmt) -> Vec<DdlOp> {
    match ds.remove_type() {
        pb::ObjectType::ObjectTable => {
            let names = ds.objects.iter().filter_map(dropped_name).collect();
            vec![DdlOp::DropTables {
                names,
                if_exists: ds.missing_ok,
            }]
        }
        pb::ObjectType::ObjectType | pb::ObjectType::ObjectDomain => {
            let names = ds
                .objects
                .iter()
                .filter_map(|n| match n.node.as_ref() {
                    Some(NodeEnum::TypeName(tn)) => {
                        let parts: Vec<&str> = tn.names.iter().filter_map(string_node_ref).collect();
                        let last = parts.last()?;
                        Some(RawName {
                            display: parts.join("."),
                            key: (*last).to_string(),
                        })
                    }
                    _ => None,
                })
                .collect();
            vec![DdlOp::DropTypes { names }]
        }
        _ => vec![DdlOp::Irrelevant],
    }
}

fn map_ctas(ctas: &pb::CreateTableAsStmt) -> Vec<DdlOp> {
    if ctas.objtype() != pb::ObjectType::ObjectTable {
        return vec![DdlOp::Irrelevant];
    }
    match ctas.into.as_ref().and_then(|into| into.rel.as_ref()) {
        Some(rv) => vec![DdlOp::CreateTable {
            name: rangevar_name(rv),
            columns: Vec::new(),
            pk_columns: Vec::new(),
            if_not_exists: ctas.if_not_exists,
            is_ctas: true,
            incomplete_columns: false,
            temporary: rv.relpersistence == "t",
            partition_of: None,
            like_source: None,
        }],
        None => vec![DdlOp::Irrelevant],
    }
}

fn map_type(tn: &pb::TypeName) -> TypeRef {
    let parts: Vec<&str> = tn.names.iter().filter_map(string_node_ref).collect();
    let last = parts.last().copied().unwrap_or("");
    let dims = u8::try_from(tn.array_bounds.len()).unwrap_or(u8::MAX);
    // The catalog name of the quoted one-byte `"char"` type is literally `char`. The keyword `char` is a
    // `bpchar` here, and the grammar gives it the length 1.
    let key = if last == "char" { "pgchar" } else { last }.to_string();
    let has_length = dims == 0 && matches!(key.as_str(), "varchar" | "bpchar");
    let char_len = first_int_typmod(&tn.typmods).filter(|_| has_length);
    let display = render_display(&parts, &tn.typmods, dims);
    TypeRef {
        key,
        display,
        char_len,
        dims,
    }
}

fn first_int_typmod(typmods: &[pb::Node]) -> Option<u64> {
    match typmods.first()?.node.as_ref()? {
        NodeEnum::AConst(ac) => match ac.val.as_ref()? {
            pb::a_const::Val::Ival(i) => u64::try_from(i.ival).ok(),
            _ => None,
        },
        _ => None,
    }
}

fn render_display(parts: &[&str], typmods: &[pb::Node], dims: u8) -> String {
    let parts = match parts {
        ["pg_catalog", name] => &[*name],
        _ => parts,
    };
    let base = parts.iter().map(|part| spelled(part)).collect::<Vec<_>>().join(".");
    let mods: Vec<String> = typmods
        .iter()
        .filter_map(|n| match n.node.as_ref() {
            Some(NodeEnum::AConst(ac)) => match ac.val.as_ref() {
                Some(pb::a_const::Val::Ival(i)) => Some(i.ival.to_string()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let with_mods = if mods.is_empty() {
        base
    } else {
        format!("{}({})", base, mods.join(","))
    };
    format!("{}{}", with_mods, "[]".repeat(dims as usize))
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

/// Type names resolve unqualified in the catalog — last component only.
fn type_rangevar_name(rv: &pb::RangeVar) -> RawName {
    let display = if rv.schemaname.is_empty() {
        rv.relname.clone()
    } else {
        format!("{}.{}", rv.schemaname, rv.relname)
    };
    RawName {
        display,
        key: rv.relname.clone(),
    }
}

fn name_from_nodes(nodes: &[pb::Node]) -> RawName {
    let parts: Vec<&str> = nodes.iter().filter_map(string_node_ref).collect();
    let key = parts.last().copied().unwrap_or("").to_string();
    RawName {
        display: parts.join("."),
        key,
    }
}

fn dropped_name(n: &pb::Node) -> Option<RawName> {
    match n.node.as_ref()? {
        NodeEnum::List(list) => Some(table_name(
            &list.items.iter().filter_map(string_node_ref).collect::<Vec<_>>(),
        )),
        _ => None,
    }
}

fn string_node_ref(n: &pb::Node) -> Option<&str> {
    match n.node.as_ref()? {
        NodeEnum::String(s) => Some(&s.sval),
        _ => None,
    }
}

fn string_node(n: &pb::Node) -> Option<String> {
    string_node_ref(n).map(str::to_string)
}

#[cfg(test)]
mod tests;
