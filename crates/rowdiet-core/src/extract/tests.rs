use super::*;

#[test]
fn some_statements_use_columns_by_position() {
    let uses = |sql: &str| {
        let (start, uses) = used_by_position(sql).unwrap_or_default();
        let uses: Vec<String> = uses
            .iter()
            .map(|(part, table)| format!("{part} {}", table.display))
            .collect();
        (start, uses.join(", "))
    };
    for (sql, expected) in [
        ("INSERT INTO s.T VALUES (1)", "INSERT s.T"),
        ("insert into s.T values(1)", "INSERT s.T"),
        ("INSERT INTO s.T AS new VALUES (1)", "INSERT s.T"),
        ("INSERT INTO s.T OVERRIDING SYSTEM VALUE VALUES (1)", "INSERT s.T"),
        ("INSERT INTO s.T SELECT 1", "INSERT s.T"),
        ("INSERT INTO s.T TABLE old", "INSERT s.T"),
        ("INSERT INTO s.T WITH x AS (SELECT 1) SELECT * FROM x", "INSERT s.T"),
        ("COPY s.T FROM stdin", "COPY s.T"),
        ("COPY s.T FROM '/tmp/t.csv' WITH (FORMAT csv)", "COPY s.T"),
        (
            "INSERT INTO s.T(SELECT DISTINCT * FROM old WHERE a)",
            "INSERT and the SELECT * s.T, INSERT and the SELECT * old",
        ),
        ("INSERT INTO s.T SELECT * FROM s.T", "INSERT and the SELECT * s.T"),
        ("INSERT INTO s.T (a) SELECT * FROM old", "SELECT * old"),
        ("INSERT INTO s.T (a) VALUES (1)", ""),
        ("INSERT INTO s.T(a, b) SELECT 1, 2", ""),
        ("INSERT INTO s.T (a) SELECT count(*) FROM old", ""),
        ("INSERT INTO s.T (a) SELECT * - 1 FROM old", ""),
        ("INSERT INTO s.T (a) VALUES (1) RETURNING (SELECT * FROM old)", ""),
        ("INSERT INTO s.T AS new (a) VALUES (1)", ""),
        ("INSERT INTO s.T DEFAULT VALUES", ""),
        ("COPY s.T (a) FROM stdin", ""),
        ("COPY s.T TO stdout", ""),
        ("COPY (SELECT a FROM s.T) TO stdout", ""),
    ] {
        assert_eq!(uses(sql), (0, expected.to_string()), "{sql}");
        let behind_a_query = format!("WITH x AS (SELECT 1) {sql}");
        assert_eq!(uses(&behind_a_query), (21, expected.to_string()), "{sql}");
    }
    for sql in [
        "SELECT 'INSERT INTO s.T VALUES (1)'",
        "UPDATE s.T SET a = 1",
        "GRANT INSERT ON s.T TO app",
    ] {
        assert_eq!(uses(sql).1, "", "{sql}");
    }
}

mod sniffing {
    use super::*;

    fn creates(display: &str, key: &str) -> Option<Sniff> {
        let (display, key) = (display.to_string(), key.to_string());
        Some(Sniff::CreateTable(RawName { display, key }))
    }

    fn alters(display: &str, key: &str) -> Option<Sniff> {
        let (display, key) = (display.to_string(), key.to_string());
        Some(Sniff::AlterTable(RawName { display, key }))
    }

    #[test]
    fn finds_the_table_behind_its_keywords() {
        assert_eq!(sniff("CREATE TABLE t(x int)"), creates("t", "t"));
        assert_eq!(sniff("create Unlogged table t (x int)"), creates("t", "t"));
        assert_eq!(sniff("CREATE TABLE IF NOT EXISTS s.T (x int)"), creates("s.T", "s.t"));
        assert_eq!(
            sniff("CREATE /* new */ TABLE -- the first\n t (x int)"),
            creates("t", "t")
        );
        assert_eq!(sniff("ALTER TABLE t ADD nope"), alters("t", "t"));
        assert_eq!(sniff("ALTER TABLE ONLY s.Big_T whatever"), alters("s.Big_T", "s.big_t"));
        assert_eq!(sniff("ALTER TABLE IF EXISTS ONLY t DROP y"), alters("t", "t"));
    }

    #[test]
    fn reads_every_kind_of_name() {
        let quoted = "\"My Schema\".\"Pay (ment\"";
        assert_eq!(
            sniff(&format!("CREATE TABLE {quoted}(x int)")),
            creates(quoted, "My Schema.Pay (ment")
        );
        assert_eq!(
            sniff("CREATE TABLE \u{fc}bung (x int)"),
            creates("\u{fc}bung", "\u{fc}bung")
        );
        assert_eq!(
            sniff("CREATE TABLE ${schema}.T (x int)"),
            creates("${schema}.T", "${schema}.t")
        );
        let template = "{{ index .Options \"Schema\" }}.t";
        assert_eq!(
            sniff(&format!("ALTER TABLE {template} ADD x int")),
            alters(template, "{{ index .options Schema }}.t")
        );
        assert_eq!(
            sniff("CREATE TABLE {{ open (x int)"),
            creates("{{ open (x int)", "{{ open (x int)")
        );
    }

    #[test]
    fn looks_behind_other_text() {
        assert_eq!(sniff("{% if x %}\nCREATE TABLE t (a int)"), creates("t", "t"));
        assert_eq!(sniff("GO\nCREATE TABLE t (a int)"), creates("t", "t"));
        assert_eq!(sniff("CREATE SCHEMA app CREATE TABLE t (a int)"), creates("t", "t"));
    }

    #[test]
    fn leaves_what_changes_no_column() {
        for sql in [
            "ALTER TABLE t ATTACH PARTITION p FOR VALUES IN (1)",
            "ALTER TABLE t OWNER TO ${owner}",
            "ALTER TABLE t ADD CONSTRAINT c EXCLUDE USING gist (a WITH =), VALIDATE CONSTRAINT c",
            "ALTER TABLE t ALTER COLUMN a SET STATISTICS 100, ALTER b DROP IDENTITY",
            "ALTER TABLE t ALTER b DROP EXPRESSION, SET UNLOGGED",
            "ALTER TABLE t ALTER a ADD GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME s)",
        ] {
            assert_eq!(sniff(sql), None, "{sql}");
        }
        for sql in [
            "ALTER TABLE t",
            "ALTER TABLE t ${changes}",
            "ALTER TABLE t MODIFY a bigint",
            "ALTER TABLE t RENAME a TO b",
            "ALTER TABLE t ALTER a TYPE text",
            "ALTER TABLE t ALTER a SET DATA TYPE text",
            "ALTER TABLE t ALTER b SET STATISTICS 100, ADD a int",
            "ALTER TABLE t DROP a, SET LOGGED",
        ] {
            assert_eq!(sniff(sql), alters("t", "t"), "{sql}");
        }
    }

    #[test]
    fn leaves_everything_else() {
        for sql in [
            "DO $$ x $$",
            "CREATE INDEX i ON t (a)",
            "CREATE TEMP TABLE t (a int) nonsense",
            "CREATE FUNCTION f() AS $$ CREATE TABLE t (a int) $$ nonsense",
            "GRANT nonsense -- CREATE TABLE t (a int)",
            "CREATE TABLE",
        ] {
            assert_eq!(sniff(sql), None, "{sql}");
        }
    }
}

#[test]
fn names_print_as_sql_writes_them() {
    for plain in ["id", "a_1$", "_x", "\u{fc}bung", "user"] {
        assert_eq!(spelled(plain), plain);
    }
    for (name, written) in [
        ("createdAt", "\"createdAt\""),
        ("Total, net", "\"Total, net\""),
        ("a\"b", "\"a\"\"b\""),
        ("1st", "\"1st\""),
        ("$1", "\"$1\""),
        ("", "\"\""),
    ] {
        assert_eq!(spelled(name), written);
    }
}
