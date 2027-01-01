use super::*;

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
