use super::*;

#[test]
fn basic_two_statements() {
    let stmts = split("CREATE TABLE a (x int);\nCREATE TABLE b (y int);");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[0].text, "CREATE TABLE a (x int)");
    assert_eq!(stmts[0].line, 1);
    assert_eq!(stmts[1].line, 2);
}

#[test]
fn dollar_quoted_do_block_with_inner_semicolons() {
    let sql = "\nCREATE TABLE a (x int);\nDO $mig$ BEGIN CREATE TYPE st AS ENUM ('a;b','c'); END $mig$;\nCREATE UNLOGGED TABLE b (y text);\nALTER TABLE a ADD COLUMN z timestamptz NOT NULL;\n";
    let stmts = split(sql);
    assert_eq!(stmts.len(), 4);
    assert!(stmts[1].text.starts_with("DO $mig$"));
    assert!(stmts[1].text.contains("'a;b'"));
    assert_eq!(stmts.iter().map(|s| s.line).collect::<Vec<_>>(), vec![2, 3, 4, 5]);
}

#[test]
fn nested_block_comments() {
    let stmts = split("/* outer /* inner; */ still; */ CREATE TABLE t (a int)");
    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0].text, "CREATE TABLE t (a int)");
}

#[test]
fn line_comment_hides_semicolon() {
    let stmts = split("CREATE TABLE t ( -- trailing; comment\n a int);");
    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].text.contains("a int"));
    assert_eq!(stmts[0].line, 1);
}

#[test]
fn estring_backslash_escape_keeps_string_open() {
    let stmts = split("INSERT INTO t VALUES (E'a\\';b');INSERT INTO t VALUES (2);");
    assert_eq!(stmts.len(), 2);
    assert!(stmts[0].text.contains(";b"));
    let doubled = r"SELECT E'it''s \'; b'";
    assert_eq!(split(doubled)[0].text, doubled);
}

#[test]
fn standard_string_doubles_quotes() {
    let stmts = split("INSERT INTO t VALUES ('it''s; fine');SELECT 1;");
    assert_eq!(stmts.len(), 2);
    assert!(stmts[0].text.contains("it''s; fine"));
}

#[test]
fn double_quoted_identifier() {
    let stmts = split("CREATE TABLE \"we;ird\" (a int);");
    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].text.contains("\"we;ird\""));
}

#[test]
fn statement_line_skips_leading_comments() {
    let stmts = split("-- hi\n\n-- more\nCREATE TABLE t (a int);");
    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0].line, 4);
    assert!(stmts[0].text.starts_with("CREATE"));
}

#[test]
fn no_trailing_semicolon() {
    let stmts = split("CREATE TABLE t (a int)");
    assert_eq!(stmts.len(), 1);
}

#[test]
fn comment_only_input() {
    assert!(split("-- nothing\n/* here */").is_empty());
    assert!(split("  \n\t").is_empty());
}

#[test]
fn unterminated_dollar_quote_consumes_tail() {
    let stmts = split("DO $x$ oops");
    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0].text, "DO $x$ oops");
}

#[test]
fn dollar_parameter_is_not_a_quote() {
    let stmts = split("SELECT foo($1);ALTER TABLE t ADD b int;");
    assert_eq!(stmts.len(), 2);
    assert!(stmts[0].text.contains("$1"));
    assert_eq!(split("SELECT $1$;SELECT 2;").len(), 2);
}

#[test]
fn a_dollar_in_a_name_opens_no_quote() {
    let stmts = split("SELECT a$b$c; SELECT 1;");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[0].text, "SELECT a$b$c");
}

#[test]
fn a_byte_order_mark_is_no_part_of_the_first_statement() {
    let stmts = split("\u{feff}CREATE TABLE t (a int);");
    assert_eq!(stmts[0].text, "CREATE TABLE t (a int)");
}

#[test]
fn anonymous_dollar_tag() {
    let stmts = split("DO $$ BEGIN NULL; END $$;SELECT 1;");
    assert_eq!(stmts.len(), 2);
    assert!(stmts[0].text.contains("BEGIN NULL;"));
}

// Additions from the first mutation campaign: 120 of the splitter's 251 mutants survived the
// suite — 65 of them in `dollar_quoted_body` (reached by e2e DO tests only on plain `$$` bodies)
// and the rest in split()'s uncommon-input branches (bare `-`/`/` outside comments, mismatched
// dollar tags, unterminated forms, line accounting across multi-line constructs).

#[test]
fn mismatched_dollar_tags_stay_inside_the_body() {
    let stmts = split("DO $fn$ a; $other$ still inside; $fn$; SELECT 4");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[0].text, "DO $fn$ a; $other$ still inside; $fn$");
    assert_eq!(stmts[1].text, "SELECT 4");
}

#[test]
fn a_dollar_tag_may_hold_digits() {
    let stmts = split("DO $body_1$ a; $body$ b; $body_1$; SELECT 1");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[1].text, "SELECT 1");
}

#[test]
fn bare_minus_and_slash_are_not_comment_openers() {
    let stmts = split("SELECT 1 - 2 / 3; SELECT 4");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[0].text, "SELECT 1 - 2 / 3");
}

#[test]
fn plain_string_backslash_is_data_not_escape() {
    let stmts = split(r"SELECT 'a\'; SELECT 2");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[0].text, r"SELECT 'a\'");
    // An identifier merely ending in `e` does not make the following string an E-string.
    let stmts = split(r"SELECT code'\'; SELECT 3");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[0].text, r"SELECT code'\'");
}

#[test]
fn line_numbers_account_for_multiline_constructs() {
    let sql = "-- one\n/* two\nthree */ CREATE TABLE a (x int);\nSELECT 'multi\nline';\nCREATE TABLE b (y int);";
    let stmts = split(sql);
    assert_eq!(stmts.len(), 3);
    assert_eq!((stmts[0].text.as_str(), stmts[0].line), ("CREATE TABLE a (x int)", 3));
    assert_eq!((stmts[1].text.as_str(), stmts[1].line), ("SELECT 'multi\nline'", 4));
    assert_eq!((stmts[2].text.as_str(), stmts[2].line), ("CREATE TABLE b (y int)", 6));
    let body = "DO $$\nline\nlines\n$$;\nCREATE TABLE c (z int);";
    let stmts = split(body);
    assert_eq!(stmts[1].line, 5);
}

#[test]
fn unterminated_forms_swallow_the_rest_without_panicking() {
    assert_eq!(
        split("SELECT 'open; SELECT hidden")[0].text,
        "SELECT 'open; SELECT hidden"
    );
    assert_eq!(
        split("SELECT \"open; SELECT hidden")[0].text,
        "SELECT \"open; SELECT hidden"
    );
    assert!(split("/* never closed ; SELECT hidden").is_empty());
    // Once content has started, the unterminated remainder is emitted whole, never dropped.
    assert_eq!(
        split("x /* never closed ; SELECT hidden")[0].text,
        "x /* never closed ; SELECT hidden"
    );
}

mod dollar_body {
    use super::super::split_dollar_body;

    fn dollar_quoted_body(text: &str) -> Option<&str> {
        super::super::dollar_quoted_body(text).map(|(body, _)| body)
    }

    #[test]
    fn its_statements_count_their_lines_from_the_start_of_the_text() {
        let lines = |text: &str| -> Vec<u32> { split_dollar_body(text).unwrap().iter().map(|s| s.line).collect() };
        assert_eq!(lines("DO $$ BEGIN; END; $$"), [1, 1]);
        assert_eq!(
            lines("DO\nLANGUAGE plpgsql $x$\nBEGIN\n  a;\n\n  b;\nEND $x$"),
            [3, 6, 7]
        );
        assert_eq!(split_dollar_body("DO $$never closed"), None);
    }

    #[test]
    fn finds_the_body_past_comments_and_strings() {
        assert_eq!(dollar_quoted_body("DO $$body$$"), Some("body"));
        assert_eq!(dollar_quoted_body("DO /* lang 'plpgsql' */ $$body$$"), Some("body"));
        assert_eq!(dollar_quoted_body("DO -- $$ not this $$\n$$real$$"), Some("real"));
        assert_eq!(dollar_quoted_body("DO LANGUAGE 'plpgsql' $$real$$"), Some("real"));
        assert_eq!(
            dollar_quoted_body("DO $fn$a $$ inner $$ b$fn$"),
            Some("a $$ inner $$ b")
        );
        assert_eq!(dollar_quoted_body("DO /* a /* nested */ ; */ $$x$$"), Some("x"));
        assert_eq!(dollar_quoted_body("DO 'it''s' $$q$$"), Some("q"));
    }

    #[test]
    fn absent_or_unterminated_bodies_are_none() {
        assert_eq!(dollar_quoted_body("DO nothing here"), None);
        assert_eq!(dollar_quoted_body("DO $$never closed"), None);
        assert_eq!(dollar_quoted_body("DO '$$ inside a string $$'"), None);
        assert_eq!(dollar_quoted_body("SELECT $1 + 2"), None);
    }
}

#[test]
fn eof_inside_line_comment_does_not_overrun() {
    // No trailing newline: the comment skip must stop at len, not index past it.
    assert!(split("-- comment at eof").is_empty());
    assert_eq!(split("SELECT 1; -- trailing at eof")[0].text, "SELECT 1");
}

#[test]
fn lone_star_and_slash_inside_block_comments_are_data() {
    let stmts = split("/* a * b / c */ SELECT 1;");
    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0].text, "SELECT 1");
    let nested = split("/* o /* i */ tail * / */ SELECT 2;");
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0].text, "SELECT 2");
}

#[test]
fn statement_initial_quotes_do_not_underflow() {
    // Statements that BEGIN with quoting exercise the i==0 guards of the E-string detector.
    assert_eq!(split("'lead'; SELECT 1").len(), 2);
    assert_eq!(split("E'a\\';x'; SELECT 1").len(), 2);
    assert_eq!(split("e'a\\';x'; SELECT 1").len(), 2);
    assert_eq!(split("\"q\"; SELECT 1").len(), 2);
    assert_eq!(split("$$b$$; SELECT 1").len(), 2);
}

#[test]
fn trailing_blank_runs_do_not_shift_statement_lines() {
    // Whitespace between statements must not mark content: the space before the newline would
    // otherwise pin the next statement to the previous line.
    let stmts = split("SELECT 1;   \n\t \nSELECT 2;");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[1].line, 3);
}

#[test]
fn nested_comment_close_positions_are_exact() {
    // The nest bookkeeping must resume content exactly after the true close.
    let stmts = split("/* x /* y */ z */abc; SELECT 1;");
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[0].text, "abc");
}

/// What a file holds besides the statements that the migration runs.
mod other_lines {
    use super::super::split;

    fn statements(sql: &str) -> Vec<(String, u32)> {
        split(sql).into_iter().map(|s| (s.text, s.line)).collect()
    }

    fn some(expected: &[(&str, u32)]) -> Vec<(String, u32)> {
        expected
            .iter()
            .map(|(text, line)| ((*text).to_string(), *line))
            .collect()
    }

    #[test]
    fn psql_commands_end_with_their_line() {
        let sql = "\\set who 'it''s me\n\\connect app\nCREATE TABLE t (a int);\n  \\echo done \\quit\nSELECT 1;";
        assert_eq!(statements(sql), some(&[("CREATE TABLE t (a int)", 3), ("SELECT 1", 5)]));
        let sql = "SELECT 'CREATE DATABASE x' \\gexec\nCREATE TABLE t (a int)";
        assert_eq!(
            statements(sql),
            some(&[("SELECT 'CREATE DATABASE x'", 1), ("CREATE TABLE t (a int)", 2)])
        );
    }

    #[test]
    fn copied_rows_are_no_sql() {
        let copy = "COPY t (a, b) FROM stdin";
        let sql = format!("{copy};\n1\tit's; one\n2\t$x$\n\\.\n\nSELECT 1;");
        assert_eq!(statements(&sql), some(&[(copy, 1), ("SELECT 1", 6)]));
        let sql = format!("{copy} WITH CSV;\r\n\\.\r\nSELECT 1;");
        assert_eq!(
            statements(&sql),
            some(&[("COPY t (a, b) FROM stdin WITH CSV", 1), ("SELECT 1", 3)])
        );
        let two = "COPY t FROM stdin(FORMAT csv);\nit's\n\\.\nCOPY t FROM stdin;\nSELECT 1;";
        assert_eq!(statements(two).len(), 3);
        let without_rows = format!("{copy};\nSELECT 1;");
        assert_eq!(statements(&without_rows), some(&[(copy, 1), ("SELECT 1", 2)]));
        let to_file = "COPY t TO '/tmp/stdin';\nSELECT 1;\n\\.\n";
        assert_eq!(statements(to_file).len(), 2);
    }

    #[test]
    fn the_half_that_undoes_is_left_out() {
        for (up, down) in [
            ("-- +goose Up", "-- +goose Down"),
            ("-- +migrate Up", "--+migrate down"),
            ("-- migrate:up transaction:false", "-- migrate:down"),
            ("-- !Ups", "-- !Downs"),
            ("-- // create t", "-- //@UNDO"),
            ("", "---- create above / drop below ----"),
            ("-- +micrate Up", "-- +micrate Down"),
            ("-- rambler up", "-- rambler down"),
            ("-- Up Migration", "-- Down Migration"),
            ("", "--- Down migration (rollback)"),
            ("-- migration.sql --", "-- down.sql --"),
            ("-- migration.sql --\r", "-- down.sql --\r"),
        ] {
            let sql = format!("{up}\nCREATE TABLE t (a int)\n{down}\nDROP TABLE t; -- rowdiet:ignore\n");
            let found = statements(&sql);
            assert_eq!(found[0], ("CREATE TABLE t (a int)".to_string(), 2), "{down}: {found:?}");
            assert!(!split(&sql)[0].ignored);
            assert!(
                !found.iter().any(|(text, _)| text.contains("DROP")),
                "{down}: {found:?}"
            );
        }
        for (down, up) in [("migrate:down", "migrate:up"), ("down.sql --", "migration.sql --")] {
            let halves = format!("-- {down}\nDROP TABLE t; -- rowdiet:ignore\n-- {up}\nCREATE TABLE t (a int);");
            assert_eq!(statements(&halves), some(&[("CREATE TABLE t (a int)", 4)]), "{down}");
            assert!(!split(&halves)[0].ignored);
        }
        for named in ["-- down.sql takes this back", "-- down.sql"] {
            assert_eq!(
                statements(&format!("{named}\nCREATE TABLE t (a int);")).len(),
                1,
                "{named}"
            );
        }
    }

    #[test]
    fn a_plain_up_and_down_need_lines_of_their_own() {
        for (up, down) in [
            ("-- Up", "-- Down"),
            ("-- UP:\r", "-- DOWN:\r"),
            ("-- ====  UP  ====", "-- ==== DOWN ===="),
            ("--------\n-- Up", "--------\n-- Down (rollback)"),
            ("-- Up Migration", "-- Down Migration"),
        ] {
            let half = format!("{up}\nCREATE TABLE t (a int);\n{down}\nDROP TABLE t;\n");
            assert_eq!(statements(&half.repeat(2)).len(), 2, "{down}");
        }
        let undone = "CREATE TABLE t (a int);\n-- Down\nALTER TABLE t DROP up; -- up\nDROP TABLE t;";
        assert_eq!(statements(undone).len(), 1);
        for sql in [
            "-- Down\nDROP TABLE t;\n-- Up\nCREATE TABLE t (a int);",
            "-- DOWN MIGRATION:\n--   DROP TABLE t;\nCREATE TABLE t (a int);",
            "SELECT 1;\n-- Down migration: drop the table\nCREATE TABLE t (a int);",
            "-- Up\nCREATE TABLE t (\n-- down\ndown int);",
            "CREATE TABLE t (\n-- migration.sql\na int);",
            "ALTER TABLE t ADD up int; -- up\nALTER TABLE t ADD down int; -- down\nCREATE TABLE u (a int);",
        ] {
            let last = statements(sql).pop().unwrap().0;
            assert!(
                last.starts_with("CREATE TABLE") && last.ends_with("int)"),
                "{sql}: {last}"
            );
        }
    }
}

/// Property: for generated scripts assembled from known statements wrapped in random quoting
/// and comment decorations, split() recovers exactly the statement texts and 1-based lines.
/// Complements the deterministic gauntlet with breadth — scanner arithmetic that survives
/// point tests corrupts some generated case instead.
mod round_trip_property {
    use super::super::split;
    use proptest::prelude::*;

    fn newlines(s: &str) -> u32 {
        s.matches('\n').count() as u32
    }

    fn piece() -> impl Strategy<Value = String> {
        prop_oneof![
            "[a-z][a-z0-9_]{0,5}".prop_map(|w| w),
            Just("1 - 2 / 3".to_string()),
            "[a-z ;]{0,8}".prop_map(|inner| format!("'{inner}'")),
            proptest::collection::vec(
                prop_oneof![Just("ab".to_string()), Just("\\'".to_string()), Just(";".to_string())],
                0..4
            )
            .prop_map(|parts| format!("E'{}'", parts.concat())),
            "[a-z;]{1,6}".prop_map(|i| format!("\"{i}\"")),
            (prop_oneof![Just(""), Just("x"), Just("fn")], "[a-z ;]{0,10}")
                .prop_map(|(tag, inner)| format!("${tag}${inner}${tag}$")),
        ]
    }

    fn statement() -> impl Strategy<Value = String> {
        proptest::collection::vec(piece(), 1..=3).prop_map(|pieces| pieces.join(" "))
    }

    fn filler() -> impl Strategy<Value = String> {
        prop_oneof![
            Just(" ".to_string()),
            Just("\n".to_string()),
            Just("  \n\t ".to_string()),
            "[a-z ;]{0,6}".prop_map(|c| format!("-- {c}\n")),
            "[a-z ;]{0,6}".prop_map(|c| format!("/* {c} */ ")),
            "[a-z ;]{0,4}".prop_map(|c| format!("/* a /* {c} */ b */\n")),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]
        #[test]
        fn split_round_trips_generated_scripts(
            stmts in proptest::collection::vec((proptest::collection::vec(filler(), 0..3), statement()), 1..5),
            trailing in proptest::option::of(filler()),
        ) {
            let mut script = String::new();
            let mut expected: Vec<(String, u32)> = Vec::new();
            let mut line = 1u32;
            for (fillers, text) in &stmts {
                for f in fillers {
                    script.push_str(f);
                    line += newlines(f);
                }
                expected.push((text.clone(), line));
                script.push_str(text);
                line += newlines(text);
                script.push_str(";\n");
                line += 1;
            }
            if let Some(t) = trailing {
                script.push_str(&t);
            }
            let got: Vec<(String, u32)> = split(&script).into_iter().map(|s| (s.text, s.line)).collect();
            prop_assert_eq!(got, expected, "script: {:?}", script);
        }
    }
}

#[test]
fn words_come_without_comments_and_punctuation() {
    let words = |text| words(text).collect::<Vec<_>>();
    assert_eq!(
        words("CREATE TABLE/* new */t(a int,b text)--x\n;"),
        ["CREATE", "TABLE", "t", "a", "int", "b", "text"]
    );
    assert_eq!(
        words(r#"ALTER TABLE "my, table"."a""(b" ADD c"#),
        ["ALTER", "TABLE", r#""my, table"."a""(b""#, "ADD", "c"]
    );
    assert_eq!(
        words("TABLE {{ index .Options (x) }}.t ADD"),
        ["TABLE", "{{ index .Options (x) }}.t", "ADD"]
    );
    assert_eq!(words("TABLE {{ open (x)\nADD"), ["TABLE", "{{ open (x)", "ADD"]);
    assert_eq!(words("a - b / c"), ["a", "-", "b", "/", "c"]);
    assert_eq!(words(" -- nothing"), [""; 0]);
}

#[test]
fn words_are_found_whole_and_outside_of_quotes() {
    let found = |text: &'static str| find_words(text, &["create", "alter"]).collect::<Vec<_>>();
    assert_eq!(found("THEN CREATE x; alter y"), [5, 15]);
    assert_eq!(found("recreate created_at create_x acreate"), [0; 0]);
    assert_eq!(
        found("'create' \"alter\" -- create\n /* alter */ $q$ create $q$ ALTER"),
        [55]
    );
}

#[test]
fn estring_escaped_newline_still_counts_the_line() {
    // A backslash before a newline inside an E-string skipped the newline uncounted, shifting
    // every later statement's reported line by one.
    let sql = "INSERT INTO t VALUES (E'a\\\n b');\n\nCREATE TABLE t9 (x int);";
    let stmts = split(sql);
    assert_eq!(stmts.len(), 2);
    assert_eq!(stmts[1].line, 4, "{stmts:#?}");
}

mod ignore_comments {
    use super::super::split;
    use proptest::prelude::*;

    fn ignored(sql: &str) -> Vec<bool> {
        split(sql).iter().map(|statement| statement.ignored).collect()
    }

    #[test]
    fn counts_above_inside_and_behind_a_statement() {
        assert_eq!(ignored("-- rowdiet:ignore\nSELECT 1;\nSELECT 2;"), [true, false]);
        assert_eq!(ignored("SELECT 1; -- rowdiet:ignore\nSELECT 2;"), [true, false]);
        assert_eq!(ignored("SELECT 1;\n-- rowdiet:ignore\nSELECT 2;"), [false, true]);
        assert_eq!(ignored("SELECT 1;\nSELECT -- rowdiet:ignore\n 2;"), [false, true]);
        assert_eq!(ignored("SELECT 1; SELECT -- rowdiet:ignore\n 2;"), [false, true]);
        assert_eq!(
            ignored("SELECT 1; /* rowdiet:ignore,\nit is loaded */\nSELECT 2;"),
            [true, false]
        );
        assert_eq!(ignored("SELECT 1 -- rowdiet:ignore"), [true]);
        assert_eq!(ignored("-- rowdiet:ignore\n\n-- about the table\nSELECT 1;"), [true]);
    }

    #[test]
    fn can_carry_a_reason_and_any_comment_style() {
        for comment in [
            "-- rowdiet:ignore read with COPY",
            "-- rowdiet: ignore, read with COPY",
            "-- read with COPY, so rowdiet:ignore",
            "/* rowdiet:ignore */",
            "/*\n * rowdiet:ignore\n */",
            "--rowdiet-ignore",
            "-- rowdiet ignore",
            "-- ROWDIET: IGNORE",
        ] {
            assert_eq!(ignored(&format!("{comment}\nSELECT 1;")), [true], "{comment}");
        }
    }

    #[test]
    fn other_comments_have_no_effect() {
        for comment in [
            "-- rowdiet:ignored",
            "-- rowdiet:off",
            "-- rowdiet: the order of these is on purpose, ignore it",
            "-- see rowdiet.dev",
        ] {
            assert_eq!(ignored(&format!("{comment}\nSELECT 1;")), [false], "{comment}");
        }
        assert_eq!(ignored("SELECT 1;\n-- rowdiet:ignore"), [false]);
    }

    /// Where a script puts `rowdiet:ignore`, and whether it is a comment there.
    #[derive(Clone, Copy, Debug)]
    enum Spot {
        Nowhere,
        Above,
        Inside,
        Behind,
        InString,
        InDollarBody,
        InQuotedName,
    }

    impl Spot {
        fn statement(self) -> &'static str {
            match self {
                Self::Nowhere => "-- a note\nSELECT 1; -- another one\n",
                Self::Above => "/* rowdiet:ignore\n why */\n\nSELECT 1;\n",
                Self::Inside => "SELECT /* a */ 1, -- rowdiet:ignore\n 2;\n",
                Self::Behind => "SELECT\n 1; -- rowdiet:ignore why\n",
                Self::InString => "SELECT '-- rowdiet:ignore';\n",
                Self::InDollarBody => "DO $x$ -- rowdiet:ignore\n BEGIN; END $x$;\n",
                Self::InQuotedName => "SELECT 1 AS \"/* rowdiet:ignore */\";\n",
            }
        }

        fn is_comment(self) -> bool {
            match self {
                Self::Above | Self::Inside | Self::Behind => true,
                Self::Nowhere | Self::InString | Self::InDollarBody | Self::InQuotedName => false,
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        #[test]
        fn each_one_belongs_to_its_own_statement(
            spots in proptest::collection::vec(
                proptest::sample::select(vec![
                    Spot::Nowhere,
                    Spot::Above,
                    Spot::Inside,
                    Spot::Behind,
                    Spot::InString,
                    Spot::InDollarBody,
                    Spot::InQuotedName,
                ]),
                0..10,
            ),
        ) {
            let sql: String = spots.iter().map(|spot| spot.statement()).collect();
            let expected: Vec<bool> = spots.iter().map(|spot| spot.is_comment()).collect();
            prop_assert_eq!(ignored(&sql), expected);
        }
    }
}
