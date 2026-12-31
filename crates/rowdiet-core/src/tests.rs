use crate::*;

mod findings;

/// One migration, with the default configuration.
pub(crate) fn analyze(name: &str, sql: &str) -> Analysis {
    analyze_sources(&[SqlSource::new(name, sql)], &Config::default()).unwrap()
}

pub(crate) fn kinds(notes: &[Note]) -> Vec<NoteKind> {
    notes.iter().map(|note| note.kind).collect()
}

#[test]
fn end_to_end_migration_series() {
    let v1 = SqlSource::new(
        "V1__init.sql",
        r"
        CREATE TYPE order_status AS ENUM ('new', 'paid');
        CREATE TABLE orders (
            flag boolean NOT NULL,
            id bigint PRIMARY KEY,
            status order_status NOT NULL,
            note text
        );
        DO $$ BEGIN RAISE NOTICE 'hi'; END $$;
        ",
    );
    let v2 = SqlSource::new(
        "V2__add_cols.sql",
        "ALTER TABLE orders ADD COLUMN created_at timestamptz NOT NULL, ADD COLUMN meta jsonb;",
    );
    let analysis = analyze_sources(&[v1, v2], &Config::default()).unwrap();
    assert_eq!(analysis.tables.len(), 1);
    let t = &analysis.tables[0];
    assert_eq!(t.natts, 6);
    assert_eq!(t.tier, Tier::Estimate);
    assert_eq!(t.current.padding, 14.0);
    assert_eq!(t.suggested.padding, 3.5);
    assert_eq!(t.avoidable_bytes_per_row, 10.5);
    assert_eq!(
        t.suggested_order,
        vec!["id", "created_at", "status", "flag", "note", "meta"]
    );
    assert!(
        analysis.notes.is_empty(),
        "DML-only DO blocks are silent now: {:?}",
        analysis.notes
    );
}

#[test]
fn do_block_enum_guard_resolves_types() {
    let sql = "DO $$ BEGIN\n CREATE TYPE mood AS ENUM ('ok','bad');\nEXCEPTION WHEN duplicate_object THEN null;\nEND $$;\nCREATE TABLE t (m mood NOT NULL, id bigint NOT NULL);";
    let analysis = analyze("V1__m.sql", sql);
    let t = &analysis.tables[0];
    assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
    assert_eq!(t.tier, Tier::Exact);
    assert_eq!(t.natts, 2);
}

#[test]
fn renamed_type_resolves_under_new_name() {
    let sql = "CREATE TYPE subject AS ENUM ('a','b');\nALTER TYPE subject RENAME TO run_subject;\nCREATE TABLE t (s run_subject NOT NULL, id bigint NOT NULL);";
    let analysis = analyze("V1__r.sql", sql);
    let t = &analysis.tables[0];
    assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
    assert_eq!(t.tier, Tier::Exact);
}

#[test]
fn exact_tier_footprint_and_rows_per_page() {
    let sql = "CREATE TABLE m (a int NOT NULL, b bigint NOT NULL, c int NOT NULL, d bigint NOT NULL);";
    let analysis = analyze("V1__m.sql", sql);
    let t = &analysis.tables[0];
    assert_eq!(t.tier, Tier::Exact);
    assert_eq!(t.current.footprint, Some(56));
    assert_eq!(t.suggested.footprint, Some(48));
    assert_eq!(t.avoidable_bytes_per_row, 8.0);
    assert_eq!(t.current.rows_per_page, Some(136));
    assert_eq!(t.suggested.rows_per_page, Some(157));
}

#[test]
fn ignore_marker_flags_table() {
    let sql = "CREATE TABLE noisy ( -- rowdiet:ignore\n a boolean, b bigint);";
    let analysis = analyze("V1__n.sql", sql);
    assert!(analysis.tables[0].ignored);
}

#[test]
fn rename_onto_existing_table_is_loud() {
    let sql = "CREATE TABLE a (x boolean NOT NULL, y bigint NOT NULL);
        CREATE TABLE b (z int NOT NULL);
        ALTER TABLE a RENAME TO b;";
    let analysis = analyze("V1__r.sql", sql);
    assert_eq!(analysis.tables.len(), 1);
    assert_eq!(kinds(&analysis.notes), [NoteKind::Redefined]);
    assert!(analysis.notes[0].detail.starts_with("rename of a to b"));
}

#[test]
fn suggested_stats_match_the_suggested_order() {
    // The end of the row takes the padding anyway, so both the order AND the stats must
    // describe the current layout.
    let sql = "CREATE TABLE t (flag boolean NOT NULL, a bigint NOT NULL, b timestamptz NOT NULL);";
    let analysis = analyze("V1__t.sql", sql);
    let t = &analysis.tables[0];
    assert_eq!(t.avoidable_bytes_per_row, 0.0);
    assert_eq!(t.current.padding, 7.0);
    assert_eq!(t.suggested, t.current);
    assert_eq!(t.suggested_order, ["flag", "a", "b"]);
}

#[test]
fn skipped_qualified_quoted_target_still_flags_the_table() {
    // No parser reads `ADD woops`, and the note still has the whole quoted name.
    let sql = r#"CREATE TABLE myschema."My Table" (a bigint NOT NULL);
        ALTER TABLE myschema."My Table" ADD COLUMN broken_seq int, ADD woops;"#;
    let analysis = analyze("V1__q.sql", sql);
    let note = &analysis.notes[0];
    assert_eq!(note.kind, NoteKind::SkippedStatement);
    assert!(note.detail.contains("My Table"), "{}", note.detail);
    assert!(analysis.tables[0].incomplete, "{:#?}", analysis.tables);
}

#[test]
fn a_dropped_column_costs_a_null_bitmap() {
    let drop = "ALTER TABLE w DROP COLUMN c5";
    for (columns, drop, header, footprint, rows_per_page) in [
        (10, "", 24, 64, 120),
        // As pageinspect shows it on PostgreSQL 17: a NULL for the lost column in a bitmap for all ten.
        (10, drop, 32, 72, 107),
        (9, drop, 32, 64, 120),
        (8, drop, 24, 56, 136),
    ] {
        let list: Vec<String> = (1..=columns).map(|n| format!("c{n} int NOT NULL")).collect();
        let analysis = analyze("V1.sql", &format!("CREATE TABLE w ({}); {drop}", list.join(", ")));
        let table = &analysis.tables[0];
        let numbers = (table.current.footprint, table.current.rows_per_page);
        assert_eq!(numbers, (Some(footprint), Some(rows_per_page)), "{columns} {drop}");
        assert_eq!(table.header, header, "{columns} {drop}");
        assert_eq!(table.natts, columns - usize::from(!drop.is_empty()));
        assert_eq!(table.avoidable_bytes_per_row, 0.0);
    }
}

#[test]
fn a_copy_has_the_live_columns_of_its_source() {
    let sql = "CREATE TABLE s (a bigint NOT NULL, junk int, b int NOT NULL, c int NOT NULL, d int NOT NULL,
            e int NOT NULL, f int NOT NULL, g int NOT NULL, h int NOT NULL) PARTITION BY RANGE (a);
        ALTER TABLE s DROP COLUMN junk;
        CREATE TABLE copy (LIKE s);
        CREATE TABLE part PARTITION OF s FOR VALUES FROM (1) TO (2);";
    let analysis = analyze("V1__s.sql", sql);
    let [source, copies @ ..] = analysis.tables.as_slice() else {
        panic!("no tables")
    };
    // The ninth attribute makes the null bitmap of `s` outgrow its header.
    assert_eq!((source.header, source.current.footprint), (32, Some(72)));
    let names: Vec<&str> = copies.iter().map(|copy| copy.name.as_str()).collect();
    assert_eq!(names, ["copy", "part"]);
    for copy in copies {
        assert_eq!((copy.incomplete, &copy.columns), (false, &source.columns));
        assert_eq!((copy.header, copy.current.footprint), (24, Some(64)));
    }
    assert_eq!(kinds(&analysis.notes), [NoteKind::DroppedColumn]);
}

#[test]
fn a_table_with_unknown_columns_has_no_numbers() {
    for definition in [
        "(LIKE nowhere)",
        "() INHERITS (nowhere)",
        "PARTITION OF nowhere DEFAULT",
    ] {
        let analysis = analyze("V1.sql", &format!("CREATE TABLE t {definition}"));
        let table = &analysis.tables[0];
        assert_eq!((table.incomplete, table.tier), (true, Tier::Unknown), "{definition}");
        let numbers = (table.current.footprint, table.avoidable_bytes_per_row);
        assert_eq!(numbers, (None, 0.0), "{definition}");
        assert_eq!(kinds(&analysis.notes), [NoteKind::IncompleteColumns], "{definition}");
    }
    // It is known that this one has none.
    let empty = analyze("V1.sql", "CREATE TABLE e ();");
    assert_eq!((empty.tables[0].incomplete, empty.tables[0].tier), (false, Tier::Exact));
}

mod schema_qualification {
    use super::analyze;

    #[test]
    fn only_ascii_letters_fold() {
        let sql =
            "CREATE TABLE \u{dc}BER_Gr\u{f6}\u{df}e (id int); ALTER TABLE \u{dc}ber_GR\u{f6}\u{df}E ADD COLUMN b int;";
        let analysis = analyze("V1__u.sql", sql);
        let tables: Vec<(&str, usize)> = analysis.tables.iter().map(|t| (t.name.as_str(), t.natts)).collect();
        assert_eq!(tables, [("\u{dc}ber_gr\u{f6}\u{df}e", 2)]);
    }

    #[test]
    fn a_renamed_table_stays_in_its_schema() {
        let sql = "CREATE TABLE s.old (a bigint);
            ALTER TABLE s.old RENAME TO new;
            CREATE TABLE new (id bigint, flag boolean);
            ALTER TABLE s.new ADD COLUMN b int, ADD COLUMN c int;
            CREATE TABLE \"Q.x\".\"Old\" (a int);
            ALTER TABLE \"Q.x\".\"Old\" RENAME TO \"New\";
            ALTER TABLE \"Q.x\".\"New\" ADD COLUMN b int, ADD COLUMN c int, ADD COLUMN d int;";
        let analysis = analyze("V1__r.sql", sql);
        let tables: Vec<(&str, usize)> = analysis.tables.iter().map(|t| (t.name.as_str(), t.natts)).collect();
        assert_eq!(tables, [("s.new", 3), ("new", 2), ("Q.x.New", 4)]);
        assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
    }

    #[test]
    fn a_table_without_a_schema_is_in_public() {
        const NAMES: [&str; 4] = ["t", "public.T", "\"t\"", "\"public\".\"t\""];
        for (create, other) in NAMES.iter().flat_map(|create| NAMES.map(|other| (create, other))) {
            let sql = format!(
                "CREATE TABLE {create} (a int); CREATE TABLE app.t (a int);
                 ALTER TABLE {other} ADD b int; CREATE TABLE copy (LIKE {other});
                 ALTER TABLE {other} RENAME TO u; ALTER TABLE u ADD c int;
                 CREATE TABLE {create} (a int); DROP TABLE {other};"
            );
            let analysis = analyze("V1.sql", &sql);
            let tables: Vec<(&str, usize)> = analysis.tables.iter().map(|t| (t.name.as_str(), t.natts)).collect();
            assert_eq!(tables, [("u", 3), ("app.t", 1), ("copy", 2)], "{sql}");
            assert!(analysis.notes.is_empty(), "{sql}: {:?}", analysis.notes);
        }
    }
}

#[test]
fn a_table_behind_too_many_keywords_warns() {
    // Keyword #34 would parse; the cap (32 attempts) must fire first.
    let noise: String = (0..33).map(|i| format!("k{i} create ")).collect();
    let sql = format!("DO $$ BEGIN {noise} create table capx (id int); END $$;");
    let analysis = analyze("V1__cap.sql", &sql);
    assert_eq!(analysis.notes.len(), 1, "{:#?}", analysis.notes);
    assert_eq!(analysis.notes[0].kind, NoteKind::SkippedStatement);
    assert!(analysis.notes[0].detail.contains("capx"), "{:#?}", analysis.notes);
    assert!(analysis.tables.is_empty());
}

#[test]
fn duplicate_column_in_create_is_loud_and_kept_once() {
    let sql = "CREATE TABLE account (
        active boolean NOT NULL,
        id bigint PRIMARY KEY,
        kind smallint NOT NULL,
        kind smallint NOT NULL,
        balance bigint NOT NULL
    );";
    let analysis = analyze("V1__dup.sql", sql);
    let table = &analysis.tables[0];
    assert_eq!(table.natts, 4, "first occurrence kept, duplicate dropped");
    assert!(
        table.incomplete,
        "an unapplyable statement must not model a clean table"
    );
    assert_eq!(kinds(&analysis.notes), [NoteKind::DuplicateColumn]);
    assert!(analysis.findings.is_empty(), "{analysis}");
}

#[test]
fn duplicate_check_follows_identifier_folding() {
    // Unquoted identifiers fold, so KIND duplicates kind; a quoted "KIND" is a distinct column.
    let folded = analyze(
        "V1__f.sql",
        "CREATE TABLE t (kind smallint NOT NULL, KIND smallint NOT NULL);",
    );
    assert_eq!(folded.tables[0].natts, 1);
    assert!(folded.tables[0].incomplete);
    let quoted = analyze(
        "V1__q.sql",
        "CREATE TABLE t (kind smallint NOT NULL, \"KIND\" smallint NOT NULL);",
    );
    assert_eq!(quoted.tables[0].natts, 2, "{:?}", quoted.notes);
    assert!(!quoted.tables[0].incomplete);
    assert!(quoted.notes.is_empty());
}
