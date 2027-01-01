use super::*;
use crate::tests::analyze as check;
use crate::{Config, SqlSource, analyze_sources, fix_sources};

#[test]
fn a_finding_reads_like_an_instruction() {
    let sql = "CREATE TABLE pickup_code (id uuid, code text, attempts int, is_used boolean, expires_at timestamptz, note text);
ALTER TABLE elsewhere ADD COLUMN amount bigint, ADD COLUMN label text;";
    assert_eq!(
        text(&check("db/V133__create_pickup_code.sql", sql)),
        "\
db/V133__create_pickup_code.sql:1: pickup_code wastes about 7 bytes per row
    fix: move expires_at, attempts above code
db/V133__create_pickup_code.sql:2: the columns added to elsewhere waste about 4 bytes per row
    fix: move label above amount

2 findings
Postgres pads columns to align them, so their order changes the size of the rows (https://rowdiet.dev). Reordering is free until the migration has run in production.
To keep an order, add a comment to the statement: -- rowdiet:ignore <reason>
"
    );
}

#[test]
fn a_total_comes_with_more_than_one_finding() {
    let report = check("V1.sql", "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint)").to_string();
    assert!(report.contains("above b\n\nPostgres pads"), "{report}");
}

#[test]
fn several_places_are_named_one_after_the_other() {
    let analysis = check("V1.sql", "CREATE TABLE t (a int, b bigint, c boolean, d int, e text)");
    let expected = "V1.sql:1: t wastes about 7 bytes per row\n    fix: move e above d; move b to the end\n";
    assert!(text(&analysis).starts_with(expected), "{analysis}");
    let sql = "CREATE TABLE t (a boolean, b int, c bigint, d text, e int)";
    assert_eq!(check("V1.sql", sql).findings[0].fix, "move c, b above a");
}

#[test]
fn a_fix_names_the_lines_of_other_statements() {
    let sql = "ALTER TABLE t ADD a bigint;\nALTER TABLE t ADD b text;\nALTER TABLE t ADD c text;";
    let expected = "V1.sql:1: the columns added to t waste about 4 bytes per row\n    fix: move a below c (line 3)\n";
    assert!(text(&check("V1.sql", sql)).starts_with(expected));
    let sql = "ALTER TABLE t ADD a text;\nALTER TABLE t ADD b bigint;\nALTER TABLE t ADD c text;";
    let expected =
        "V1.sql:1: the columns added to t waste about 4 bytes per row\n    fix: move c (line 3) above b (line 2)\n";
    assert!(text(&check("V1.sql", sql)).starts_with(expected));
}

#[test]
fn a_fix_names_what_it_breaks() {
    let fix = |then: &str| {
        let add = "ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean, ADD d bigint";
        let sources = [
            SqlSource::new("V1.sql", "CREATE TABLE t (id bigint); CREATE TABLE u (id bigint);"),
            SqlSource::new("V2.sql", format!("INSERT INTO t (id) VALUES (1);\n{add};\n{then}")),
            SqlSource::new(
                "V3.sql",
                "INSERT INTO u SELECT 1;\nINSERT INTO t SELECT * FROM u;\nINSERT INTO u (id) SELECT * FROM t;",
            ),
        ];
        analyze_sources(&sources, &Config::default()).unwrap().findings[0]
            .fix
            .clone()
    };
    let insert = "INSERT INTO t VALUES (1, true, 2, true, 4);\n";
    let moves = "move c above b; then check what uses the columns by position:";
    let later = "the INSERT at V3.sql:2, the SELECT * at V3.sql:3";
    assert_eq!(fix(""), format!("{moves} {later}"));
    assert_eq!(fix(insert), format!("{moves} the INSERT at line 3, {later}"));
    let body = format!("$$\nBEGIN\n{insert}END $$");
    for block in [
        "DO",
        "CREATE FUNCTION f() RETURNS trigger AS",
        "CREATE PROCEDURE p() AS",
    ] {
        let block = format!("{block} {body} LANGUAGE plpgsql;");
        assert_eq!(fix(&block), format!("{moves} the INSERT at line 5, {later}"));
    }
    let copies = "COPY t FROM stdin;\n\\.\n".repeat(4);
    assert_eq!(
        fix(&copies),
        format!("{moves} the COPY at line 3, the COPY at line 5, the COPY at line 7, and more")
    );
}

/// What the report says about each finding in `V1.sql`, `V2.sql` and so on, behind the moves.
fn uses(migrations: &[&str]) -> Vec<String> {
    let sql = |sql: &&str| sql.replace("COLUMNS", "a boolean, b bigint, c boolean, d bigint");
    let files = migrations.iter().map(sql).zip(1..);
    let sources: Vec<SqlSource> = files
        .map(|(sql, version)| SqlSource::new(format!("V{version}.sql"), sql))
        .collect();
    let findings = analyze_sources(&sources, &Config::default()).unwrap().findings;
    let behind = |fix: String| {
        fix.split_once("by position: ")
            .map_or(String::new(), |(_, uses)| uses.to_string())
    };
    findings.into_iter().map(|finding| behind(finding.fix)).collect()
}

#[test]
fn a_use_by_position_counts_in_any_schema() {
    for (table, used, is_meant) in [
        ("t", "s.t", true),
        ("s.t", "T", true),
        ("s.t", "r.t", true),
        ("s.\"T\"", "r.\"T\"", true),
        ("s.\"T\"", "T", false),
        ("t", "old_t", false),
        ("old_t", "t", false),
        ("t", "t.u", false),
    ] {
        let [table, insert] = [
            format!("CREATE TABLE {table} (COLUMNS);"),
            format!("INSERT INTO {used} VALUES (1);"),
        ];
        let expected = if is_meant { "the INSERT at V2.sql:1" } else { "" };
        assert_eq!(uses(&[&table, &insert]), [expected], "{table} {insert}");
    }
}

#[test]
fn a_use_by_position_counts_at_any_time() {
    let table = "CREATE TABLE t (COLUMNS);";
    let insert = "INSERT INTO t VALUES (1);";
    let place = |file: u32| format!("the INSERT at V{file}.sql:1");
    assert_eq!(uses(&[table, insert]), [place(2)]);
    // The names of files do not always tell which one runs first, and a function can be older than its table.
    assert_eq!(uses(&[insert, table]), [place(1)]);
    let add = "ALTER TABLE t ADD a int, ADD b bigint, ADD c int, ADD d bigint;";
    assert_eq!(uses(&["CREATE TABLE t (id bigint);", insert, add]), [place(2)]);
    // All names of a table count, and the places stand in the order of the files.
    let rename = "ALTER TABLE t RENAME TO u; ALTER TABLE u RENAME TO v;";
    for name in ["t", "u", "v"] {
        let insert = insert.replace("INTO t", &format!("INTO {name}"));
        assert_eq!(uses(&[table, &insert, rename]), [place(2)]);
        assert_eq!(
            uses(&[&insert, rename, "CREATE TABLE v (COLUMNS);", &insert]),
            [[place(1), place(4)].join(", ")]
        );
    }
}

#[test]
fn a_trigger_reads_the_row_of_its_table_by_position() {
    let function = "CREATE FUNCTION app.log() RETURNS trigger AS $$ BEGIN\nINSERT INTO logs SELECT 'U', OLD.*;\nINSERT INTO logs VALUES ('I', NEW.*);\nEND $$ LANGUAGE plpgsql;";
    let tables = "CREATE TABLE t (COLUMNS); CREATE TABLE u (COLUMNS); CREATE TABLE v (COLUMNS);";
    let triggers = "CREATE TRIGGER log AFTER INSERT ON t EXECUTE FUNCTION log();
CREATE TRIGGER first AFTER INSERT ON t EXECUTE FUNCTION first();
CREATE TRIGGER other AFTER INSERT ON u EXECUTE FUNCTION other();";
    let log = "the OLD.* at V1.sql:2, the NEW.* at V1.sql:3";
    assert_eq!(uses(&[function, tables, triggers]), [log, "", ""]);
    let partitions = "CREATE TABLE top (a int) PARTITION BY LIST (a);
CREATE TABLE middle PARTITION OF top DEFAULT PARTITION BY LIST (a);
ALTER TABLE middle ATTACH PARTITION v DEFAULT;
CREATE TRIGGER log AFTER INSERT ON top FOR EACH ROW EXECUTE FUNCTION log();";
    assert_eq!(uses(&[function, tables, partitions]), ["", "", log]);
    let function = "CREATE FUNCTION log() RETURNS trigger AS $$ BEGIN\nINSERT INTO logs SELECT n.* FROM added n;\nEND $$ LANGUAGE plpgsql;";
    let trigger = "CREATE TRIGGER log AFTER INSERT ON u REFERENCING NEW TABLE AS added EXECUTE FUNCTION log();";
    assert_eq!(uses(&[function, tables, trigger]), ["", "the SELECT * at V1.sql:2", ""]);
}

#[test]
fn a_use_of_a_copy_counts_for_its_source() {
    for (copy, is_copy) in [
        ("CREATE TABLE copy PARTITION OF t DEFAULT;", true),
        ("CREATE TABLE copy (more int) INHERITS (t);", true),
        ("CREATE TABLE copy (LIKE t INCLUDING ALL);", true),
        ("CREATE TABLE copy (id int, LIKE t);", true),
        ("CREATE TEMP TABLE copy (LIKE t);", true),
        (
            "CREATE FUNCTION f() RETURNS void AS $$ CREATE TABLE copy (LIKE t) $$ LANGUAGE sql;",
            true,
        ),
        ("CREATE TABLE u (LIKE t); CREATE TABLE copy (LIKE u);", true),
        ("CREATE TABLE copy (id int); CREATE TABLE u (LIKE t);", false),
    ] {
        let migrations = ["CREATE TABLE t (COLUMNS);", copy, "INSERT INTO copy VALUES (1);"];
        let expected = if is_copy { "the INSERT at V3.sql:1" } else { "" };
        assert_eq!(uses(&migrations), [expected], "{copy}");
    }
    // The other way round it does not, because a copy can have more columns or other ones.
    let add = "ALTER TABLE copy ADD a int, ADD b bigint, ADD c int, ADD d bigint;";
    let child = "CREATE TABLE t (id int); CREATE TABLE copy () INHERITS (t);";
    assert_eq!(uses(&[child, add, "INSERT INTO t VALUES (1);"]), [""]);
}

#[test]
fn a_block_uses_the_tables_that_it_creates() {
    let block = "DO $$ BEGIN\nCREATE TABLE t (COLUMNS);\nINSERT INTO t VALUES (true);\nEND $$;";
    assert_eq!(uses(&[block]), ["the INSERT at line 3"]);
    let block = "CREATE TABLE t (COLUMNS);\nDO 'BEGIN\nINSERT INTO t VALUES (true);\nEND';";
    assert_eq!(uses(&[block]), ["the INSERT at line 3"]);
}

#[test]
fn a_clean_run_says_how_much_it_checked() {
    let sources = [
        SqlSource::new("V1.sql", "CREATE TABLE a (id int); CREATE TABLE b (id int);"),
        SqlSource::new("V2.sql", "ALTER TABLE a ADD COLUMN x int"),
        SqlSource::new("V3.sql", "SELECT 1"),
    ];
    let report = |after: Option<&str>| {
        let config = Config {
            after: after.map(|version| version.parse().unwrap()),
            ..Config::default()
        };
        let analysis = analyze_sources(&sources, &config).unwrap();
        assert!(analysis.is_clean());
        assert_eq!(text(&analysis), github(&analysis));
        analysis.to_string()
    };
    assert_eq!(report(None), "ok: 2 new tables and 1 added column in 3 migrations\n");
    assert_eq!(report(Some("1")), "ok: 1 added column in 2 migrations after 1\n");
    assert_eq!(report(Some("2")), "ok: no columns to check in 1 migration after 2\n");
    assert_eq!(report(Some("3")), "ok: no migrations after 3\n");
}

/// The hint for these files, each with a table of its own. A `!` marks those with a wasteful one, a `!!` those with two,
/// a `?` those whose columns an INSERT uses by position, and a `~` those with a warning.
fn hint(files: &[&str], after: Option<&str>) -> String {
    let source = |(number, file): (usize, &&str)| {
        let wasteful = format!("CREATE TABLE t{number} (a boolean, b bigint, c boolean, d bigint);");
        let name = file.trim_end_matches(['!', '?', '~']);
        let sql = match &file[name.len()..] {
            "!" => wasteful,
            "!!" => wasteful.replace(" t", " u") + &wasteful,
            "?" => wasteful + &format!("INSERT INTO t{number} VALUES (true, 1, true, 2);"),
            "~" => format!("CREATE TABLE t{number} (a wat_type);"),
            _ => String::new(),
        };
        SqlSource::new(name, sql)
    };
    let sources: Vec<SqlSource> = files.iter().enumerate().map(source).collect();
    let config = Config {
        after: after.map(|version| version.parse().unwrap()),
        ..Config::default()
    };
    fix_hint(&analyze_sources(&sources, &config).unwrap(), "fix --after={}!")
}

#[test]
fn the_edits_begin_in_front_of_the_first_finding() {
    let after = |version: &str| {
        format!(
            "If no migration after {version} has run in production, let rowdiet make the edits: fix --after={version}!\n"
        )
    };
    let none =
        "If none of the checked migrations has run in production, let rowdiet make the edits: fix --after=none!\n";
    let some = |version: &str| format!("If one has, give the newest version that has run instead of {version}.\n");
    let by_hand = "If one has, make the edits by hand, and only in the files that have not run.\n";
    for (files, start, expected) in [
        (&["V1.sql", "V2.sql", "V3.sql!"][..], None, after("2")),
        (
            &["V3.sql!", "V10.sql!", "V2_5__x.sql"],
            None,
            after("2_5") + &some("2_5"),
        ),
        (&["V1.sql!", "V2.sql"], None, none.to_string()),
        (&["V1.sql!", "V2.sql!"], None, none.to_string() + &some("none")),
        // The same check has nothing left after the edits, or it names what is left.
        (&["V1.sql", "V2.sql?", "V3.sql!"], None, after("1") + &some("1")),
        // No later start gives an edit.
        (&["V1.sql", "V2.sql!", "V3.sql?"], None, after("1")),
        (&["V1.sql~", "V2.sql", "V3.sql!"], None, after("2")),
        // The older migrations can be gone.
        (&["V1.sql", "V142.sql!"], Some("133"), after("133")),
        (&["V1.sql", "V137.sql", "V142.sql!"], Some("133"), after("137")),
        // A start would leave out the file without a version.
        (
            &["V1.sql", "V2.sql!", "R__x.sql!"],
            None,
            none.to_string() + &some("none"),
        ),
        // No start works for these findings, so no version tells what has run.
        (&["V1.sql", "R__x.sql!"], None, none.to_string() + by_hand),
        (&["R__x.sql!", "R__y.sql!"], None, none.to_string() + by_hand),
        (&["R__x.sql!!"], None, none.to_string()),
        (&["a/V1.sql", "b/V1.sql", "b/V2.sql!"], None, none.to_string() + by_hand),
        (
            &["a/V1.sql!", "b/V1.sql!", "b/V2.sql!"],
            None,
            none.to_string() + by_hand,
        ),
        // Another file has a version, but a start there makes no edit.
        (&["V1.sql~", "R__x.sql!"], None, none.to_string() + by_hand),
        (&["V1.sql", "V3.sql?", "R__x.sql!"], None, none.to_string() + by_hand),
        (&["V1.sql", "V2.sql?"], None, String::new()),
        (&["V1.sql"], None, String::new()),
    ] {
        assert_eq!(hint(files, start), expected, "{files:?} {start:?}");
    }
}

#[test]
fn a_fix_says_what_it_has_done_and_what_is_left() {
    let fix = |sql: &str| {
        let fixed = fix_sources(&[SqlSource::new("V1.sql", sql)], &Config::default()).unwrap();
        (edits(&fixed), by_hand(&fixed))
    };
    let other_code = "Code in other places that uses these columns by position (INSERT without column names, SELECT *) \
                      needs the new order.\n";
    let left = "What is left needs an edit by hand: something uses the columns by position, a comment, a comma or a \
                second column of the same name is in the way, several statements add them, or they stand in a DO \
                block, in a CREATE SCHEMA or in a file that is not UTF-8.\n";
    let table = "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint);\n";
    let made = "fixed V1.sql:1: move c above b\n";
    assert_eq!(fix(table), (format!("{made}{other_code}"), ""));
    let by_position = table.replace(" t ", " u ") + "INSERT INTO u VALUES (true, 1, true, 2);\n";
    assert_eq!(fix(&by_position), (String::new(), left));
    assert_eq!(
        fix(&(table.to_string() + &by_position)),
        (format!("{made}{other_code}"), left)
    );
    assert_eq!(fix(""), (String::new(), ""));
}

#[test]
fn a_run_with_warnings_is_not_ok() {
    let analysis = check("V1.sql", "CREATE TABLE t (v wat_type);\nDROP TABLE gone;");
    assert_eq!(
        text(&analysis),
        "\
V1.sql:1: warning: type wat_type is unknown and counts as text (describe it with --assume-type, with assumeTypes in Gradle and Maven, or with Config::assume)
no findings, but 1 warning in 1 migration
To accept a warning, add a comment to the statement: -- rowdiet:ignore <reason>
"
    );
    assert!(github(&analysis).starts_with("::warning file=V1.sql,line=1,title=rowdiet::V1.sql:1: type wat_type"));
}

#[test]
fn github_gets_one_command_per_finding() {
    let sql = "\nCREATE TABLE t (a boolean, b bigint, c boolean, d bigint)";
    let analysis = check("db/V1,2: 100%.sql", sql);
    let annotation = format!(
        "::error file=db/V1%2C2%3A 100%25.sql,line=2,title=rowdiet::\
         db/V1,2: 100%25.sql:2: t wastes about 8 bytes per row%0A    fix: move c above b%0A{}",
        ADVICE.trim_end().replace('\n', "%0A")
    );
    assert_eq!(github(&analysis).lines().next(), Some(annotation.as_str()));
    let two = check("V1.sql", &format!("{sql};{}", sql.replace(" t ", " u ")));
    assert_eq!(github(&two).matches("::error ").count(), 2);
}

#[test]
fn names_that_need_quotes_have_them() {
    let sql = "CREATE TABLE \"Order Line\" (a boolean, b bigint, \"Total, net\" boolean, d bigint)";
    let analysis = check("V1.sql", sql);
    let expected = "V1.sql:1: \"Order Line\" wastes about 8 bytes per row\n    fix: move \"Total, net\" above b\n";
    assert!(text(&analysis).starts_with(expected), "{analysis}");
    assert_eq!(analysis.findings[0].table, analysis.tables[0].display);
    let renamed = check(
        "V1.sql",
        &format!("{sql}; ALTER TABLE \"Order Line\" RENAME b TO \"Order\";"),
    );
    assert_eq!(renamed.findings[0].fix, "move \"Total, net\" above \"Order\"");
}

/// Names come from the pull request, and the runner takes commands from every line of the log.
mod hostile_names {
    use super::*;

    const HOSTILE: &str = "x\n::error file=a::b\r\u{85}\u{2028}##[error]c\\d\te";
    const ESCAPED: &str = r"x\n::error file=a::b\r\u{85}\u{2028}##\u{5b}error]c\\d\te";

    #[test]
    fn stay_on_their_line() {
        assert_eq!(escape_text(HOSTILE), ESCAPED);
        let sql = format!("CREATE TABLE \"{HOSTILE}\" (a boolean, b bigint, \"{HOSTILE}\" boolean, d bigint)");
        let analysis = check("V1.sql", &sql);
        let waste = format!("V1.sql:1: \"{ESCAPED}\" wastes about 8 bytes per row");
        let fix = format!("    fix: move \"{ESCAPED}\" above b");
        assert!(
            text(&analysis).starts_with(&format!("{waste}\n{fix}\n\n")),
            "{analysis}"
        );
        let command = format!("::error file=V1.sql,line=1,title=rowdiet::{waste}%0A{fix}%0APostgres");
        assert!(github(&analysis).starts_with(&command), "{}", github(&analysis));
    }

    #[test]
    fn are_escaped_piece_by_piece() {
        for (piece, escaped) in [
            ("a\\b", r"a\\b"),
            ("a\nb", r"a\nb"),
            ("a\rb", r"a\rb"),
            ("a\tb", r"a\tb"),
            ("a\u{1b}b", r"a\u{1b}b"),
            ("a\u{2028}b", r"a\u{2028}b"),
            ("a\u{2029}b", r"a\u{2029}b"),
            ("a\u{202e}b", r"a\u{202e}b"),
            ("a\u{2066}b", r"a\u{2066}b"),
            ("a##[b", r"a##\u{5b}b"),
            ("##vso[task.b]", r"##vso\u{5b}task.b]"),
            ("##teamcity[b]", r"##teamcity\u{5b}b]"),
            ("::a", r"\u{3a}:a"),
            ("  ::a", r"  \u{3a}:a"),
        ] {
            assert_eq!(escape_text(piece), escaped);
        }
    }

    #[test]
    fn cannot_open_a_line_with_a_command() {
        let sql = "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint)";
        let report = text(&check(" ::error::x.sql", sql));
        assert!(report.starts_with(r" \u{3a}:error::x.sql:1: t wastes"), "{report}");
        for line in github(&check("x\n::stop-commands::y.sql", sql)).lines() {
            assert!(!line.starts_with("::") || line.starts_with("::error file="), "{line}");
        }
    }

    #[test]
    fn of_files_are_escaped_in_every_place() {
        let analysis = check(
            "db/\u{1b}[2J.sql",
            "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint)",
        );
        assert!(
            text(&analysis).starts_with(r"db/\u{1b}[2J.sql:1: t wastes"),
            "{analysis}"
        );
        assert!(github(&analysis).contains(r"title=rowdiet::db/\u{1b}[2J.sql:1: t wastes"));
        let warning = check("db\n::error::x.sql", "CREATE TABLE t (a int) nonsense");
        assert!(
            text(&warning).starts_with(r"db\n::error::x.sql:1: warning: table t"),
            "{warning}"
        );
        assert!(github(&warning).contains(r"title=rowdiet::db\n::error::x.sql:1: table t"));
    }

    #[test]
    fn stay_plain_when_harmless() {
        for name in [
            "account",
            "naïve Zoë",
            "a::b",
            ":a",
            "##",
            "a[1]",
            "#a[1]",
            "## a[1]",
            "50%",
        ] {
            assert_eq!(escape_text(name), name);
        }
    }
}
