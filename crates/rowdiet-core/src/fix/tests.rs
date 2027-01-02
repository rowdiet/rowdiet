use super::{fix_sources, is_right};
use crate::tests::analyze;
use crate::{Analysis, Config, Finding, SqlSource, analyze_sources};

mod property;

/// The source after all edits.
fn after_edits(sql: &str, analysis: &Analysis) -> String {
    let mut fixed = sql.to_string();
    for edit in analysis.findings.iter().filter_map(|finding| finding.edit.as_ref()) {
        assert_eq!(edit.text.len(), edit.byte_end - edit.byte_start, "{sql}");
        fixed.replace_range(edit.byte_start..edit.byte_end, &edit.text);
    }
    fixed
}

/// Every finding has an edit, and they turn one source into the other, which has no finding.
fn assert_fixed(sql: &str, fixed: &str) {
    let analysis = analyze("V1.sql", sql);
    assert!(!analysis.findings.is_empty(), "no finding: {sql}");
    assert_eq!(after_edits(sql, &analysis), fixed);
    assert_eq!(analyze("V1.sql", fixed).findings, []);
}

/// The columns of a table, each with its lines.
fn assert_rows_fixed(rows: &str, fixed: &str) {
    let table = |rows: &str| format!("CREATE TABLE t (\n{rows}\n);\n");
    assert_fixed(&table(rows), &table(fixed));
}

/// The commands of an ALTER TABLE, each with its lines.
fn assert_commands_fixed(commands: &str, fixed: &str) {
    let alter = |commands: &str| format!("ALTER TABLE t\n{commands}\n");
    assert_fixed(&alter(commands), &alter(fixed));
}

/// There is a finding, but no edit for it.
fn assert_left(sql: &str) {
    let findings = analyze("V1.sql", sql).findings;
    let edits: Vec<_> = findings.iter().map(|finding| &finding.edit).collect();
    assert_eq!(edits, [&None], "{sql}");
}

#[test]
fn a_column_moves_with_its_line() {
    assert_rows_fixed(
        "    a boolean,\n    b bigint,\n\tc  boolean  NOT NULL ,\n    d bigint",
        "    a boolean,\n\tc  boolean  NOT NULL ,\n    b bigint,\n    d bigint",
    );
}

#[test]
fn a_definition_moves_with_all_of_its_lines() {
    assert_rows_fixed(
        "a boolean,\nb bigint\n  DEFAULT 1 -- one\n  NOT NULL,\nc boolean,\nd bigint",
        "a boolean,\nc boolean,\nb bigint\n  DEFAULT 1 -- one\n  NOT NULL,\nd bigint",
    );
}

#[test]
fn the_separators_stay_in_place() {
    assert_rows_fixed(
        "a int,\nb bigint, -- of b\nc boolean,\nd int,\ne text -- of e",
        "a int,\nc boolean,\ne text, -- of e\nd int,\nb bigint -- of b",
    );
    assert_commands_fixed(
        "  ADD a boolean,\n  ADD COLUMN b bigint, -- of b\n  ADD COLUMN IF NOT EXISTS c boolean -- of c\n;",
        "  ADD a boolean,\n  ADD COLUMN IF NOT EXISTS c boolean, -- of c\n  ADD COLUMN b bigint -- of b\n;",
    );
    // Here the semicolon gets to another place in the file, because the spaces move.
    assert_commands_fixed(
        "ADD a boolean,\nADD b bigint /* of b */,\nADD c boolean;  ",
        "ADD a boolean,\nADD c boolean,  \nADD b bigint /* of b */;",
    );
}

/// Drizzle cuts a file at each `--> statement-breakpoint`. goose and sql-migrate look for a semicolon at the end of a
/// line, and a block comment behind it hides it from them.
#[test]
fn no_comment_comes_into_a_statement_or_leaves_it() {
    for commands in [
        "ADD b bigint,\nADD c boolean;--> statement-breakpoint\nSELECT 1;",
        "ADD b bigint,\nADD c boolean --> statement-breakpoint",
        "ADD b bigint, /* of b */\nADD c boolean;",
        "ADD b bigint, -- of b\nADD c boolean",
        "ADD b bigint, -- of b\nADD c boolean; -- of c\n-- of c or of the next one\nSELECT 1;",
        // With an empty statement behind it.
        "ADD b bigint,\nADD c boolean;--> statement-breakpoint\n;\nSELECT 1;",
        "ADD b bigint, /* of b */\nADD c boolean;\n\n;",
    ] {
        assert_left(&["ALTER TABLE t\nADD a boolean,\n", commands].concat());
    }
    assert_left("CREATE TABLE t (id int);\nALTER TABLE t\nADD a bigint, -- a\nADD b boolean;");
    // The last command keeps its place, also next to one that moves.
    for [commands, fixed] in [
        [
            "ADD a boolean,\nADD b bigint,\nADD c boolean,\nADD d bigint",
            "ADD a boolean,\nADD c boolean,\nADD b bigint,\nADD d bigint",
        ],
        [
            "ADD a int,\nADD b boolean,\nADD c uuid,\nADD d int",
            "ADD b boolean,\nADD c uuid,\nADD a int,\nADD d int",
        ],
    ] {
        for end in [
            ";--> statement-breakpoint\nSELECT 1;",
            "; -- of d\n-- of d or of the next one\nSELECT 1;",
            " -- of d",
        ] {
            assert_commands_fixed(&[commands, end].concat(), &[fixed, end].concat());
        }
    }
}

#[test]
fn a_file_can_end_without_a_line_end() {
    assert_fixed(
        "ALTER TABLE t\nADD a boolean,\n-- b\nADD b bigint,\nADD c boolean",
        "ALTER TABLE t\nADD a boolean,\nADD c boolean,\n-- b\nADD b bigint",
    );
    assert_fixed(
        "ALTER TABLE t\r\nADD a boolean,\r\nADD b bigint /* b */,\r\nADD c boolean;",
        "ALTER TABLE t\r\nADD a boolean,\r\nADD c boolean,\r\nADD b bigint /* b */;",
    );
    // Here another statement shares the last line.
    assert_left("ALTER TABLE t\nADD a boolean,\nADD b bigint /* b */,\nADD c boolean; SELECT 1;");
}

#[test]
fn comments_beside_a_column_and_right_above_it_go_along() {
    assert_rows_fixed(
        "a boolean,
b bigint /* before the comma, */, -- behind it

/* above c,
   in two lines */
-- and a third
c boolean, /* beside c
and on the next line */

-- above d
d bigint",
        "a boolean,
/* above c,
   in two lines */
-- and a third
c boolean, /* beside c
and on the next line */

b bigint /* before the comma, */, -- behind it

-- above d
d bigint",
    );
}

#[test]
fn a_comment_with_a_blank_line_below_is_in_the_way() {
    for rows in [
        // It can be about the column above it, or about all that follows.
        "a boolean,\n-- more\n \nb boolean,\nc bigint,\nd boolean",
        "a boolean,\n\n-- more\n \nb boolean,\nc bigint,\nd boolean",
        "a boolean,\nb bigint,\nc boolean,\n\n-- keys\n\nPRIMARY KEY (b)",
        "a boolean,\nb bigint,\n\n-- c\n\n-- and c\nc boolean",
        "-- all\n\na boolean,\nb bigint,\nc boolean",
    ] {
        assert_left(&format!("CREATE TABLE t (\n{rows}\n);"));
    }
    assert_left("ALTER TABLE t\n\n-- all\n\nADD a bigint,\nADD b boolean,\nADD c boolean;");
    // Behind the last element it stays there.
    assert_rows_fixed(
        "a boolean,\nb bigint,\nc boolean\n\n-- the end",
        "a boolean,\nc boolean,\nb bigint\n\n-- the end",
    );
}

#[test]
fn a_comment_below_its_column_is_in_the_way() {
    let table = |rows: &str| format!("CREATE TABLE t (\n{rows}\n);");
    // The last one of a group has no column below it, so they all belong to the columns above them.
    for rows in [
        "a boolean,\n-- a\nb bigint,\n-- b\nc boolean,\n-- c\n\nd bigint",
        "a boolean,\n-- a\nc boolean,\n-- c\nb bigint,\n-- b\nd boolean\n-- d",
        // Also when it is not next to the columns that move.
        "a boolean,\n-- a\nb bigint,\n-- b\nc boolean,\n-- c\nd bigint\n-- d\n-- and more",
        "a boolean,\n-- a\nb bigint,\n-- b\nc boolean,\n-- c\nd bigint,\n-- d\n\ne bigint",
        "a boolean,\nb bigint,\n\nc boolean,\nd bigint\n-- c and d",
        "a boolean, b bigint,\nc boolean, d bigint\n-- c and d",
    ] {
        assert_left(&table(rows));
    }
    let alter = "ALTER TABLE t\n  ADD a boolean,\n  ADD b bigint,\n  ADD c boolean";
    for end in [
        "\n  -- c",
        "\n  -- c\n;",
        // This one is indented, so it does not belong to the next statement.
        ";\n  -- c\nSELECT 1;",
    ] {
        assert_left(&[alter, end].concat());
    }
    // These stand behind the statement.
    assert_commands_fixed(
        "ADD a boolean,\nADD b bigint,\nADD c boolean;\n-- next\n",
        "ADD a boolean,\nADD c boolean,\nADD b bigint;\n-- next\n",
    );
    assert_fixed(
        "CREATE TABLE t (\na boolean,\nb bigint,\nc boolean,\nd bigint); -- t\n  -- t\nSELECT 1;",
        "CREATE TABLE t (\na boolean,\nc boolean,\nb bigint,\nd bigint); -- t\n  -- t\nSELECT 1;",
    );
}

#[test]
fn a_comment_that_goes_on_below_is_not_torn() {
    let table = |rows: &str| format!("CREATE TABLE t (\n{rows}\n);");
    assert_left(&table(
        "  a boolean, -- a\n             -- goes on\n  b bigint,\n  c boolean,\n  d bigint",
    ));
    assert_left(&table(
        "  a boolean,\n  b bigint,\n  c boolean, -- c\n             -- goes on\n  d bigint",
    ));
    assert_left(&table(
        "  a boolean, -- a\n             -- goes on\n  -- b\n  b bigint,\n  c boolean,\n  d bigint",
    ));
    assert_left("ALTER TABLE t\nADD a boolean,\nADD b bigint,\nADD c boolean; -- c\n   -- goes on\n\nSELECT 1;");
    // It can also go on without more space in front.
    assert_left(&table("a boolean, -- a\n-- a or b\nb bigint,\nc boolean,\nd bigint"));
    assert_left(&table("a boolean /* a */,\n-- a or b\nb bigint,\nc boolean,\nd bigint"));
    assert_left(&table("a boolean,\nb bigint,\nc boolean, -- c\n-- c or d\nd bigint"));
    // Also when it is not next to the columns that move.
    assert_left(&table(
        "x text, -- x\n-- x or y\ny text,\na boolean,\nb bigint,\nc boolean",
    ));
    assert_left(&table(
        "a boolean,\nb bigint,\nc boolean,\nd bigint, -- d\n-- d or the key\nPRIMARY KEY (b)",
    ));
    // No edit makes such a place.
    assert_left(&table("a boolean,\n-- b\nb bigint,\nc boolean -- c"));
    assert_left(&table(
        "a boolean,\nb bigint, -- b\nc boolean,\n-- the key\nPRIMARY KEY (b)",
    ));
    // An indented one belongs to the column above it, also when nothing stands beside that.
    assert_left(&table("  a boolean,\n    -- a\n  b bigint,\n  c boolean,\n  d bigint"));
    for comments in [
        "    -- a\n  -- a or b",
        "  -- b\n    -- a or b",
        "  -- b\n    -- a or b\n  -- b",
    ] {
        assert_left(&table(&format!("  a boolean,\n{comments}\n  b bigint,\n  c boolean")));
    }
    // Tabs count as other characters than spaces, however wide an editor shows them.
    assert_left(&table(
        "    a boolean,\n    b bigint,\n    c boolean,\n\t\t\t\t-- c\n    d bigint",
    ));
    assert_rows_fixed(
        "\ta boolean,\n\t-- b\n\tb bigint,\n-- c\n\tc boolean,\n\n\td bigint",
        "\ta boolean,\n-- c\n\tc boolean,\n\t-- b\n\tb bigint,\n\n\td bigint",
    );
}

#[test]
fn a_comment_stays_with_all_columns_that_it_can_be_about() {
    let table = |rows: &str| format!("CREATE TABLE t (\n{rows}\n);");
    // It would leave with the first one, whatever stands above it.
    for (head, rows, tail) in [
        (
            "CREATE TABLE t (\na boolean,\n\n",
            "b bigint,\nx int,\n\nc boolean,\nd int,\ne bigint",
            "\n);",
        ),
        (
            "CREATE TABLE t (\n",
            "a boolean,\nb bigint,\nc int,\nd smallint",
            "\n);",
        ),
        (
            "CREATE TABLE t (\na boolean,\n",
            "b bigint,\nx int,\nc boolean,\nd int,\ne bigint",
            "\n);",
        ),
        ("ALTER TABLE t\n", "ADD a bigint,\nADD b boolean,\nADD c boolean", ";\n"),
    ] {
        assert_left(&[head, "-- numbers\n", rows, tail].concat());
        let plain = analyze("V1.sql", &[head, rows, tail].concat());
        assert!(plain.findings[0].edit.is_some(), "{plain}");
    }
    for rows in [
        // Here another column would come below it.
        "CHECK (true)\n-- flags\n, a boolean\n, b bigint\n\n, c boolean",
        "a boolean,\n-- old\nb bigint,\nc bigint,\n-- new\nd boolean,\ne boolean",
        "a boolean,\nb bigint,\n-- flags\nc boolean,\nd boolean,\ne boolean",
        "-- flags\na boolean,\nb boolean,\nc bigint,\n\nd boolean",
        "a boolean,\nb bigint,\n-- c\nc boolean,\nPRIMARY KEY (a)",
        "-- the account\na boolean,\nb bigint,\n-- c\nc boolean",
        // A column would leave it for the group of another one.
        "-- all\n\na text,\n\nx boolean,\n-- numbers\nb bigint,\nc boolean,\nd bigint",
        // The blank line that comes along would part it from others.
        "-- numbers\na boolean,\nb bigint,\nc bigint,\n\n-- d\nd boolean",
    ] {
        assert_left(&table(rows));
    }
    // A column can leave it, and the whole group can move.
    assert_rows_fixed(
        "a boolean,\n-- b\nb bigint,\nx boolean",
        "a boolean,\nx boolean,\n-- b\nb bigint",
    );
    assert_rows_fixed(
        "a text,\n\n-- numbers\nid bigint,\nb bigint,\n\nc text",
        "a text,\n\nc text,\n\n-- numbers\nid bigint,\nb bigint",
    );
    // Also with the first of two moves.
    assert_rows_fixed(
        "a int,\n\nb bigint,\n\nc boolean,\n\n-- d\nd int,\ne text",
        "a int,\n\nc boolean,\n\ne text,\n-- d\nd int,\n\nb bigint",
    );
    // One column has its comment for itself.
    assert_rows_fixed(
        "a boolean,\n\n-- b\nb bigint,\n-- x\nx boolean",
        "a boolean,\n\n-- x\nx boolean,\n-- b\nb bigint",
    );
    assert_rows_fixed(
        "-- a\na boolean,\n-- b\nb bigint,\n-- x\nx boolean,\n\ny bigint",
        "-- a\na boolean,\n-- x\nx boolean,\n-- b\nb bigint,\n\ny bigint",
    );
    // None is about a constraint below the columns.
    assert_rows_fixed(
        "a boolean,\n-- b\nb bigint,\n-- x\nx boolean,\nPRIMARY KEY (a)",
        "a boolean,\n-- x\nx boolean,\n-- b\nb bigint,\nPRIMARY KEY (a)",
    );
}

/// In an ALTER TABLE a generated column parts the columns that can change places.
#[test]
fn a_comment_can_be_about_columns_of_another_list() {
    let generated = "ADD g int GENERATED ALWAYS AS (b * 2) STORED";
    // Two columns would come below the first comment.
    assert_left(&format!(
        "ALTER TABLE t\n-- sums\nADD b bigint,\n{generated},\nADD c boolean,\nADD d bigint,\n\nADD e boolean;"
    ));
    // The generated one would come below another one.
    assert_left(&format!(
        "CREATE TABLE t (id bigint);\nALTER TABLE t\n-- a\nADD a boolean,\n-- sums\nADD b bigint,\n{generated};"
    ));
    // Here one stands below its column.
    assert_left(&format!(
        "ALTER TABLE t\nADD b bigint,\n-- b\n\n{generated},\nADD c bigint,\nADD d boolean,\nADD e boolean;"
    ));
    assert_commands_fixed(
        &format!("-- b\nADD b bigint,\n-- g\n{generated},\n-- c\nADD c bigint,\n-- d\nADD d boolean;"),
        &format!("-- b\nADD b bigint,\n-- d\nADD d boolean,\n-- g\n{generated},\n-- c\nADD c bigint;"),
    );
}

#[test]
fn all_that_is_no_column_stays() {
    assert_rows_fixed(
        "a boolean,\nb bigint,\nCHECK (b > 0), -- b\nc boolean,\nd bigint,\nPRIMARY KEY (d)",
        "a boolean,\nc boolean,\nb bigint,\nCHECK (b > 0), -- b\nd bigint,\nPRIMARY KEY (d)",
    );
    assert_commands_fixed(
        "DROP COLUMN x,\nADD a boolean,\nALTER y SET NOT NULL,\nADD b bigint,\nADD c boolean,\nADD PRIMARY KEY (a);",
        "DROP COLUMN x,\nADD a boolean,\nALTER y SET NOT NULL,\nADD c boolean,\nADD b bigint,\nADD PRIMARY KEY (a);",
    );
    for name in ["addresses", "IF EXISTS ONLY t", "if/* now */exists \"my only\""] {
        let alter = |commands: &str| format!("ALTER TABLE {name}\n{commands};\n");
        assert_fixed(
            &alter("  ADD a bigint,\n  ADD b boolean,\n  ADD c boolean"),
            &alter("  ADD b boolean,\n  ADD c boolean,\n  ADD a bigint"),
        );
    }
}

#[test]
fn the_end_is_in_front_of_the_constraints() {
    assert_rows_fixed(
        "a int,\nb bigint,\nc boolean,\nd int,\ne text,\n\nPRIMARY KEY (a)",
        "a int,\nc boolean,\ne text,\nd int,\nb bigint,\n\nPRIMARY KEY (a)",
    );
}

#[test]
fn a_whole_group_takes_its_blank_line_along() {
    assert_rows_fixed(
        "a text,\n\nid bigint,\nb bigint,\n\nc text",
        "a text,\n\nc text,\n\nid bigint,\nb bigint",
    );
    assert_commands_fixed(
        "\n  ADD x int,\n\n  ADD a bigint,\n\n  ADD b text;",
        "\n  ADD b text,\n\n  ADD x int,\n\n  ADD a bigint;",
    );
    // To the end.
    assert_rows_fixed(
        "a boolean,\n\nb bigint,\n\nc boolean,\nd boolean",
        "a boolean,\n\nc boolean,\nd boolean,\n\nb bigint",
    );
    assert_commands_fixed(
        "ADD a boolean,\n\nADD b bigint,\n\nADD c boolean\n;",
        "ADD a boolean,\n\nADD c boolean,\n\nADD b bigint\n;",
    );
    assert_commands_fixed(
        "ADD a boolean,\n\nADD b bigint,\nADD c bigint,\n\nADD d boolean,\nADD e boolean,\nADD f boolean;",
        "ADD a boolean,\n\nADD d boolean,\nADD e boolean,\nADD f boolean,\n\nADD b bigint,\nADD c bigint;",
    );
    assert_commands_fixed(
        "ADD x boolean,\nADD y boolean,\nADD z boolean,\n\nADD a bigint,\nADD b bigint,\n\nADD c boolean,\nADD d boolean;",
        "ADD x boolean,\nADD y boolean,\nADD z boolean,\n\nADD c boolean,\nADD d boolean,\n\nADD a bigint,\nADD b bigint;",
    );
    // In two steps.
    assert_commands_fixed(
        "ADD a int2,\n\nADD b boolean,\nADD c timestamptz,\n\nADD d int2,\nADD e int;",
        "ADD b boolean,\nADD a int2,\n\nADD d int2,\nADD e int,\n\nADD c timestamptz;",
    );
    assert_commands_fixed(
        "ADD a uuid,\nADD b bigint,\n\nADD c int2,\nADD d int2,\nADD e bigint,\n\nADD f uuid,\nADD g boolean,\nADD h int2;",
        "ADD a uuid,\n\nADD f uuid,\nADD g boolean,\nADD c int2,\nADD d int2,\nADD h int2,\n\nADD b bigint,\nADD e bigint;",
    );
    // The first group takes the one below it.
    assert_commands_fixed(
        "ADD a bigint,\n\nADD b boolean,\nADD c boolean;",
        "ADD b boolean,\nADD c boolean,\n\nADD a bigint;",
    );
    assert_commands_fixed(
        "ADD a bigint,\n\nADD b bigint,\n\nADD c boolean,\nADD d boolean,\nADD e boolean;",
        "ADD c boolean,\nADD d boolean,\nADD e boolean,\n\nADD a bigint,\n\nADD b bigint;",
    );
    // All kinds of blank lines.
    assert_commands_fixed(
        "ADD a boolean,\r\n\r\nADD b bigint,\r\n  \r\n\t\nADD c boolean;",
        "ADD a boolean,\r\n\r\nADD c boolean,\r\n  \r\n\t\nADD b bigint;",
    );
    // In another order than before.
    assert_commands_fixed(
        "ADD a bigint,\n\nADD b int,\nADD c text;",
        "ADD c text,\nADD b int,\n\nADD a bigint;",
    );
    // Two columns in one group, and in one each.
    assert_rows_fixed(
        "a boolean,\nb int,\nc bigint,\n\nd boolean,\ne boolean",
        "a boolean,\nd boolean,\ne boolean,\n\nb int,\nc bigint",
    );
    assert_rows_fixed(
        "a boolean,\nb int,\nc bigint,\n\nd boolean,\n\ne boolean",
        "a boolean,\nd boolean,\n\ne boolean,\n\nb int,\nc bigint",
    );
}

#[test]
fn the_blank_lines_around_a_part_of_a_group_stay() {
    assert_rows_fixed(
        "a text,\n\nb bigint,\nc text,\n\nd text",
        "a text,\n\nc text,\n\nd text,\nb bigint",
    );
    assert_rows_fixed(
        "a boolean,\n\nb bigint,\nc text,\n\nd boolean,\ne bigint",
        "a boolean,\n\nc text,\n\nd boolean,\nb bigint,\ne bigint",
    );
    assert_rows_fixed(
        "a bigint,\nb boolean,\n\nc bigint,\nd boolean",
        "a bigint,\nc bigint,\nb boolean,\n\nd boolean",
    );
}

#[test]
fn several_columns_on_a_line_move_without_it() {
    assert_fixed(
        "CREATE TABLE t (a bigint, b numeric(9, 2),  c bigint ,d int);",
        "CREATE TABLE t (a bigint, c bigint,  d int ,b numeric(9, 2));",
    );
    assert_fixed(
        "CREATE TABLE t (a boolean, b bigint,\n  c boolean, d bigint)",
        "CREATE TABLE t (a boolean, c boolean,\n  b bigint, d bigint)",
    );
    assert_fixed(
        "CREATE TABLE t (\n    a boolean\n  , b bigint\n  , c boolean\n  , d bigint\n);",
        "CREATE TABLE t (\n    a boolean\n  , c boolean\n  , b bigint\n  , d bigint\n);",
    );
    assert_fixed(
        "alter table t add a boolean, add column b bigint,\nadd c boolean",
        "alter table t add a boolean, add c boolean,\nadd column b bigint",
    );
    let next = ";\n-- of the next statement\nSELECT 1;";
    assert_fixed(
        &["ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean", next].concat(),
        &["ALTER TABLE t ADD a boolean, ADD c boolean, ADD b bigint", next].concat(),
    );
    // The last line of the file has no end that could move.
    assert_fixed(
        "ALTER TABLE t\nADD a boolean,\nADD b bigint,\nADD c boolean",
        "ALTER TABLE t\nADD a boolean,\nADD c boolean,\nADD b bigint",
    );
}

#[test]
fn a_comment_on_a_line_that_columns_share_is_in_the_way() {
    assert_left("CREATE TABLE t (a boolean, b bigint, -- of a or b\nc boolean, d bigint);");
    assert_left("CREATE TABLE t (a boolean, /* of b */ b bigint, c boolean);");
    assert_left("CREATE TABLE t (a boolean, b bigint, c boolean /* of c */);");
    assert_left("ALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean; -- of c or of all");
    assert_left(
        "CREATE TABLE t (\n  id bigint\n  -- of a\n  , a boolean\n  , b bigint\n  , c boolean\n  , d bigint\n);",
    );
    assert_left("ALTER TABLE t\n  DROP x\n  -- of a\n  , ADD a bigint\n  , ADD b boolean\n  , ADD c boolean;");
    // Also beside a column that stays, because it can be about all of the line.
    assert_left("CREATE TABLE t (\n  a boolean,\n  b bigint,\n  c boolean, d bigint -- of c and d\n);");
    assert_left("CREATE TABLE t (\n  a boolean,\n  b bigint, c text, -- what it costs\n  d boolean\n);");
    assert_left("CREATE TABLE t (\n  /* what it costs */ a text, b bigint,\n  c bigint, d int\n);");
    // Above the line it can be about all columns on it.
    assert_left("CREATE TABLE t (\n  -- sensor\n  a int, b bigint,\n  c int, d bigint\n);");
    assert_fixed(
        "CREATE TABLE t (\n  -- sensor\n  s bigint,\n  a int, b bigint,\n  c int, d bigint\n);",
        "CREATE TABLE t (\n  -- sensor\n  s bigint,\n  b bigint, a int,\n  c int, d bigint\n);",
    );
    assert_fixed(
        "CREATE TABLE t (\n  a boolean, b bigint, c boolean,\n  -- of d\n  d bigint\n);",
        "CREATE TABLE t (\n  a boolean, c boolean, b bigint,\n  -- of d\n  d bigint\n);",
    );
    assert_fixed(
        "-- sensor\nALTER TABLE t ADD a int, ADD b bigint,\n  ADD c int;",
        "-- sensor\nALTER TABLE t ADD a int, ADD c int,\n  ADD b bigint;",
    );
    assert_fixed(
        "CREATE TABLE t ( -- first\nx boolean, /* of x */\na boolean, b bigint, c boolean\n); -- last",
        "CREATE TABLE t ( -- first\nx boolean, /* of x */\na boolean, c boolean, b bigint\n); -- last",
    );
}

#[test]
fn quotes_and_brackets_hide_what_looks_like_a_separator() {
    assert_rows_fixed(
        r#""a, (" boolean DEFAULT false,
b text DEFAULT ', -- (
, x boolean,' NOT NULL,
c bigint CHECK (c IN (1, 2)), -- it's fine
d text DEFAULT E'\', (',
"é" text DEFAULT $a$, ')$a$,
f int[] DEFAULT ARRAY[1, 2]"#,
        r#""a, (" boolean DEFAULT false,
b text DEFAULT ', -- (
, x boolean,' NOT NULL,
d text DEFAULT E'\', (',
"é" text DEFAULT $a$, ')$a$,
f int[] DEFAULT ARRAY[1, 2],
c bigint CHECK (c IN (1, 2)) -- it's fine"#,
    );
}

#[test]
fn line_ends_and_a_byte_order_mark_stay() {
    assert_fixed(
        "\u{feff}-- é\r\nCREATE TABLE t (\r\n  a boolean,\r\n  b bigint, -- b\r\n  c boolean,\r\n  d bigint\r\n);\r\n",
        "\u{feff}-- é\r\nCREATE TABLE t (\r\n  a boolean,\r\n  c boolean,\r\n  b bigint, -- b\r\n  d bigint\r\n);\r\n",
    );
    assert_fixed(
        "\u{feff}CREATE TABLE t (a boolean, b bigint, c boolean, d bigint);",
        "\u{feff}CREATE TABLE t (a boolean, c boolean, b bigint, d bigint);",
    );
}

#[test]
fn each_statement_has_an_edit_of_its_own() {
    let columns = |a, b, c, d| format!("({a} boolean, {b}, {c}, {d} bigint)");
    let [b, c] = ["b bigint", "c boolean"];
    let [wasteful, fine] = [columns("a", b, c, "d"), columns("a", c, b, "d")];
    // The table that comes first in the file comes last in the alphabet.
    assert_fixed(
        &format!("SELECT 'x'; CREATE TABLE u {wasteful}; CREATE TABLE t {wasteful};"),
        &format!("SELECT 'x'; CREATE TABLE u {fine}; CREATE TABLE t {fine};"),
    );
    // Also when both are about the same table.
    let sources = [
        SqlSource::new("V1.sql", format!("CREATE TABLE t {wasteful};")),
        SqlSource::new("V2.sql", "ALTER TABLE t ADD e boolean, ADD f bigint, ADD g boolean;"),
    ];
    let findings = analyze_sources(&sources, &Config::default()).unwrap().findings;
    let edits = findings.iter().filter(|finding| finding.edit.is_some());
    assert_eq!(edits.count(), 2);
}

/// Each edit is checked with the rest of its statement as it stands, and two together could break what each one keeps.
#[test]
fn a_statement_gets_one_edit_at_a_time() {
    let alter = |commands: &str| format!("CREATE TABLE t (id bigint);\nALTER TABLE t\n{commands};\n");
    let assert_next = |commands: &str, next: &str| {
        let analysis = analyze("V1.sql", &alter(commands));
        let edits = analysis.findings.iter().filter(|finding| finding.edit.is_some());
        assert_eq!(edits.count(), 1, "{commands}");
        assert_eq!(after_edits(&alter(commands), &analysis), alter(next));
    };
    let assert_fine = |commands: &str| assert_eq!(analyze("V1.sql", &alter(commands)).findings, []);
    // A generated column stays behind those that it uses, so it parts the others.
    let sum = "ADD d bigint,\nADD g bigint GENERATED ALWAYS AS (b + d) STORED, -- sum\nADD e boolean";
    let steps = [
        format!("ADD a boolean,\nADD b bigint,\nADD c boolean,\n{sum},\nADD f bigint,\nADD h boolean"),
        format!("ADD b bigint,\nADD a boolean,\nADD c boolean,\n{sum},\nADD f bigint,\nADD h boolean"),
        format!("ADD b bigint,\nADD a boolean,\nADD c boolean,\n{sum},\nADD h boolean,\nADD f bigint"),
    ];
    assert_next(&steps[0], &steps[1]);
    assert_next(&steps[1], &steps[2]);
    assert_fine(&steps[2]);
    // Here one is enough. Both would leave two blank lines in a row, or the comment of `c` below the one of `a`.
    let generated = "ADD g int GENERATED ALWAYS AS (1) STORED";
    let plain = format!("{generated},\n\nADD c boolean,\nADD d int2,\nADD e boolean");
    let commented = format!("{generated},\n-- c\nADD c boolean,\n\nADD d int2,\nADD e boolean");
    for [commands, next] in [
        [
            format!("ADD a boolean,\n\nADD b bigint,\n{plain}"),
            format!("ADD b bigint,\nADD a boolean,\n\n{plain}"),
        ],
        [
            format!("ADD a boolean, -- a\nADD b bigint,\n{commented}"),
            format!("ADD b bigint,\nADD a boolean, -- a\n{commented}"),
        ],
    ] {
        assert_next(&commands, &next);
        assert_fine(&next);
    }
    // One that is refused is not in the way of the other one.
    assert_next(
        &format!("ADD a boolean,\n-- b\nADD b bigint,\n{generated},\n\nADD c boolean,\nADD d int2,\nADD e boolean"),
        &format!("ADD a boolean,\n-- b\nADD b bigint,\n\nADD c boolean,\nADD e boolean,\nADD d int2,\n{generated}"),
    );
}

/// With IF NOT EXISTS Postgres adds the first one and skips the other, so an edit could change the type.
#[test]
fn a_second_column_of_the_same_name_is_in_the_way() {
    let alter = |a: &str, c: &str| {
        format!("ALTER TABLE t\nADD {a} bigint,\nADD b boolean,\nADD IF NOT EXISTS {c} int,\nADD d boolean;")
    };
    assert_left(&alter("IF NOT EXISTS a", "a"));
    assert_left(&alter("a", "A"));
    assert!(analyze("V1.sql", &alter("a", "c")).findings[0].edit.is_some());
}

#[test]
fn columns_of_several_statements_are_left() {
    let add = |columns: &str| format!("ALTER TABLE t\n{columns};\n");
    assert_left(&[add("ADD a boolean,\nADD b bigint"), add("ADD c boolean")].concat());
    // The place of `e` in its statement is a place of `b` in the first one.
    assert_left(
        &[
            add("ADD a bigint, ADD b boolean, ADD c boolean"),
            add("ADD d boolean, ADD e boolean"),
        ]
        .concat(),
    );
    // Columns that stay where they are can come from anywhere.
    let table = "CREATE TABLE t (id bigint);\n".to_string() + &add("ADD x bigint");
    assert_fixed(
        &(table.clone() + &add("ADD a boolean,\nADD b bigint,\nADD c boolean")),
        &(table + &add("ADD b bigint,\nADD a boolean,\nADD c boolean")),
    );
}

#[test]
fn a_use_by_position_leaves_the_order_alone() {
    let table = "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint);";
    let insert = "INSERT INTO t VALUES (true, 1, true, 2);";
    let body = format!("AS $$ BEGIN {insert} END $$ LANGUAGE plpgsql;");
    for user in [
        insert.to_string(),
        "COPY t FROM stdin;".to_string(),
        format!("DO $$ BEGIN {insert} END $$;"),
        format!("CREATE FUNCTION f() RETURNS trigger {body}"),
        format!("CREATE PROCEDURE p() {body}"),
    ] {
        assert_left(&format!("{table}\n{user}"));
        let sources = [SqlSource::new("V1.sql", table), SqlSource::new("V2.sql", user)];
        let analysis = analyze_sources(&sources, &Config::default()).unwrap();
        assert_eq!(analysis.findings[0].edit, None);
    }
}

#[test]
fn some_statements_are_left_alone() {
    let table = "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint)";
    assert_left(&format!("DO $$ BEGIN {table}; END $$;"));
    assert_left(&format!("DO $$\nBEGIN\n{};\nEND $$;", table.replace(", ", ",\n")));
    assert_left(&format!("Create Schema s {table};"));
    assert_fixed(
        "CREATE TABLE s.t (a boolean, b bigint, schema boolean);",
        "CREATE TABLE s.t (a boolean, schema boolean, b bigint);",
    );
    // What stands for the broken bytes has another length than they have in the file.
    let sources = [SqlSource::from_bytes(
        "V1.sql",
        [b"-- \xe9\n", table.as_bytes()].concat(),
    )];
    let analysis = analyze_sources(&sources, &Config::default()).unwrap();
    assert_eq!(analysis.findings[0].edit, None);
}

/// The last check in front of an edit.
#[test]
fn a_statement_counts_only_with_its_elements_in_order() {
    let old = "CREATE TABLE t (\na int, -- a\nb numeric(9, 2)\n)";
    let new = "CREATE TABLE t (\nb numeric(9, 2),\na int -- a\n)";
    let check = |new: &str, order: &[usize]| is_right(old, new, order, &[0].into());
    assert!(check(new, &[1, 0]));
    assert!(check(old, &[0, 1]));
    assert!(!check(new, &[0, 1]));
    assert!(!check(new, &[1]));
    assert!(!check(&new.replace("a int", "a int, c int"), &[1, 0]));
    assert!(!check(&new.replace("a int", "a int int"), &[1, 0]));
    assert!(!check(&format!("{new})"), &[1, 0]));
}

/// A comment beside such a comma can be about the column above it, which would move without this line.
#[test]
fn a_comma_on_a_line_of_its_own_is_in_the_way() {
    assert_left("CREATE TABLE t (\na boolean\n,\nb bigint\n,\nc boolean\n,\nd bigint\n);");
    assert_left("CREATE TABLE t (\na boolean\n, -- a\nb bigint\n, -- b\nc boolean\n);");
    assert_left("CREATE TABLE t (\na boolean\n/* a */ ,\nb bigint\n/* b */ ,\nc boolean\n);");
    assert_left("CREATE TABLE t (\na boolean,\nb bigint,\nc boolean\n\n, -- c\nPRIMARY KEY (b)\n);");
}

/// The edit counts in bytes of the source that has the finding.
#[test]
fn an_edit_belongs_to_its_source() {
    let sources = [
        SqlSource::new(
            "V2.sql",
            "-- é\nALTER TABLE t ADD a boolean, ADD b bigint, ADD c boolean;\nSELECT ${unreadable};",
        ),
        SqlSource::new("V1.sql", "CREATE TABLE t (id bigint);"),
    ];
    let analysis = analyze_sources(&sources, &Config::default()).unwrap();
    let [finding] = &analysis.findings[..] else {
        panic!("{analysis}");
    };
    let edit = finding.edit.as_ref().unwrap();
    assert_eq!(finding.origin.source, "V2.sql");
    assert_eq!(
        &sources[0].sql[edit.byte_start..edit.byte_end],
        "ADD b bigint, ADD c boolean"
    );
    assert_eq!(edit.text, "ADD c boolean, ADD b bigint");
}

/// A later migration changes the table, so its second edit comes after the first one.
#[test]
fn a_run_goes_on_until_no_edit_is_left() {
    let old = "CREATE TABLE old (a boolean, b bigint, c boolean, d bigint);";
    let new = "CREATE TABLE new (\n  a boolean,\n  b bigint,\n  c text,\n  d bigint,\n  e int\n);";
    let drop = "ALTER TABLE new DROP COLUMN b;";
    let last = "CREATE TABLE last (a boolean, b bigint, c boolean, d bigint);";
    let sources = [("V4.sql", last), ("V3.sql", drop), ("V1.sql", old), ("V2.sql", new)];
    let sources = sources.map(|(name, sql)| SqlSource::new(name, sql));
    let config = Config {
        after: Some("1".parse().unwrap()),
        ..Config::default()
    };
    let fixed = fix_sources(&sources, &config).unwrap();
    let made: Vec<String> = fixed.made.iter().map(|f| format!("{}: {}", f.origin, f.fix)).collect();
    assert_eq!(
        made,
        [
            "V2.sql:1: move e above d",
            "V4.sql:1: move c above b",
            "V2.sql:1: move b above d"
        ]
    );
    let sql: Vec<&str> = fixed.sources.iter().map(|source| source.sql.as_str()).collect();
    let new = "CREATE TABLE new (\n  a boolean,\n  c text,\n  e int,\n  b bigint,\n  d bigint\n);";
    let last = "CREATE TABLE last (a boolean, c boolean, b bigint, d bigint);";
    assert_eq!(sql, [last, drop, old, new]);
    assert_eq!(fixed.analysis, analyze_sources(&fixed.sources, &config).unwrap());
    assert_eq!(fixed.analysis.findings, []);
}

/// An edit can give an older table another best order, and a migration that has run must not change.
#[test]
fn a_run_changes_an_older_file_only_if_it_has_not_run() {
    let table = "CREATE TABLE t (a date, b boolean, c bigint, d bigint, e boolean, f integer, g boolean, h uuid);";
    let more = "ALTER TABLE t ADD i integer, ADD j timestamptz, ADD k numeric, ADD l date;";
    let sources = [SqlSource::new("V1.sql", table), SqlSource::new("V2.sql", more)];
    let places = |findings: &[Finding]| -> Vec<String> { findings.iter().map(|f| f.origin.to_string()).collect() };
    let config = |after: Option<&str>| Config {
        after: after.map(|version| version.parse().unwrap()),
        ..Config::default()
    };
    let check = analyze_sources(&sources, &config(None)).unwrap();
    assert_eq!(places(&check.findings), ["V2.sql:1"]);
    for (after, expected) in [(None, &["V2.sql:1", "V1.sql:1"][..]), (Some("1"), &["V2.sql:1"])] {
        let fixed = fix_sources(&sources, &config(after)).unwrap();
        assert_eq!(places(&fixed.made), expected, "{after:?}");
    }
}

/// The name of a finding would stand for both.
#[test]
fn a_run_needs_a_name_for_each_source() {
    let table = |name: &str, columns: &str| SqlSource::new(name, format!("CREATE TABLE t ({columns});"));
    let wasteful = "a boolean, b bigint, c boolean, d bigint";
    let twins = [
        table("x.sql", "a int"),
        table("y.sql", "a int"),
        table("x.sql", wasteful),
    ];
    let error = fix_sources(&twins, &Config::default()).unwrap_err();
    assert_eq!(error.to_string(), "two sources have the name x.sql");
}
