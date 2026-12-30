//! What one migration adds to a table, and when that is worth a finding.

use super::BACKENDS;
use crate::{Analysis, Checked, Config, Error, NoteKind, SqlSource, analyze_sources, analyze_sources_with};

/// Columns whose written order costs 8 bytes in a new table.
const WASTEFUL: &str = "a boolean, b bigint, c boolean, d bigint";

/// Checks `V1.sql`, `V2.sql` and so on. Both parsers have to find the same.
fn check_after(after: Option<&str>, migrations: &[&str]) -> Result<Analysis, Error> {
    let sources: Vec<SqlSource> = migrations
        .iter()
        .zip(1..)
        .map(|(sql, version)| SqlSource::new(format!("V{version}.sql"), sql.replace("WASTEFUL", WASTEFUL)))
        .collect();
    let config = Config {
        after: after.map(|version| version.parse().unwrap()),
        ..Config::default()
    };
    let analysis = analyze_sources(&sources, &config);
    let report = |analysis: &Analysis| (findings(analysis), fixes(analysis), notes(analysis));
    for &backend in BACKENDS {
        let other = analyze_sources_with(backend, &sources, &config);
        assert_eq!(other.as_ref().map(report), analysis.as_ref().map(report), "{backend:?}");
    }
    analysis
}

fn check(migrations: &[&str]) -> Analysis {
    check_after(None, migrations).unwrap()
}

/// `place table: order after the edit (bytes saved)`, with a `+` for columns that join an older table.
fn findings(analysis: &Analysis) -> Vec<String> {
    analysis
        .findings
        .iter()
        .map(|finding| {
            let added = if finding.added { "+" } else { "" };
            let order = finding.order.join(" ");
            format!(
                "{} {added}{}: {order} ({})",
                finding.origin, finding.table, finding.bytes_per_row
            )
        })
        .collect()
}

fn fixes(analysis: &Analysis) -> Vec<String> {
    analysis.findings.iter().map(|finding| finding.fix.clone()).collect()
}

fn notes(analysis: &Analysis) -> Vec<String> {
    let notes = analysis.notes.iter();
    notes.map(|note| format!("{} {:?}", note.origin, note.kind)).collect()
}

#[test]
fn a_new_table_is_judged_as_its_migration_leaves_it() {
    let analysis = check(&["CREATE TABLE t (a boolean, b bigint);
         ALTER TABLE t ADD COLUMN c boolean, ADD COLUMN x int;
         ALTER TABLE t DROP COLUMN x, ADD COLUMN d int;
         ALTER TABLE t ALTER COLUMN d TYPE bigint;"]);
    assert_eq!(findings(&analysis), ["V1.sql:1 t: a c b d (8)"]);
    assert_eq!(
        findings(&check(&["CREATE TABLE t (WASTEFUL); ALTER TABLE t DROP COLUMN b;"])),
        [""; 0]
    );
}

#[test]
fn added_columns_are_judged_without_the_older_ones() {
    let analysis = check(&[
        "CREATE TABLE t (id bigint)",
        "ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean, ADD d bigint",
    ]);
    assert_eq!(findings(&analysis), ["V2.sql:1 +t: a c b d (8)"]);
}

#[test]
fn the_older_columns_decide_where_the_added_ones_start() {
    // Behind a boolean an integer in front of the bigint is free; behind a bigint it is not.
    let added = "ALTER TABLE t ADD COLUMN b bigint, ADD COLUMN n int";
    assert_eq!(
        findings(&check(&["CREATE TABLE t (id bigint, a boolean)", added])),
        ["V2.sql:1 +t: n b (8)"]
    );
    assert_eq!(findings(&check(&["CREATE TABLE t (id bigint)", added])), [""; 0]);
    // The older columns can end anywhere, so half of the rows gain 8 bytes.
    assert_eq!(
        findings(&check(&["CREATE TABLE t (id bigint, a text)", added])),
        ["V2.sql:1 +t: n b (4)"]
    );
}

#[test]
fn a_single_added_column_is_always_fine() {
    for ty in [
        "boolean",
        "smallint",
        "int",
        "bigint",
        "uuid",
        "text",
        "timestamptz",
        "jsonb",
        "timetz",
    ] {
        let added = format!("ALTER TABLE t ADD COLUMN x {ty}");
        assert_eq!(
            findings(&check(&["CREATE TABLE t (id bigint, a boolean)", &added])),
            [""; 0],
            "{ty}"
        );
    }
}

#[test]
fn every_migration_is_judged_by_itself() {
    let analysis = check(&[
        "CREATE TABLE t (id bigint, a boolean)",
        "ALTER TABLE t ADD COLUMN b bigint",
        "ALTER TABLE t ADD COLUMN c boolean",
        "ALTER TABLE t ADD COLUMN d bigint",
    ]);
    assert_eq!(findings(&analysis), [""; 0]);
    let checked = Checked {
        migrations: 4,
        tables: 1,
        columns: 3,
    };
    assert_eq!(analysis.checked, checked);
    assert_eq!(
        analysis.tables[0].avoidable_bytes_per_row, 8.0,
        "the table as a whole is wasteful"
    );
}

#[test]
fn alters_of_one_migration_count_together() {
    let analysis = check(&[
        "CREATE TABLE t (id bigint)",
        "ALTER TABLE t ADD COLUMN a boolean;
         ALTER TABLE t ADD COLUMN b bigint;
         ALTER TABLE t ADD COLUMN c boolean;
         ALTER TABLE t ADD COLUMN d bigint;",
    ]);
    assert_eq!(findings(&analysis), ["V2.sql:1 +t: a c b d (8)"]);
}

#[test]
fn findings_come_in_file_order() {
    let analysis = check(&[
        "CREATE TABLE z (WASTEFUL);\nCREATE TABLE b (WASTEFUL);",
        "CREATE TABLE a (WASTEFUL);\nALTER TABLE z ADD e boolean, ADD f bigint, ADD g boolean, ADD h bigint;",
    ]);
    let places: Vec<String> = analysis
        .findings
        .iter()
        .map(|finding| finding.origin.to_string())
        .collect();
    assert_eq!(places, ["V1.sql:1", "V1.sql:2", "V2.sql:1", "V2.sql:2"]);
}

#[test]
fn an_alter_drops_columns_before_it_adds_any() {
    let analysis = check(&[
        "CREATE TABLE t (id bigint, b text)",
        "ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean, ADD d bigint, DROP b",
    ]);
    assert_eq!(findings(&analysis), ["V2.sql:1 +t: a c b d (8)"]);
}

#[test]
fn a_generated_column_stays_behind_what_it_uses() {
    let add = "ALTER TABLE t ADD amount bigint, ADD half int GENERATED ALWAYS AS (amount / 2) STORED";
    let create = "CREATE TABLE t (id uuid, note text)";
    assert_eq!(findings(&check(&[create, add])), [""; 0]);
    let more = format!("{add}, ADD a bigint, ADD b boolean");
    assert_eq!(findings(&check(&[create, &more])), ["V2.sql:1 +t: half b a (8)"]);
    // A CREATE TABLE takes the columns in any order.
    let create = "CREATE TABLE t (id uuid, note text, amount bigint, half int GENERATED ALWAYS AS (amount / 2) STORED)";
    assert_eq!(findings(&check(&[create])), ["V1.sql:1 t: id amount half note (4)"]);
}

mod behind {
    use super::*;

    const CREATE: &str = "CREATE TABLE t (id uuid, name text);";
    const ADD: &str = "ALTER TABLE t ADD a bigint, ADD b text;";

    #[test]
    fn ignored_and_later_columns_can_take_the_gain_away() {
        assert_eq!(findings(&check(&[CREATE, ADD])), ["V2.sql:1 +t: b a (3.5)"]);
        // The boolean needs 8 more bytes when a bigint comes right before it.
        let ignored = format!("{ADD}\n-- rowdiet:ignore\nALTER TABLE t ADD c boolean;");
        assert_eq!(findings(&check(&[CREATE, &ignored])), [""; 0]);
        assert_eq!(findings(&check(&[CREATE, ADD, "ALTER TABLE t ADD c boolean"])), [""; 0]);
    }

    #[test]
    fn new_tables_still_take_columns_to_the_front() {
        let create = "CREATE TABLE t (WASTEFUL)";
        assert_eq!(findings(&check(&[create])), ["V1.sql:1 t: a c b d (8)"]);
        let analysis = check(&[create, "ALTER TABLE t ADD e boolean"]);
        assert_eq!(findings(&analysis), ["V1.sql:1 t: b d a c (16)"]);
        let dropped = check(&[create, "ALTER TABLE t ADD e boolean", "ALTER TABLE t DROP e"]);
        assert_eq!(findings(&dropped), ["V1.sql:1 t: a c b d (8)"]);
    }

    #[test]
    fn change_what_later_migrations_make_of_the_columns() {
        let create = "CREATE TABLE t (a smallint, b bigint, c text)";
        assert_eq!(findings(&check(&[create])), ["V1.sql:1 t: a c b (6)"]);
        let types = "ALTER TABLE t ALTER a TYPE bigint, ALTER b TYPE integer";
        assert_eq!(findings(&check(&[create, types])), [""; 0]);
        for change in [
            "ALTER TABLE t DROP b, ADD d text",
            "ALTER TABLE t DROP c, ADD d bigint",
            "ALTER TABLE t ADD d text; ALTER TABLE t DROP b;",
        ] {
            assert_eq!(findings(&check(&[create, change])), [""; 0], "{change}");
        }
        assert_eq!(
            findings(&check(&["CREATE TABLE t (a smallint, b integer, c text)", types])),
            [""; 0]
        );
    }

    #[test]
    fn a_dropped_column_keeps_its_place() {
        let create = "CREATE TABLE t (WASTEFUL, e boolean)";
        let analysis = check(&[create, "ALTER TABLE t DROP e", "ALTER TABLE t ADD f boolean"]);
        assert_eq!(findings(&analysis), ["V1.sql:1 t: b d a c e (16)"]);
    }

    #[test]
    fn decide_where_the_added_columns_start() {
        let (one, two) = (
            "CREATE TABLE t (id bigint, n int)",
            "ALTER TABLE t ADD a bigint, ADD b int",
        );
        assert_eq!(findings(&check(&[one, two])), ["V2.sql:1 +t: b a (8)"]);
        let change = "ALTER TABLE t ALTER n TYPE bigint";
        assert_eq!(findings(&check(&[one, two, change])), [""; 0]);
        // Nobody knows what stands in front of the columns here.
        let inherits = format!("{one} INHERITS (elsewhere)");
        let analysis = check(&[&inherits, two, change]);
        assert_eq!(findings(&analysis), ["V2.sql:1 +t: b a (4)"]);
        let one = "CREATE TABLE t (flag boolean, note text)";
        assert_eq!(findings(&check(&[one, two])), ["V2.sql:1 +t: b a (4)"]);
        let analysis = check(&[one, two, "ALTER TABLE t DROP note"]);
        assert_eq!(findings(&analysis), ["V2.sql:1 +t: b a (8)"]);
    }

    #[test]
    fn count_even_when_they_cannot_be_read() {
        // What nobody can read may add columns that are aligned to 8.
        let unreadable = "ALTER TABLE t ADD x bigint nonsense";
        for migrations in [
            ["CREATE TABLE t (a smallint, b int, c smallint)", ""],
            [
                "CREATE TABLE t (a boolean, b bigint, c int)",
                "ALTER TABLE t ADD d boolean",
            ],
        ] {
            assert_eq!(findings(&check(&migrations)).len(), 1, "{migrations:?}");
            let analysis = check(&[migrations[0], migrations[1], unreadable]);
            assert_eq!(findings(&analysis), [""; 0], "{migrations:?}");
            assert!(!analysis.is_clean());
        }
    }

    #[test]
    fn never_turn_a_fine_migration_red() {
        // With `c` in the table, the bigint had better come first.
        let create = "CREATE TABLE t (a int, b bigint)";
        assert_eq!(findings(&check(&["CREATE TABLE t (a int, b bigint, c int)"])).len(), 1);
        assert_eq!(findings(&check(&[create, "ALTER TABLE t ADD c int"])), [""; 0]);
        // `d` makes the order of the others right, and they can have run by the time it goes.
        let create = "CREATE TABLE t (a boolean, b integer, c text)";
        let (add, drop) = ("ALTER TABLE t ADD d bigint", "ALTER TABLE t DROP d");
        assert_eq!(findings(&check(&[create])), ["V1.sql:1 t: a c b (3)"]);
        assert_eq!(findings(&check(&[create, add])), [""; 0]);
        assert_eq!(findings(&check(&[create, add, drop])), [""; 0]);
    }
}

#[test]
fn a_source_that_is_no_text_is_an_error() {
    let utf16 = check_after(None, &["", "C\0R\0E\0A\0T\0E\0"]);
    assert_eq!(utf16.unwrap_err().to_string(), "V2.sql is no UTF-8 text");
}

mod after {
    use super::*;

    #[test]
    fn older_migrations_only_shape_the_tables() {
        let migrations = [
            "CREATE TYPE mood AS ENUM ('ok'); CREATE TABLE old (WASTEFUL); CREATE TABLE t (id bigint, m mood);",
            "CREATE TABLE new (WASTEFUL);\nALTER TABLE t ADD COLUMN b bigint, ADD COLUMN n mood;",
        ];
        let analysis = check_after(Some("1"), &migrations).unwrap();
        assert_eq!(
            findings(&analysis),
            ["V2.sql:1 new: a c b d (8)", "V2.sql:2 +t: n b (8)"]
        );
        assert_eq!((analysis.checked.migrations, analysis.tables.len()), (1, 3));
    }

    #[test]
    fn the_newest_version_checks_nothing() {
        let analysis = check_after(
            Some("V2__x.sql"),
            &["CREATE TABLE t (WASTEFUL)", "CREATE TABLE u (WASTEFUL)"],
        )
        .unwrap();
        assert_eq!((findings(&analysis).len(), analysis.checked.migrations), (0, 0));
    }

    #[test]
    fn a_start_at_the_newest_finding_or_warning_leaves_all_of_them_out() {
        let wasteful = |table: &str| format!("CREATE TABLE {table} ({WASTEFUL})");
        let sources = [
            SqlSource::new("V2.sql", wasteful("b")),
            SqlSource::new("V1.sql", wasteful("a")),
            SqlSource::new("V10.sql", "CREATE TABLE fine (id bigint)"),
            SqlSource::new("R__x.sql", wasteful("c")),
        ];
        let check = |sources: &[SqlSource], after| {
            let config = Config {
                after,
                ..Config::default()
            };
            analyze_sources(sources, &config).unwrap()
        };
        let start = check(&sources, None).clean_after;
        assert_eq!(start.as_ref().unwrap().to_string(), "2");
        let later = check(&sources, start);
        assert_eq!((later.findings.len(), later.clean_after), (0, None));
        assert_eq!(check(&sources[2..], None).clean_after, None);
        for (sql, warnings) in [
            ("CREATE TABLE d (a int) nonsense", 1),
            ("CREATE TABLE d (a wat_type)", 1),
            ("DROP TABLE elsewhere", 0),
        ] {
            let mut sources = sources.to_vec();
            sources.push(SqlSource::new("V3.sql", "CREATE TABLE e (a wat_type)"));
            sources.push(SqlSource::new("V4.sql", sql));
            let first = check(&sources, None);
            assert_eq!(
                first.clean_after.as_ref().unwrap().to_string(),
                (3 + warnings).to_string(),
                "{sql}"
            );
            let later = check(&sources, first.clean_after);
            assert_eq!((later.is_clean(), later.clean_after), (true, None), "{sql}");
        }
        // One start cannot serve two folders that number their files the same way.
        let two_folders = [
            SqlSource::new("one/V1.sql", wasteful("a")),
            SqlSource::new("two/V1.sql", wasteful("b")),
        ];
        let clash = check(&two_folders, None);
        assert_eq!((clash.findings.len(), clash.clean_after), (2, None));
    }

    #[test]
    fn a_start_that_never_checks_anything_is_an_error() {
        assert_eq!(
            check_after(Some("20240101"), &["", ""]).unwrap_err().to_string(),
            "nothing to check after 20240101, the newest migration is 2"
        );
        assert_eq!(
            check_after(Some("1"), &[]).unwrap_err().to_string(),
            "nothing to check after 1, no migration has a version in its name"
        );
    }

    #[test]
    fn files_without_a_version_are_as_old_as_the_start() {
        let sources = [
            SqlSource::new("schema.sql", format!("CREATE TABLE dumped ({WASTEFUL})")),
            SqlSource::new("V1__a.sql", "ALTER TABLE dumped ADD COLUMN e boolean"),
        ];
        let checked = |after: Option<&str>| {
            let config = Config {
                after: after.map(|version| version.parse().unwrap()),
                ..Config::default()
            };
            let analysis = analyze_sources(&sources, &config).unwrap();
            (findings(&analysis).len(), analysis.checked.migrations)
        };
        assert_eq!(checked(None), (1, 2));
        assert_eq!(checked(Some("0")), (0, 1));
    }

    #[test]
    fn older_migrations_warn_about_nothing() {
        let unreadable = "CREATE TABLE x (a int) nonsense; CREATE TABLE y (a wat_type);";
        assert_eq!(check(&[unreadable, ""]).notes.len(), 2);
        assert_eq!(check_after(Some("1"), &[unreadable, ""]).unwrap().notes, []);
    }
}

mod ignored {
    use super::*;

    #[test]
    fn statements_keep_their_order() {
        assert_eq!(
            findings(&check(&["-- rowdiet:ignore\nCREATE TABLE t (WASTEFUL);"])),
            [""; 0]
        );
        let added = "ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean, ADD d bigint; -- rowdiet:ignore";
        assert_eq!(findings(&check(&["CREATE TABLE t (id bigint)", added])), [""; 0]);
    }

    #[test]
    fn columns_part_the_others() {
        let create = "CREATE TABLE t (WASTEFUL);\n";
        let added = "ALTER TABLE t ADD e boolean, ADD f bigint, ADD g boolean, ADD h bigint;";
        // Only the CREATE is judged, as if the ALTER came in a later migration.
        let analysis = check(&[&format!("{create}-- rowdiet:ignore\n{added}")]);
        assert_eq!(findings(&analysis), ["V1.sql:1 t: b d a c (16)"]);
        // Only the ALTER is judged, behind the columns of the CREATE.
        let analysis = check(&[&format!("-- rowdiet:ignore\n{create}{added}")]);
        assert_eq!(findings(&analysis), ["V1.sql:3 +t: e g f h (8)"]);
    }

    #[test]
    fn statements_warn_about_nothing() {
        let sql = "CREATE TABLE x (a int) nonsense; CREATE TABLE y (a wat_type);";
        assert_eq!(check(&[sql]).notes.len(), 2);
        let ignored =
            "CREATE TABLE x (a int) nonsense; -- rowdiet:ignore\nCREATE TABLE y (a wat_type); -- rowdiet:ignore";
        assert_eq!(check(&[ignored]).notes, []);
    }

    #[test]
    fn statements_end_the_silence() {
        let analysis = check(&["CREATE TABLE a (WASTEFUL); -- rowdiet:ignore\nCREATE TABLE b (x int) nonsense;"]);
        assert_eq!(analysis.notes[0].kind, NoteKind::SkippedStatement);
    }
}

mod dropped_and_renamed {
    use super::*;

    #[test]
    fn a_later_drop_of_columns_can_change_a_finding_but_never_ends_it() {
        let (create, add) = (
            "CREATE TABLE t (id bigint, n int)",
            "ALTER TABLE t ADD a bigint, ADD b int, ADD c bigint",
        );
        let found = ["V2.sql:1 +t: b a c (8)"];
        assert_eq!(findings(&check(&[create, add])), found);
        for undo in [
            "ALTER TABLE t DROP a, DROP b, DROP c",
            "ALTER TABLE t DROP c; ALTER TABLE t DROP b; ALTER TABLE t DROP a;",
            "ALTER TABLE t DROP n",
            "DO $$ BEGIN ALTER TABLE t DROP a, DROP b, DROP c; END $$",
        ] {
            assert_eq!(findings(&check(&[create, add, undo])), found, "{undo}");
            // Another table takes the name, and the next file leaves this one alone.
            let more = [create, add, undo, create, "SELECT 1"];
            assert_eq!(findings(&check(&more)), found, "{undo}");
        }
        assert_eq!(
            findings(&check(&[&format!("{create}; {add}; ALTER TABLE t DROP b;")])),
            [""; 0]
        );
    }

    #[test]
    fn a_drop_ends_only_the_findings_of_its_own_migration() {
        let dropped = check(&["CREATE TABLE t (WASTEFUL)", "DROP TABLE t"]);
        assert_eq!(findings(&dropped), ["V1.sql:1 t: a c b d (8)"]);
        assert_eq!(dropped.tables, []);
        assert_eq!(findings(&check(&["CREATE TABLE t (WASTEFUL); DROP TABLE t;"])), [""; 0]);
        let again = check(&["CREATE TABLE t (WASTEFUL)", "DROP TABLE t; CREATE TABLE t (WASTEFUL);"]);
        assert_eq!(findings(&again), ["V1.sql:1 t: a c b d (8)", "V2.sql:1 t: a c b d (8)"]);
    }

    #[test]
    fn a_name_that_two_modules_use_is_judged_twice() {
        let analysis = check(&["CREATE TABLE t (WASTEFUL)", "CREATE TABLE t (WASTEFUL)"]);
        assert_eq!(findings(&analysis).len(), 2);
        let two_schemas = "CREATE TABLE a (WASTEFUL);
            SET search_path = sales; CREATE TABLE t (WASTEFUL);
            SET search_path = billing; CREATE TABLE t (id bigint);";
        let finding = |line, table| format!("V1.sql:{line} {table}: a c b d (8)");
        assert_eq!(findings(&check(&[two_schemas])), [finding(1, "a"), finding(2, "t")]);
    }

    #[test]
    fn a_table_goes_by_the_name_its_migration_leaves() {
        let swap = "CREATE TABLE t_new (WASTEFUL);\nDROP TABLE t;\nALTER TABLE t_new RENAME TO t;";
        let analysis = check(&["CREATE TABLE t (id bigint)", swap, "ALTER TABLE t RENAME TO u"]);
        assert_eq!(findings(&analysis), ["V2.sql:1 t: a c b d (8)"]);
    }

    #[test]
    fn a_name_that_was_free_already_ends_no_finding() {
        // The files drop the first `t` in a way that rowdiet does not see.
        let sql = "CREATE TABLE t (WASTEFUL);\nCREATE TABLE u (id bigint);\nALTER TABLE u RENAME TO t;";
        assert_eq!(findings(&check(&[sql])), ["V1.sql:1 t: a c b d (8)"]);
    }

    #[test]
    fn a_rename_of_a_missing_table_changes_nothing() {
        let analysis = check(&["CREATE TABLE t (WASTEFUL); ALTER TABLE IF EXISTS old RENAME TO t;"]);
        assert_eq!(findings(&analysis), ["V1.sql:1 t: a c b d (8)"]);
        assert_eq!(analysis.tables[0].natts, 4);
    }
}

mod partly_known {
    use super::*;

    const ADDED: &str = "ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean, ADD d bigint";

    #[test]
    fn copies_are_the_business_of_their_source() {
        let analysis = check(&["CREATE TABLE s (WASTEFUL) PARTITION BY LIST (a);
             CREATE TABLE copy (LIKE s);
             CREATE TABLE part PARTITION OF s FOR VALUES IN (true);"]);
        assert_eq!(findings(&analysis), ["V1.sql:1 s: a c b d (8)"]);
    }

    #[test]
    fn columns_added_to_a_copy_are_judged() {
        let analysis = check(&[&format!(
            "CREATE TABLE s (id bigint); CREATE TABLE t (LIKE s);\n{ADDED}"
        )]);
        assert_eq!(findings(&analysis), ["V1.sql:2 +t: a c b d (8)"]);
    }

    #[test]
    fn columns_added_behind_unknown_ones_can_start_anywhere() {
        for create in [
            "SELECT 1",
            "CREATE TABLE t (id bigint) nonsense",
            "CREATE TABLE t AS SELECT 1",
            "CREATE TABLE t () INHERITS (elsewhere)",
            "CREATE TABLE t (LIKE elsewhere)",
            "CREATE TABLE t (id bigint); ALTER TABLE t nonsense",
            "CREATE TABLE t (id bigint); DO $$ BEGIN ALTER TABLE t DROP COLUMN id; END $$",
        ] {
            let analysis = check(&[create, ADDED]);
            assert_eq!(findings(&analysis), ["V2.sql:1 +t: a c b d (7)"], "{create}");
        }
    }

    #[test]
    fn the_same_holds_within_one_migration() {
        for create in [
            "CREATE TABLE t (id bigint) nonsense",
            "CREATE TABLE t () INHERITS (elsewhere)",
        ] {
            let analysis = check(&[&format!("{create};\n{ADDED}")]);
            assert_eq!(findings(&analysis), ["V1.sql:2 +t: a c b d (7)"], "{create}");
        }
    }

    #[test]
    fn an_unreadable_change_may_have_added_columns() {
        let change = "ALTER TABLE t nonsense";
        // Only a move to the front is right with any column behind these.
        let analysis = check(&[&format!("CREATE TABLE t (WASTEFUL);\n{change};")]);
        assert_eq!(findings(&analysis), ["V1.sql:1 t: b a c d (8)"]);
        let analysis = check(&["CREATE TABLE t (id bigint)", &format!("{ADDED};\n{change};")]);
        assert_eq!(findings(&analysis), [""; 0]);
        let analysis = check(&["CREATE TABLE t (id bigint)", &format!("{change};\n{ADDED};")]);
        assert_eq!(findings(&analysis), ["V2.sql:2 +t: a c b d (7)"]);
    }

    #[test]
    fn a_dropped_column_hides_no_unreadable_change() {
        let more = "ALTER TABLE t nonsense; ALTER TABLE t ADD x int; ALTER TABLE t ADD d bigint; ALTER TABLE t DROP x;";
        let analysis = check(&[&format!("CREATE TABLE t (a boolean, b integer, c boolean); {more}")]);
        assert_eq!(findings(&analysis), [""; 0]);
        let more = "ALTER TABLE t DROP x; ALTER TABLE t ADD a boolean; ALTER TABLE t nonsense;
                    ALTER TABLE t ADD b bigint, ADD c boolean;";
        let analysis = check(&["CREATE TABLE t (id bigint, x int)", more]);
        assert_eq!(findings(&analysis), ["V2.sql:2 +t: c b (7)"]);
    }

    #[test]
    fn an_ignored_change_that_cannot_be_read_still_counts() {
        let create = "CREATE TABLE t (id bigint, a boolean);\nALTER TABLE t ADD x int nonsense; -- rowdiet:ignore";
        let analysis = check(&[create, "ALTER TABLE t ADD b bigint, ADD n int"]);
        assert_eq!(
            (findings(&analysis), analysis.notes.len()),
            (vec!["V2.sql:1 +t: n b (4)".to_string()], 0)
        );
    }

    #[test]
    fn inherited_columns_hide_the_order_of_the_own_ones() {
        let analysis = check(&["CREATE TABLE p (id bigint); CREATE TABLE t (WASTEFUL) INHERITS (p);"]);
        assert_eq!(findings(&analysis), [""; 0]);
        let table = &analysis.tables[1];
        assert_eq!(
            (table.suggested_order.join(" "), table.avoidable_bytes_per_row),
            ("a b c d".to_string(), 0.0)
        );
    }
}

mod temporary_tables {
    use super::*;

    #[test]
    fn are_left_alone() {
        for (create, t) in [
            ("CREATE TEMP TABLE t (id bigint)", "t"),
            ("CREATE TEMP TABLE t AS SELECT 1 AS id", "t"),
            ("CREATE TABLE pg_temp.t (WASTEFUL)", "pg_temp.t"),
        ] {
            let add = "ADD e boolean, ADD f bigint, ADD g boolean, ADD h bigint";
            for drop in [String::new(), format!("DROP TABLE {t};")] {
                let analysis = check(&[&format!("{create}; ALTER TABLE {t} {add}; {drop}")]);
                let kinds: Vec<NoteKind> = analysis.notes.iter().map(|note| note.kind).collect();
                assert_eq!((findings(&analysis).len(), analysis.tables.len()), (0, 0), "{create}");
                assert_eq!(kinds, [NoteKind::TempTableSkipped], "{create}");
            }
        }
    }

    #[test]
    fn leave_all_other_tables_alone() {
        let analysis = check(&[
            "CREATE TABLE t (id bigint)",
            "CREATE TEMP TABLE x (id bigint); ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean, ADD d bigint;",
        ]);
        assert_eq!(findings(&analysis), ["V2.sql:1 +t: a c b d (8)"]);
        let analysis = check(&["CREATE TEMP TABLE t (id bigint); CREATE TABLE t (WASTEFUL);"]);
        assert_eq!(findings(&analysis), ["V1.sql:1 t: a c b d (8)"]);
    }

    #[test]
    fn stay_temporary_under_a_new_name() {
        let analysis = check(&["CREATE TEMP TABLE t (WASTEFUL); ALTER TABLE t RENAME TO u;"]);
        let kinds: Vec<NoteKind> = analysis.notes.iter().map(|note| note.kind).collect();
        assert_eq!((findings(&analysis).len(), analysis.tables.len()), (0, 0));
        assert_eq!(kinds, [NoteKind::TempTableSkipped]);
    }

    #[test]
    fn can_change_in_ways_that_nothing_reads() {
        for change in [
            "ALTER TABLE t nonsense",
            "DO $$ BEGIN ALTER TABLE t ADD x int; EXECUTE 'ALTER TABLE t ADD y int'; END $$",
        ] {
            let analysis = check(&[
                "CREATE TABLE t (id bigint)",
                &format!("CREATE TEMP TABLE t (x int); {change};"),
            ]);
            let kinds: Vec<NoteKind> = analysis.notes.iter().map(|note| note.kind).collect();
            assert_eq!(kinds, [NoteKind::TempTableSkipped], "{change}");
            assert_eq!((analysis.tables[0].natts, analysis.tables[0].incomplete), (1, false));
        }
        let analysis = check(&[
            "CREATE TABLE t (id bigint)",
            "CREATE TEMP TABLE t (x int, y int); CREATE TABLE u (LIKE t);",
        ]);
        assert!(analysis.tables[1].incomplete);
    }

    #[test]
    fn hide_a_table_of_the_same_name_until_they_are_gone() {
        let columns = |migrations: &[&str]| -> usize { check(migrations).tables[0].natts };
        let create = "CREATE TABLE t (id bigint)";
        let temporary = "CREATE TEMP TABLE t AS SELECT * FROM t; ALTER TABLE t ADD x int;";
        let add = "ALTER TABLE t ADD y int, ADD z int;";
        assert_eq!(columns(&[create, temporary]), 1);
        assert_eq!(columns(&[create, &format!("{temporary} DROP TABLE t; {add}")]), 3);
        assert_eq!(columns(&[create, temporary, add]), 3);
        assert_eq!(
            columns(&[create, &format!("{temporary} ALTER TABLE public.t ADD y int;")]),
            2
        );
    }
}

mod do_blocks {
    use super::*;

    fn guarded(statements: &str) -> String {
        format!("DO $$ BEGIN\nIF NOT EXISTS (SELECT 1) THEN\n{statements}\nEND IF;\nEND $$;")
    }

    #[test]
    fn a_new_table_is_judged() {
        let block = guarded("CREATE TABLE t (WASTEFUL);");
        for block in [&block, &block.replace("DO", "do")] {
            let analysis = check(&[block]);
            assert_eq!(findings(&analysis), ["V1.sql:3 t: a c b d (8)"]);
            assert!(analysis.tables[0].incomplete);
        }
    }

    #[test]
    fn what_the_block_drops_or_renames_makes_room() {
        for make_room in ["DROP TABLE t;", "ALTER TABLE t RENAME TO t_old;"] {
            let block = guarded(&format!("{make_room}\nCREATE TABLE t (WASTEFUL);"));
            let analysis = check(&["CREATE TABLE t (id bigint)", &block]);
            assert_eq!(findings(&analysis), ["V2.sql:4 t: a c b d (8)"], "{make_room}");
        }
        let block =
            guarded("ALTER TABLE t DROP a;\nALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean, ADD d bigint;");
        let analysis = check(&["CREATE TABLE t (id bigint, a text)", &block]);
        assert_eq!(findings(&analysis), ["V2.sql:4 +t: a c b d (7)"]);
    }

    #[test]
    fn a_table_known_only_by_an_alter_is_still_new() {
        let alter = "ALTER TABLE IF EXISTS t DROP COLUMN IF EXISTS old";
        let analysis = check(&[alter, &guarded("CREATE TABLE t (WASTEFUL);")]);
        assert_eq!(findings(&analysis), ["V2.sql:3 t: a c b d (8)"]);
    }

    #[test]
    fn a_condition_may_use_the_words_of_ddl() {
        let condition = "IF NOT EXISTS (SELECT 1 FROM audit WHERE alter IS NULL) THEN";
        let block = format!("DO $$ BEGIN {condition} CREATE TABLE t (WASTEFUL); END IF; END $$;");
        assert_eq!(findings(&check(&[&block])), ["V1.sql:1 t: a c b d (8)"]);
    }

    #[test]
    fn comments_and_strings_are_no_ddl() {
        for text in [
            "-- CREATE TABLE draft (WASTEFUL);\n",
            "RAISE NOTICE 'CREATE TABLE draft (WASTEFUL)';",
        ] {
            let analysis = check(&[&guarded(&format!("{text} UPDATE account SET active = true;"))]);
            assert_eq!((findings(&analysis).len(), &analysis.notes), (0, &vec![]), "{text}");
        }
    }

    #[test]
    fn what_cannot_be_read_warns() {
        for block in [
            guarded("CREATE TABLE t (id bigint) nonsense;"),
            guarded("ALTER TABLE t ADD COLUMN a boolean nonsense;"),
            "DO 'BEGIN CREATE TABLE t (WASTEFUL); END';".to_string(),
        ] {
            let kinds = |sql: &str| -> Vec<NoteKind> { check(&[sql]).notes.iter().map(|note| note.kind).collect() };
            assert_eq!(kinds(&block), [NoteKind::SkippedStatement], "{block}");
            assert_eq!(kinds(&format!("-- rowdiet:ignore\n{block}")), [], "{block}");
        }
    }

    #[test]
    fn a_byte_order_mark_hides_nothing() {
        let block = guarded("CREATE TABLE t (WASTEFUL);");
        assert_eq!(findings(&check(&[&format!("\u{feff}{block}")])).len(), 1);
    }

    #[test]
    fn columns_with_a_guard_each_are_judged_together() {
        let added: String = ["a boolean", "b bigint", "c boolean", "d bigint"]
            .iter()
            .map(|column| format!("IF NOT EXISTS (SELECT 1) THEN ALTER TABLE t ADD COLUMN {column}; END IF;\n"))
            .collect();
        let analysis = check(&["CREATE TABLE t (id bigint)", &guarded(&added)]);
        assert_eq!(findings(&analysis), ["V2.sql:3 +t: a c b d (7)"]);
    }

    #[test]
    fn what_exists_already_stays_as_it_is() {
        let analysis = check(&[
            "CREATE TABLE t (id bigint, a boolean)",
            &guarded("CREATE TABLE t (WASTEFUL);"),
        ]);
        assert_eq!((findings(&analysis).len(), analysis.tables[0].natts), (0, 2));
        let analysis = check(&[
            "CREATE TABLE t (id bigint, a boolean)",
            &guarded("ALTER TABLE t ADD a boolean;"),
        ]);
        assert_eq!(analysis.tables[0].natts, 2);
        let kinds: Vec<NoteKind> = analysis.notes.iter().map(|note| note.kind).collect();
        assert_eq!(kinds, [NoteKind::DoBlockDdl]);
        let analysis = check(&["CREATE TABLE t (id bigint)", &guarded("ALTER TABLE t DROP gone;")]);
        let kinds: Vec<NoteKind> = analysis.notes.iter().map(|note| note.kind).collect();
        assert_eq!(kinds, [NoteKind::DoBlockDdl]);
    }

    #[test]
    fn a_temporary_table_is_skipped() {
        let analysis = check(&[&guarded(
            "CREATE TEMP TABLE t (id int);\nALTER TABLE t ADD a boolean, ADD b bigint;",
        )]);
        assert!(analysis.tables.is_empty());
        let kinds: Vec<NoteKind> = analysis.notes.iter().map(|note| note.kind).collect();
        assert_eq!(kinds, [NoteKind::TempTableSkipped]);
    }

    #[test]
    fn an_ignore_comment_covers_the_block_or_one_statement_in_it() {
        let two = "CREATE TABLE one (WASTEFUL);\nCREATE TABLE other (WASTEFUL);";
        let analysis = check(&[&format!("-- rowdiet:ignore\n{}", guarded(two))]);
        assert_eq!((findings(&analysis).len(), analysis.notes.len()), (0, 0));
        assert_eq!(analysis.tables.len(), 2);
        let analysis = check(&[&guarded(&two.replacen(";", "; -- rowdiet:ignore", 1))]);
        assert_eq!(findings(&analysis), ["V1.sql:4 other: a c b d (8)"]);
    }

    #[test]
    fn an_ignored_block_still_defines_its_types() {
        let block = guarded("CREATE TYPE mood AS ENUM ('ok');");
        let table = "CREATE TABLE t (m mood, a bigint, n mood, b bigint);";
        let analysis = check(&[&format!("-- rowdiet:ignore\n{block}\n{table}")]);
        assert_eq!(findings(&analysis), ["V1.sql:7 t: m n a b (8)"]);
        assert_eq!(analysis.notes, []);
    }
}

#[test]
fn an_unknown_type_never_costs_a_byte() {
    // isbn13 and ean13 really take 8 bytes with an alignment of 8, so this table has no padding.
    let analysis =
        check(&["CREATE TABLE book (sold boolean, copies int, isbn isbn13, used boolean, stock int, ean ean13)"]);
    assert_eq!(findings(&analysis), [""; 0]);
    assert_eq!(analysis.notes.len(), 2);
    assert!(!analysis.is_clean());
}

#[test]
fn a_domain_is_as_unknown_as_its_type() {
    let analysis = check(&["CREATE DOMAIN price AS money2; CREATE TABLE t (a price);"]);
    assert_eq!(notes(&analysis), ["V1.sql:1 UnknownType"]);
}

#[test]
fn a_new_type_makes_the_column_known() {
    let analysis = check(&["CREATE TABLE t (a money2);", "ALTER TABLE t ALTER a TYPE int;"]);
    assert_eq!(analysis.tables[0].assumed_types, [""; 0]);
}

#[test]
fn a_quoted_keyword_is_a_name() {
    let analysis = check(&["CREATE TABLE t (a boolean, \"like\" bigint, c boolean, d bigint)"]);
    assert_eq!(findings(&analysis), ["V1.sql:1 t: a c like d (8)"]);
}

#[test]
fn a_table_that_cannot_be_read_warns() {
    for sql in [
        "{% if big %}\nCREATE TABLE t (WASTEFUL);",
        "GO\nALTER TABLE t ADD COLUMN a boolean;",
    ] {
        let kinds: Vec<NoteKind> = check(&[sql]).notes.iter().map(|note| note.kind).collect();
        assert_eq!(kinds, [NoteKind::SkippedStatement], "{sql}");
    }
}

#[test]
fn a_type_can_be_described() {
    let described = Config {
        assume: [crate::catalog::parse_assume_spec("tag=fixed:8:d").unwrap()].into(),
        ..Config::default()
    };
    for create in [
        "CREATE TYPE tag (INPUT = tag_in, OUTPUT = tag_out)",
        "CREATE DOMAIN tag AS money2",
        "SELECT 1",
    ] {
        let sql = format!("{create}; CREATE TABLE t (a boolean, b tag, c boolean, d tag);");
        for &backend in BACKENDS {
            let check = |config: &Config| analyze_sources_with(backend, &[SqlSource::new("V1", &sql)], config).unwrap();
            assert_eq!(findings(&check(&Config::default())), [""; 0], "{backend:?} {create}");
            let analysis = check(&described);
            assert_eq!(findings(&analysis), ["V1:1 t: a c b d (8)"], "{backend:?} {create}");
            assert_eq!(analysis.notes, [], "{backend:?} {create}");
        }
    }
}

#[test]
fn the_files_know_a_type_better_than_a_description() {
    let described = Config {
        assume: [crate::catalog::parse_assume_spec("mood=fixed:8:d").unwrap()].into(),
        ..Config::default()
    };
    let sql = "CREATE TYPE mood AS ENUM ('ok'); CREATE TABLE t (a int, b mood, c int, d mood);";
    let analysis = analyze_sources(&[SqlSource::new("V1.sql", sql)], &described).unwrap();
    assert_eq!(findings(&analysis), [""; 0]);
}
