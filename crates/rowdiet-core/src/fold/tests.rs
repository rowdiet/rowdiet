use super::*;
use crate::layout::{Align, ColumnKind};
use crate::{extract, extract_pgq};
use std::collections::BTreeMap;

fn origin(line: u32) -> Origin {
    Origin {
        source: "test.sql".into(),
        line,
    }
}

fn folded(statements: &[&str]) -> (Vec<FoldedTable>, Vec<Note>) {
    let mut folder = Folder::new(BTreeMap::new());
    for (i, stmt) in statements.iter().enumerate() {
        let o = origin(i as u32 + 1);
        match extract_pgq::extract(stmt) {
            Ok(ops) => folder.apply(ops, &o, false),
            Err(e) => folder.skipped(&o, &e, extract::sniff(stmt), false),
        }
    }
    let folded = folder.finish();
    (folded.tables, folded.notes)
}

fn names(tables: &[FoldedTable]) -> Vec<&str> {
    tables.iter().map(|table| table.key.as_str()).collect()
}

#[test]
fn create_then_adds_append_in_order() {
    let (tables, notes) = folded(&[
        "CREATE TABLE t (a boolean NOT NULL, b bigint NOT NULL)",
        "ALTER TABLE t ADD COLUMN c integer NOT NULL",
        "ALTER TABLE t ADD COLUMN d text",
    ]);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(tables.len(), 1);
    let keys: Vec<&str> = tables[0].columns.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, vec!["a", "b", "c", "d"]);
}

#[test]
fn session_enum_resolves_columns() {
    let (tables, notes) = folded(&[
        "CREATE TYPE status AS ENUM ('a','b')",
        "CREATE TABLE t (s status NOT NULL, id bigint NOT NULL)",
    ]);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(
        tables[0].columns[0].kind,
        ColumnKind::Fixed {
            len: 4,
            align: Align::Int
        }
    );
    assert!(tables[0].columns[0].known_type);
}

#[test]
fn unknown_type_noted_once() {
    let (tables, notes) = folded(&["CREATE TABLE t (a wat_type, b wat_type)"]);
    assert!(!tables[0].columns[0].known_type);
    assert_eq!(notes.iter().filter(|n| n.kind == NoteKind::UnknownType).count(), 1);
}

#[test]
fn alter_unknown_table_notes() {
    let (tables, notes) = folded(&["ALTER TABLE elsewhere ADD COLUMN a int"]);
    assert!(tables.is_empty());
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].kind, NoteKind::AlterUnknownTable);
}

#[test]
fn skipped_create_is_noted_once() {
    let (tables, notes) = folded(&[
        "CREATE TABLE broken (a int nonsense grammar)",
        "ALTER TABLE broken ADD COLUMN a int",
        "ALTER TABLE broken DROP COLUMN b",
        "DROP TABLE broken",
    ]);
    assert!(tables.is_empty());
    let kinds: Vec<NoteKind> = notes.iter().map(|n| n.kind).collect();
    assert_eq!(kinds, [NoteKind::SkippedStatement]);
}

#[test]
fn skipped_statements_that_touch_no_table_leave_no_note() {
    let (_, notes) = folded(&["CREATE FUNCTION f() nonsense", "GRANT nonsense"]);
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn skipped_alter_marks_incomplete() {
    let (tables, notes) = folded(&["CREATE TABLE t (a int)", "ALTER TABLE t nonsense grammar here"]);
    assert!(tables[0].incomplete);
    assert!(notes.iter().any(|n| n.kind == NoteKind::SkippedStatement));
}

#[test]
fn drop_and_rename() {
    let (tables, notes) = folded(&[
        "CREATE TABLE t (a int NOT NULL, b int NOT NULL, c int NOT NULL)",
        "ALTER TABLE t DROP COLUMN b",
        "ALTER TABLE t RENAME COLUMN c TO z",
        "ALTER TABLE t RENAME TO u",
    ]);
    assert_eq!(tables[0].key, "u");
    let keys: Vec<&str> = tables[0].columns.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, vec!["a", "z"]);
    assert!(notes.iter().any(|n| n.kind == NoteKind::DroppedColumn));
}

#[test]
fn set_type_and_not_null_edit_in_place() {
    let (tables, _) = folded(&[
        "CREATE TABLE t (a int, b text)",
        "ALTER TABLE t ALTER COLUMN a TYPE bigint",
        "ALTER TABLE t ALTER COLUMN b SET NOT NULL",
    ]);
    assert_eq!(
        tables[0].columns[0].kind,
        ColumnKind::Fixed {
            len: 8,
            align: Align::Double
        }
    );
    assert!(tables[0].columns[1].not_null);
    assert!(!tables[0].columns[0].not_null);
}

#[test]
fn drop_table_removes() {
    let (tables, notes) = folded(&[
        "CREATE TABLE other (a int)",
        "CREATE TABLE t (a int)",
        "DROP TABLE t",
        "DROP TABLE IF EXISTS never_seen",
    ]);
    assert_eq!(names(&tables), ["other"]);
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn ctas_is_noted_once() {
    let (tables, notes) = folded(&[
        "CREATE TABLE other (a int)",
        "CREATE TABLE snap AS SELECT 1 AS one",
        "ALTER TABLE snap ADD COLUMN extra int",
    ]);
    assert_eq!(names(&tables), ["other"]);
    let kinds: Vec<NoteKind> = notes.iter().map(|n| n.kind).collect();
    assert_eq!(kinds, [NoteKind::CtasSkipped]);
}

#[test]
fn create_takes_over_from_an_earlier_alter() {
    let (tables, notes) = folded(&["ALTER TABLE t ADD COLUMN a int", "CREATE TABLE t (b bigint)"]);
    let keys: Vec<&str> = tables[0].columns.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, ["b"]);
    assert!(!tables[0].incomplete);
    let kinds: Vec<NoteKind> = notes.iter().map(|n| n.kind).collect();
    assert_eq!(kinds, [NoteKind::AlterUnknownTable]);
}

#[test]
fn redefine_replaces_with_note() {
    let (tables, notes) = folded(&[
        "CREATE TABLE other (a int)",
        "CREATE TABLE t (a int)",
        "CREATE TABLE t (b bigint NOT NULL)",
        "CREATE TABLE IF NOT EXISTS t (c text)",
    ]);
    assert_eq!(names(&tables), ["other", "t"]);
    assert_eq!(tables[1].columns[0].key, "b");
    assert_eq!(notes.iter().filter(|n| n.kind == NoteKind::Redefined).count(), 1);
}

#[test]
fn domain_and_range_session_types() {
    let (tables, notes) = folded(&[
        "CREATE DOMAIN code AS char(3)",
        "CREATE TYPE bigrange AS RANGE (SUBTYPE = int8)",
        "CREATE TABLE t (c code, r bigrange)",
    ]);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(
        tables[0].columns[0].kind,
        ColumnKind::Varlena {
            align: Align::Int,
            usual_len: Some(4)
        }
    );
    assert_eq!(
        tables[0].columns[1].kind,
        ColumnKind::Varlena {
            align: Align::Double,
            usual_len: None
        }
    );
}

#[test]
fn partition_child_inherits_parent_columns() {
    let (tables, notes) = folded(&[
        "CREATE TABLE p (flag boolean NOT NULL, id bigint NOT NULL) PARTITION BY RANGE (id)",
        "CREATE TABLE c PARTITION OF p FOR VALUES FROM (1) TO (2)",
    ]);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(tables[1].key, "c");
    assert!(!tables[1].incomplete);
    let keys: Vec<&str> = tables[1].columns.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, vec!["flag", "id"]);
}

#[test]
fn partition_child_with_unknown_parent_is_incomplete() {
    let (tables, notes) = folded(&["CREATE TABLE c PARTITION OF elsewhere FOR VALUES FROM (1) TO (2)"]);
    assert!(tables[0].incomplete);
    assert!(tables[0].columns.is_empty());
    assert_eq!(
        notes.iter().filter(|n| n.kind == NoteKind::IncompleteColumns).count(),
        1
    );
}

#[test]
fn a_copy_of_a_partly_known_table_is_partly_known() {
    for copy in ["CREATE TABLE c PARTITION OF p DEFAULT", "CREATE TABLE c (LIKE p)"] {
        let (tables, _) = folded(&["CREATE TABLE p (a int)", "ALTER TABLE p nonsense grammar here", copy]);
        assert_eq!(names(&tables), ["p", "c"]);
        assert!(tables[1].incomplete, "{copy}");
    }
}

#[test]
fn a_change_to_a_missing_column_is_noted() {
    for change in ["DROP x", "RENAME x TO y", "ALTER x TYPE bigint", "ALTER x SET NOT NULL"] {
        let (_, notes) = folded(&["CREATE TABLE t (a int)", &format!("ALTER TABLE t {change}")]);
        let kinds: Vec<NoteKind> = notes.iter().map(|n| n.kind).collect();
        assert_eq!(kinds, [NoteKind::UnknownColumn], "{change}");
    }
}

#[test]
fn serial_column_is_not_null() {
    let (tables, _) = folded(&["CREATE TABLE t (id bigserial, x int)"]);
    assert!(tables[0].columns[0].not_null);
    assert_eq!(
        tables[0].columns[0].kind,
        ColumnKind::Fixed {
            len: 8,
            align: Align::Double
        }
    );
}

#[test]
fn older_migrations_leave_no_notes() {
    let mut folder = Folder::new(BTreeMap::new());
    for (new, sql) in [
        (false, "CREATE TABLE t (a wat_type, b bigint)"),
        (true, "ALTER TABLE t ADD COLUMN c wat_type"),
    ] {
        folder.start_migration(new);
        folder.apply(extract_pgq::extract(sql).unwrap(), &origin(1), false);
        folder.end_migration();
    }
    let folded = folder.finish();
    assert_eq!((folded.additions.len(), folded.tables[0].columns.len()), (1, 3));
    let kinds: Vec<NoteKind> = folded.notes.iter().map(|n| n.kind).collect();
    assert_eq!(
        kinds,
        [NoteKind::UnknownType],
        "the first use that counts is the new one"
    );
}

#[cfg(feature = "serde")]
#[test]
fn note_kinds_keep_their_names_in_json() {
    for (kind, name) in [
        (NoteKind::SkippedStatement, "skipped_statement"),
        (NoteKind::AlterUnknownTable, "alter_unknown_table"),
        (NoteKind::CtasSkipped, "ctas_skipped"),
        (NoteKind::IncompleteColumns, "incomplete_columns"),
        (NoteKind::DroppedColumn, "dropped_column"),
        (NoteKind::UnknownType, "unknown_type"),
        (NoteKind::Redefined, "redefined"),
        (NoteKind::DuplicateColumn, "duplicate_column"),
        (NoteKind::UnknownColumn, "unknown_column"),
        (NoteKind::DoBlockDdl, "do_block_ddl"),
        (NoteKind::TempTableSkipped, "temp_table_skipped"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), name);
    }
}
