use super::*;
use crate::{Config, SqlSource, analyze_sources};

fn check(name: &str, sql: &str) -> Analysis {
    analyze_sources(&[SqlSource::new(name, sql)], &Config::default()).unwrap()
}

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
            SqlSource::new("V2.sql", format!("INSERT INTO t VALUES (1);\n{add};\n{then}")),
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
    let moves = "move c above b; then name the columns in their old order in";
    let later = "the INSERT and the SELECT * at V3.sql:2, the SELECT * at V3.sql:3";
    assert_eq!(fix(""), format!("{moves} {later}"));
    assert_eq!(fix(insert), format!("{moves} the INSERT at line 3, {later}"));
    let block = format!("DO $$\nBEGIN\n{insert}END $$;");
    assert_eq!(fix(&block), format!("{moves} the INSERT at line 5, {later}"));
    let copies = "COPY t FROM stdin;\n\\.\n".repeat(4);
    assert_eq!(
        fix(&copies),
        format!("{moves} the COPY at line 3, the COPY at line 5, the COPY at line 7, 3 more")
    );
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
