use crate::*;

mod findings;

fn src(name: &str, sql: &str) -> SqlSource {
    SqlSource::new(name, sql)
}

/// One migration, with the default configuration.
fn analyze(name: &str, sql: &str) -> Analysis {
    analyze_sources(&[src(name, sql)], &Config::default()).unwrap()
}

#[test]
fn end_to_end_migration_series() {
    let v1 = src(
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
    let v2 = src(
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
    assert!(t.assumed_types.is_empty());
    assert_eq!(t.tier, Tier::Exact);
    assert_eq!(t.natts, 2);
}

#[test]
fn do_block_table_ddl_is_conditional() {
    let sql = "CREATE TABLE t (a bigint NOT NULL);\nDO $$ BEGIN\n IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 't' AND column_name = 'x') THEN\n ALTER TABLE t ADD COLUMN x int;\n END IF;\nEND $$;";
    let analysis = analyze("V1__t.sql", sql);
    let t = &analysis.tables[0];
    assert_eq!(t.natts, 2);
    assert!(t.incomplete);
    assert!(
        analysis.notes.iter().any(|n| n.kind == NoteKind::DoBlockDdl),
        "{:?}",
        analysis.notes
    );
}

#[test]
fn renamed_type_resolves_under_new_name() {
    let sql = "CREATE TYPE subject AS ENUM ('a','b');\nALTER TYPE subject RENAME TO run_subject;\nCREATE TABLE t (s run_subject NOT NULL, id bigint NOT NULL);";
    let analysis = analyze("V1__r.sql", sql);
    let t = &analysis.tables[0];
    assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
    assert!(t.assumed_types.is_empty());
    assert_eq!(t.tier, Tier::Exact);
}

#[test]
fn ignore_marker_waives_do_scanning() {
    let sql = "DO $x$ BEGIN -- rowdiet:ignore\n EXECUTE format('CREATE TABLE p%s PARTITION OF t', i);\nEND $x$;";
    let analysis = analyze("V1__p.sql", sql);
    assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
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
fn unknown_type_assumed_and_teachable() {
    let sql = "CREATE TABLE t (v wat_type(768), id bigint NOT NULL);";
    let analysis = analyze("V1__v.sql", sql);
    let t = &analysis.tables[0];
    assert_eq!(t.assumed_types, vec!["wat_type(768)"]);
    assert!(analysis.notes.iter().any(|n| n.kind == NoteKind::UnknownType));
    let mut config = Config::default();
    config
        .assume
        .insert("wat_type".into(), AssumedKind::Varlena { align: Align::Double });
    let taught = analyze_sources(&[src("V1__v.sql", sql)], &config).unwrap();
    assert!(taught.tables[0].assumed_types.is_empty());
    assert!(taught.notes.is_empty());
}

#[test]
fn pgvector_columns_resolve_verified() {
    let sql = "CREATE TABLE emb (id bigint NOT NULL, v vector(768) NOT NULL);";
    let analysis = analyze("V1__emb.sql", sql);
    let t = &analysis.tables[0];
    assert!(t.assumed_types.is_empty());
    assert!(analysis.notes.is_empty());
    assert_eq!(t.tier, Tier::Estimate);
    assert_eq!(t.avoidable_bytes_per_row, 0.0);
}

#[test]
fn serial_primary_key_table_already_optimal() {
    let sql = "CREATE TABLE s (id bigserial PRIMARY KEY, active boolean NOT NULL);";
    let analysis = analyze("V1__s.sql", sql);
    let t = &analysis.tables[0];
    assert_eq!(t.tier, Tier::Exact);
    assert_eq!(t.avoidable_bytes_per_row, 0.0);
}

/// Guard pins for the protobuf mapping — non-type statements that share a protobuf
/// shape with type DDL must map to Irrelevant, not register phantom types. (Both guards showed
/// up as surviving replace-with-true mutants before these tests.)
mod pgq_guards {
    use crate::extract::DdlOp;
    use crate::extract_pgq;

    #[test]
    fn non_type_define_stmts_are_irrelevant() {
        let ops = extract_pgq::extract("CREATE AGGREGATE sum2 (int) (sfunc = int4pl, stype = int4);").unwrap();
        assert_eq!(ops, vec![DdlOp::Irrelevant]);
        let ops = extract_pgq::extract("CREATE COLLATION nocase (provider = icu, locale = 'und');").unwrap();
        assert_eq!(ops, vec![DdlOp::Irrelevant]);
    }

    #[test]
    fn range_subtype_found_among_other_params() {
        let ops = extract_pgq::extract(
            "CREATE TYPE r8 AS RANGE (subtype_opclass = int8_ops, subtype = int8, collation = \"C\");",
        )
        .unwrap();
        match &ops[..] {
            [
                DdlOp::CreateRange {
                    name,
                    subtype: Some(sub),
                },
            ] => {
                assert_eq!(name.key, "r8");
                assert_eq!(sub.key, "int8");
            }
            other => panic!("unexpected ops: {other:?}"),
        }
    }
}

#[test]
fn float_precision_selects_storage_width() {
    // Postgres: float(1..=24) is float4, float(25..=53) is float8 — a modeling fact, not a
    // display nicety (4 vs 8 bytes, i vs d alignment).
    let sql = "CREATE TABLE f (a float(24) NOT NULL, b float(25) NOT NULL, c float NOT NULL, id bigint NOT NULL);";
    let analysis = analyze("V1__f.sql", sql);
    let kinds: Vec<ColumnKind> = analysis.tables[0].columns.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds[0],
        ColumnKind::Fixed {
            len: 4,
            align: Align::Int
        }
    );
    assert_eq!(
        kinds[1],
        ColumnKind::Fixed {
            len: 8,
            align: Align::Double
        }
    );
    assert_eq!(
        kinds[2],
        ColumnKind::Fixed {
            len: 8,
            align: Align::Double
        }
    );
}

mod pgq_partition_options {
    use super::analyze;

    #[test]
    fn with_options_children_gain_no_phantom_columns() {
        // `(col WITH OPTIONS ...)` arrives from the raw tree as a type-less ColumnDef; it
        // must not become a column of type "unknown".
        let sql = "CREATE TABLE p (flag boolean NOT NULL, id bigint NOT NULL) PARTITION BY RANGE (id);\n\
                   CREATE TABLE c PARTITION OF p (id WITH OPTIONS NOT NULL) FOR VALUES FROM (1) TO (2);";
        let analysis = analyze("V1__p.sql", sql);
        assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
        let child = analysis.tables.iter().find(|t| t.name == "c").unwrap();
        let parent = analysis.tables.iter().find(|t| t.name == "p").unwrap();
        assert_eq!(child.natts, parent.natts, "{child:#?}");
        assert_eq!(child.tier, parent.tier);
        assert!(child.assumed_types.is_empty());
        assert_eq!(child.avoidable_bytes_per_row, parent.avoidable_bytes_per_row);
    }
}

/// Regression pins for the hostile-audit batch (each reproduced pre-fix by the refute pass).
mod audit_fixes {
    use super::analyze;
    use crate::NoteKind;

    #[test]
    fn rename_onto_existing_table_is_loud() {
        let sql = "CREATE TABLE a (x boolean NOT NULL, y bigint NOT NULL);
            CREATE TABLE b (z int NOT NULL);
            ALTER TABLE a RENAME TO b;";
        let analysis = analyze("V1__r.sql", sql);
        assert_eq!(analysis.tables.len(), 1);
        assert!(
            analysis
                .notes
                .iter()
                .any(|n| n.kind == NoteKind::Redefined && n.detail.contains("rename")),
            "{:?}",
            analysis.notes
        );
    }

    #[test]
    fn temporary_tables_are_skipped_with_a_note() {
        let sql = "CREATE TEMPORARY TABLE scratch (a boolean NOT NULL, b bigint NOT NULL);
            CREATE TABLE keep (a bigint NOT NULL);";
        let analysis = analyze("V1__t.sql", sql);
        assert_eq!(analysis.tables.len(), 1);
        assert_eq!(analysis.tables[0].name, "keep");
        assert!(
            analysis.notes.iter().any(|n| n.kind == NoteKind::TempTableSkipped),
            "{:?}",
            analysis.notes
        );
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
    fn assume_type_length_bounds_are_enforced() {
        use crate::catalog::parse_assume_spec;
        assert!(parse_assume_spec("huge=fixed:18446744073709551615:d").is_err());
        assert!(parse_assume_spec("zero=fixed:0:c").is_err());
        assert!(parse_assume_spec("name=fixed:64:c").is_ok());
        assert!(parse_assume_spec("big=fixed:32767:d").is_ok());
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
}

mod audit_fixes_model {
    use super::analyze;

    #[test]
    fn dropped_columns_keep_the_original_width_bitmap() {
        // Verified against live PostgreSQL 17 pageinspect: 10 int4 columns, one dropped —
        // new rows carry t_hoff 32 (23 + 2-byte bitmap for natts=10, MAXALIGNed), so the
        // footprint is 72 and 107 rows fit a page, not the naive 64/120.
        let sql = "CREATE TABLE w (c1 int NOT NULL, c2 int NOT NULL, c3 int NOT NULL, c4 int NOT NULL, c5 int NOT NULL, c6 int NOT NULL, c7 int NOT NULL, c8 int NOT NULL, c9 int NOT NULL, c10 int NOT NULL);
            ALTER TABLE w DROP COLUMN c5;";
        let analysis = analyze("V1__w.sql", sql);
        let t = &analysis.tables[0];
        assert_eq!(t.natts, 9);
        assert_eq!(t.dropped_columns, 1);
        assert_eq!(t.current.footprint, Some(72));
        assert_eq!(t.current.rows_per_page, Some(107));
        assert_eq!(t.avoidable_bytes_per_row, 0.0);
    }

    #[test]
    fn undropped_table_keeps_the_bare_header() {
        let sql = "CREATE TABLE w (c1 int NOT NULL, c2 int NOT NULL, c3 int NOT NULL, c4 int NOT NULL, c5 int NOT NULL, c6 int NOT NULL, c7 int NOT NULL, c8 int NOT NULL, c9 int NOT NULL, c10 int NOT NULL);";
        let analysis = analyze("V1__w.sql", sql);
        let t = &analysis.tables[0];
        assert_eq!(t.dropped_columns, 0);
        assert_eq!(t.current.footprint, Some(64));
        assert_eq!(t.current.rows_per_page, Some(120));
    }

    #[test]
    fn drop_shift_does_not_change_avoidable() {
        // The bitmap shift applies to current and suggested equally; the reorder delta must
        // survive a drop untouched.
        let sql = "CREATE TABLE m (a int NOT NULL, b bigint NOT NULL, c int NOT NULL, d bigint NOT NULL, e int NOT NULL, f int NOT NULL, g int NOT NULL, h int NOT NULL, i int NOT NULL);
            ALTER TABLE m DROP COLUMN e;";
        let analysis = analyze("V1__m.sql", sql);
        let t = &analysis.tables[0];
        assert_eq!(t.dropped_columns, 1);
        assert_eq!(t.avoidable_bytes_per_row, 8.0);
    }

    #[test]
    fn partitions_and_copies_have_no_dropped_slots() {
        let sql = "CREATE TABLE s (a bigint NOT NULL, junk int, b int NOT NULL, c int NOT NULL, d int NOT NULL,
                e int NOT NULL, f int NOT NULL, g int NOT NULL, h int NOT NULL) PARTITION BY RANGE (a);
            ALTER TABLE s DROP COLUMN junk;
            CREATE TABLE copy (LIKE s);
            CREATE TABLE part PARTITION OF s FOR VALUES FROM (1) TO (2);";
        let analysis = analyze("V1__s.sql", sql);
        let sizes: Vec<_> = analysis
            .tables
            .iter()
            .map(|t| (t.name.as_str(), t.dropped_columns, t.current.footprint.unwrap()))
            .collect();
        // The ninth attribute makes the null bitmap of `s` outgrow its header.
        assert_eq!(sizes, [("s", 1, 72), ("copy", 0, 64), ("part", 0, 64)]);
    }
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
    fn same_named_tables_in_different_schemas_are_distinct() {
        // The jvm-session reproducer: pre-fix these collided on the unqualified fold key and
        // the first relation vanished with only a redefined note.
        let sql = "CREATE SCHEMA a;\nCREATE SCHEMA b;\n\
                   CREATE TABLE a.things (flag boolean NOT NULL, id bigint NOT NULL);\n\
                   CREATE TABLE b.things (id bigint NOT NULL);";
        let analysis = analyze("V1__s.sql", sql);
        assert_eq!(analysis.tables.len(), 2, "{:#?}", analysis.tables);
        assert_eq!(analysis.tables[0].name, "a.things");
        assert_eq!(analysis.tables[1].name, "b.things");
        assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
        assert_ne!(analysis.tables[0].current.padding, analysis.tables[1].current.padding);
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

    #[test]
    fn qualified_alters_fold_onto_qualified_creates() {
        let sql = "CREATE TABLE app.users (flag boolean NOT NULL, id bigint NOT NULL);\n\
                   ALTER TABLE app.users ADD COLUMN n int NOT NULL;";
        let analysis = analyze("V1__q.sql", sql);
        assert_eq!(analysis.tables[0].name, "app.users");
        assert_eq!(analysis.tables[0].natts, 3);
        assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
    }
}

mod postaudit_pins {
    use super::analyze;
    use crate::NoteKind;

    #[test]
    fn self_rename_keeps_the_table() {
        // ALTER TABLE a RENAME TO A folds onto the same key; the collision guard must not
        // treat it as replacing an existing table (a mutated guard deleted the table).
        let sql = "CREATE TABLE a (flag boolean NOT NULL, id bigint NOT NULL);\nALTER TABLE a RENAME TO A;";
        let analysis = analyze("V1__a.sql", sql);
        assert_eq!(analysis.tables.len(), 1);
        assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
    }

    #[test]
    fn drop_bitmap_boundary_at_nine_original_columns() {
        // live 8 + dropped 1 = 9 original attributes: bitmap pushes t_hoff 24 -> 32. A wrong
        // combination (multiplying instead of adding the counts) lands back under the
        // 8-attribute boundary and reports 56.
        let cols: String = (1..=9).map(|i| format!("c{i} int NOT NULL, ")).collect();
        let sql = format!(
            "CREATE TABLE w ({}); ALTER TABLE w DROP COLUMN c9;",
            cols.trim_end_matches(", ")
        );
        let analysis = analyze("V1__w.sql", &sql);
        let t = &analysis.tables[0];
        assert_eq!(t.natts, 8);
        assert_eq!(t.dropped_columns, 1);
        assert_eq!(t.current.footprint, Some(64));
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
    assert_eq!(
        analysis
            .notes
            .iter()
            .filter(|n| n.kind == NoteKind::DuplicateColumn)
            .count(),
        1,
        "{:?}",
        analysis.notes
    );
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

#[test]
fn like_expands_from_a_known_same_run_source() {
    // Plain `(LIKE s)` copies s's columns verbatim, so the copy carries s's exact layout instead
    // of landing incomplete.
    let a = analyze(
        "V1.sql",
        "CREATE TABLE s (a int NOT NULL, b bigint NOT NULL, c int NOT NULL, d bigint NOT NULL);
             CREATE TABLE cp (LIKE s);",
    );
    let s = a.tables.iter().find(|t| t.name == "s").unwrap();
    let cp = a.tables.iter().find(|t| t.name == "cp").unwrap();
    assert!(!cp.incomplete, "a LIKE of a known table expands");
    assert_eq!(cp.natts, 4);
    assert_eq!(cp.columns, s.columns);
    assert_eq!(cp.avoidable_bytes_per_row, s.avoidable_bytes_per_row);
    assert_eq!(cp.avoidable_bytes_per_row, 8.0);
    assert!(a.notes.is_empty(), "{:#?}", a.notes);
}

#[test]
fn incomplete_table_reports_unknown() {
    // A LIKE of a table not in the analyzed set cannot be expanded.
    let a = analyze("V1.sql", "CREATE TABLE c (LIKE nowhere);");
    let c = &a.tables[0];
    assert!(c.incomplete);
    assert_eq!(c.tier, layout::Tier::Unknown);
    assert_eq!(c.current.footprint, None);
    assert_eq!(c.avoidable_bytes_per_row, 0.0);
    // INHERITS of an unknown parent is the same class — the unknown/incomplete path must be
    // exercised by a fixture, since a corpus where every LIKE expands never reaches it.
    let inh = analyze("V3.sql", "CREATE TABLE k () INHERITS (unknown_parent);");
    assert!(inh.tables[0].incomplete);
    assert_eq!(inh.tables[0].tier, layout::Tier::Unknown);
    // A genuinely empty but complete table stays exact — the fix keys on incompleteness, not natts.
    let empty = analyze("V2.sql", "CREATE TABLE e ();");
    assert!(!empty.tables[0].incomplete);
    assert_eq!(empty.tables[0].tier, layout::Tier::Exact);
}
