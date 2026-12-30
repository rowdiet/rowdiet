use super::*;

fn one(sql: &str) -> DdlOp {
    let ops = extract(sql).expect(sql);
    assert_eq!(ops.len(), 1, "{sql}");
    ops.into_iter().next().unwrap()
}

fn create_columns(sql: &str) -> Vec<RawColumn> {
    match one(sql) {
        DdlOp::CreateTable { columns, .. } => columns,
        other => panic!("expected CreateTable, got {other:?}"),
    }
}

fn col_type(coldef: &str) -> TypeRef {
    let cols = create_columns(&format!("CREATE TABLE t (c {coldef})"));
    cols.into_iter().next().unwrap().type_ref
}

#[test]
fn type_mapping_spot_checks() {
    assert_eq!(col_type("bigint").key, "int8");
    assert_eq!(col_type("int8").key, "int8");
    assert_eq!(col_type("smallint").key, "int2");
    assert_eq!(col_type("double precision").key, "float8");
    assert_eq!(col_type("real").key, "float4");
    assert_eq!(col_type("boolean").key, "bool");
    assert_eq!(col_type("timestamptz").key, "timestamptz");
    assert_eq!(col_type("timestamp with time zone").key, "timestamptz");
    assert_eq!(col_type("timestamp(6) without time zone").key, "timestamp");
    assert_eq!(col_type("time(3) with time zone").key, "timetz");
    assert_eq!(col_type("numeric(10,2)").key, "numeric");
    assert_eq!(col_type("decimal(12,4)").key, "numeric");
    assert_eq!(col_type("bit varying(8)").key, "varbit");
    assert_eq!(col_type("bit(4)").key, "bit");
    assert_eq!(col_type("uuid").key, "uuid");
    assert_eq!(col_type("bytea").key, "bytea");
    assert_eq!(col_type("jsonb").key, "jsonb");
    assert_eq!(col_type("interval").key, "interval");
    assert_eq!(col_type("point").key, "point");
    assert_eq!(col_type("tsvector").key, "tsvector");
}

#[test]
fn char_types_and_typmods() {
    let vc = col_type("varchar(255)");
    assert_eq!((vc.key.as_str(), vc.char_len), ("varchar", Some(255)));
    let cv = col_type("character varying(31)");
    assert_eq!((cv.key.as_str(), cv.char_len), ("varchar", Some(31)));
    let bare = col_type("varchar");
    assert_eq!((bare.key.as_str(), bare.char_len), ("varchar", None));
    let c10 = col_type("char(10)");
    assert_eq!((c10.key.as_str(), c10.char_len), ("bpchar", Some(10)));
    let c = col_type("char");
    assert_eq!((c.key.as_str(), c.char_len), ("bpchar", Some(1)));
    let quoted = col_type("\"char\"");
    assert_eq!(quoted.key, "pgchar");
}

#[test]
fn arrays() {
    let a = col_type("int[]");
    assert_eq!((a.key.as_str(), a.dims), ("int4", 1));
    let b = col_type("bigint[]");
    assert_eq!((b.key.as_str(), b.dims), ("int8", 1));
    let c = col_type("double precision[][]");
    assert_eq!((c.key.as_str(), c.dims), ("float8", 2));
    let d = col_type("numeric(10,2)[]");
    assert_eq!((d.key.as_str(), d.dims), ("numeric", 1));
}

#[test]
fn custom_and_qualified_types() {
    assert_eq!(col_type("my_schema.status_enum").key, "status_enum");
    assert_eq!(col_type("public.us_postal_code").key, "us_postal_code");
    assert_eq!(col_type("pg_catalog.text").key, "text");
    assert_eq!(col_type("citext").key, "citext");
    assert_eq!(col_type("vector(768)").key, "vector");
    assert_eq!(col_type("\"MixedCaseType\"").key, "MixedCaseType");
    assert_eq!(col_type("tstzrange").key, "tstzrange");
    assert_eq!(col_type("serial").key, "serial");
    assert_eq!(col_type("money").key, "money");
    assert_eq!(col_type("inet").key, "inet");
    assert_eq!(col_type("oid").key, "oid");
    assert_eq!(col_type("xml").key, "xml");
}

#[test]
fn not_null_detection() {
    let cols = create_columns(
        "CREATE TABLE t (a int NOT NULL, b int, c uuid PRIMARY KEY, d int GENERATED ALWAYS AS IDENTITY, e int CONSTRAINT nn CHECK (e > 0))",
    );
    let nn: Vec<bool> = cols.iter().map(|c| c.not_null).collect();
    assert_eq!(nn, vec![true, false, true, true, false]);
}

#[test]
fn table_level_primary_key() {
    match one("CREATE TABLE t3 (a int, b int, PRIMARY KEY (a, b))") {
        DdlOp::CreateTable { pk_columns, .. } => assert_eq!(pk_columns, vec!["a", "b"]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn quoted_and_qualified_table_names() {
    match one("CREATE TABLE \"my schema\".\"My Table\" (\"select\" int)") {
        DdlOp::CreateTable { name, columns, .. } => {
            assert_eq!(name.key, "my schema.My Table");
            assert_eq!(columns[0].key, "select");
        }
        other => panic!("{other:?}"),
    }
    match one("CREATE TABLE Foo.BAR (a int)") {
        DdlOp::CreateTable { name, .. } => assert_eq!(name.key, "foo.bar"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn alter_forms() {
    match one("ALTER TABLE t ADD COLUMN IF NOT EXISTS z timestamptz NOT NULL") {
        DdlOp::AddColumn {
            column, if_not_exists, ..
        } => {
            assert!(if_not_exists);
            assert!(column.not_null);
            assert_eq!(column.type_ref.key, "timestamptz");
        }
        other => panic!("{other:?}"),
    }
    match one("ALTER TABLE t ADD z int") {
        DdlOp::AddColumn { column, .. } => assert_eq!(column.key, "z"),
        other => panic!("{other:?}"),
    }
    let drops = extract("ALTER TABLE t DROP COLUMN a, DROP COLUMN b").unwrap();
    let dropped: Vec<String> = drops
        .into_iter()
        .flat_map(|op| match op {
            DdlOp::DropColumns { columns, .. } => columns,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(dropped, vec!["a", "b"]);
    match one("ALTER TABLE t RENAME COLUMN a TO b") {
        DdlOp::RenameColumn { old, new, .. } => assert_eq!((old.as_str(), new.as_str()), ("a", "b")),
        other => panic!("{other:?}"),
    }
    match one("ALTER TABLE t RENAME TO u") {
        DdlOp::RenameTable { new, .. } => assert_eq!(new.key, "u"),
        other => panic!("{other:?}"),
    }
    match one("ALTER TABLE t ALTER COLUMN c SET NOT NULL") {
        DdlOp::SetNotNull { value, .. } => assert!(value),
        other => panic!("{other:?}"),
    }
    match one("ALTER TABLE t ALTER COLUMN c TYPE bigint") {
        DdlOp::SetColumnType { type_ref, .. } => assert_eq!(type_ref.key, "int8"),
        other => panic!("{other:?}"),
    }
    match one("ALTER TABLE t ADD PRIMARY KEY (a)") {
        DdlOp::SetNotNull { column, value, .. } => {
            assert_eq!(column, "a");
            assert!(value);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn multi_op_alter() {
    let ops = extract("ALTER TABLE t ADD COLUMN a int, ADD COLUMN b text").unwrap();
    assert_eq!(ops.len(), 2);
}

#[test]
fn create_type_forms() {
    match one("CREATE TYPE status AS ENUM ('a', 'b')") {
        DdlOp::CreateEnum { name } => assert_eq!(name.key, "status"),
        other => panic!("{other:?}"),
    }
    match one("CREATE TYPE pair AS (x int, y int)") {
        DdlOp::CreateComposite { name } => assert_eq!(name.key, "pair"),
        other => panic!("{other:?}"),
    }
    match one("CREATE TYPE bigrange AS RANGE (SUBTYPE = int8)") {
        DdlOp::CreateRange { name, subtype } => {
            assert_eq!(name.key, "bigrange");
            assert_eq!(subtype.unwrap().key, "int8");
        }
        other => panic!("{other:?}"),
    }
    match one("CREATE DOMAIN us_postal_code AS varchar(10)") {
        DdlOp::CreateDomain { name, base } => {
            assert_eq!(name.key, "us_postal_code");
            assert_eq!(base.key, "varchar");
            assert_eq!(base.char_len, Some(10));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn drop_table() {
    match one("DROP TABLE IF EXISTS a, b CASCADE") {
        DdlOp::DropTables { names, if_exists } => {
            assert!(if_exists);
            assert_eq!(names.iter().map(|n| n.key.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn known_parse_gaps_error_loudly() {
    assert!(extract("DO $$ BEGIN NULL; END $$").is_err());
    assert!(extract("CREATE TABLE t (c integer ARRAY)").is_err());
    assert!(extract("CREATE TABLE t2 (LIKE t1 INCLUDING ALL)").is_err());
}

#[test]
fn nested_calls_have_a_limit() {
    let nested = |levels: usize| {
        let calls = format!("{}a{}", "lower(".repeat(levels), ")".repeat(levels));
        extract(&format!(
            "CREATE TABLE t (a text, b text GENERATED ALWAYS AS ({calls}) STORED)"
        ))
    };
    assert!(nested(12).is_ok());
    let error = nested(40).unwrap_err();
    assert!(error.contains("recursion limit"), "{error}");
}

#[test]
fn unlogged_preprocess() {
    let stripped = preprocessed("CREATE UNLOGGED TABLE ul (a int)");
    assert_eq!(stripped, "CREATE  TABLE ul (a int)");
    assert!(extract(&stripped).is_ok());
    let behind_a_comment = "/* UNLOGGED: it can be lost */ CREATE UNLOGGED TABLE ul (a int)";
    assert!(extract(&preprocessed(behind_a_comment)).is_ok());
    for other in ["CREATE TABLE t (unlogged int)", "ALTER TABLE t SET UNLOGGED"] {
        assert_eq!(preprocessed(other), other);
    }
}

#[test]
fn irrelevant_statements_are_silent() {
    assert_eq!(extract("CREATE INDEX i ON t (a)").unwrap(), vec![DdlOp::Irrelevant]);
}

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
