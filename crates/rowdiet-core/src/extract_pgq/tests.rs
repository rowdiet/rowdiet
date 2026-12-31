use super::*;

fn one(sql: &str) -> DdlOp {
    let ops = extract(sql).expect(sql);
    assert_eq!(ops.len(), 1, "{sql}: {ops:?}");
    ops.into_iter().next().unwrap()
}

fn create(sql: &str) -> CreateTable {
    match one(sql) {
        DdlOp::CreateTable(table) => table,
        other => panic!("expected CreateTable, got {other:?}"),
    }
}

fn create_columns(sql: &str) -> Vec<RawColumn> {
    create(sql).columns
}

fn col_type(coldef: &str) -> TypeRef {
    create_columns(&format!("CREATE TABLE t (c {coldef})"))
        .remove(0)
        .type_ref
}

#[test]
fn keyword_types_arrive_catalog_normalized() {
    assert_eq!(col_type("int").key, "int4");
    assert_eq!(col_type("integer").key, "int4");
    assert_eq!(col_type("bigint").key, "int8");
    assert_eq!(col_type("int8").key, "int8");
    assert_eq!(col_type("smallint").key, "int2");
    assert_eq!(col_type("real").key, "float4");
    assert_eq!(col_type("double precision").key, "float8");
    assert_eq!(col_type("float(10)").key, "float4");
    assert_eq!(col_type("float(30)").key, "float8");
    assert_eq!(col_type("boolean").key, "bool");
    assert_eq!(col_type("numeric(10,2)").key, "numeric");
    assert_eq!(col_type("decimal(12,4)").key, "numeric");
    assert_eq!(col_type("timestamp with time zone").key, "timestamptz");
    assert_eq!(col_type("timestamptz").key, "timestamptz");
    assert_eq!(col_type("timestamp(6) without time zone").key, "timestamp");
    assert_eq!(col_type("time(3) with time zone").key, "timetz");
    assert_eq!(col_type("bit varying(8)").key, "varbit");
    assert_eq!(col_type("bit(4)").key, "bit");
    assert_eq!(col_type("interval").key, "interval");
}

#[test]
fn plain_names_stay_unqualified() {
    assert_eq!(col_type("uuid").key, "uuid");
    assert_eq!(col_type("text").key, "text");
    assert_eq!(col_type("bytea").key, "bytea");
    assert_eq!(col_type("jsonb").key, "jsonb");
    assert_eq!(col_type("serial").key, "serial");
    assert_eq!(col_type("bigserial").key, "bigserial");
    assert_eq!(col_type("money").key, "money");
    assert_eq!(col_type("inet").key, "inet");
    assert_eq!(col_type("tstzrange").key, "tstzrange");
    assert_eq!(col_type("citext").key, "citext");
    assert_eq!(col_type("vector(768)").key, "vector");
    assert_eq!(col_type("my_schema.status_enum").key, "status_enum");
    assert_eq!(col_type("my_schema.status_enum").display, "my_schema.status_enum");
    assert_eq!(col_type("pg_catalog.text").key, "text");
}

#[test]
fn char_semantics() {
    let c10 = col_type("char(10)");
    assert_eq!((c10.key.as_str(), c10.char_len), ("bpchar", Some(10)));
    let bare_char = col_type("char");
    assert_eq!((bare_char.key.as_str(), bare_char.char_len), ("bpchar", Some(1)));
    let bare_bpchar = col_type("bpchar");
    assert_eq!((bare_bpchar.key.as_str(), bare_bpchar.char_len), ("bpchar", None));
    let quoted = col_type("\"char\"");
    assert_eq!(quoted.key, "pgchar");
    let vc = col_type("varchar(255)");
    assert_eq!((vc.key.as_str(), vc.char_len), ("varchar", Some(255)));
    let cv = col_type("character varying(31)");
    assert_eq!((cv.key.as_str(), cv.char_len), ("varchar", Some(31)));
    assert_eq!(col_type("varchar").char_len, None);
}

#[test]
fn arrays_including_the_keyword_form() {
    let a = col_type("int[]");
    assert_eq!((a.key.as_str(), a.dims), ("int4", 1));
    let b = col_type("double precision[][]");
    assert_eq!((b.key.as_str(), b.dims), ("float8", 2));
    let kw = col_type("integer ARRAY");
    assert_eq!((kw.key.as_str(), kw.dims), ("int4", 1));
    let kwb = col_type("text ARRAY[4]");
    assert_eq!((kwb.key.as_str(), kwb.dims), ("text", 1));
}

#[test]
fn types_print_as_sql_writes_them() {
    for sql in ["wat", "\"MyType\"", "app.\"Mood\"(3)", "wat[]"] {
        assert_eq!(col_type(sql).display, sql);
    }
    assert_eq!(col_type("bigint").display, "int8");
}

#[test]
fn not_null_detection() {
    let cols = create_columns(
        "CREATE TABLE t (a int NOT NULL, b int, c uuid PRIMARY KEY, d int GENERATED ALWAYS AS IDENTITY, e int CHECK (e > 0))",
    );
    let nn: Vec<bool> = cols.iter().map(|c| c.not_null).collect();
    assert_eq!(nn, vec![true, false, true, true, false]);
    for serial in ["smallserial", "serial2", "serial", "serial4", "bigserial", "serial8"] {
        assert!(
            create_columns(&format!("CREATE TABLE t (id {serial})"))[0].not_null,
            "{serial}"
        );
    }
}

#[test]
fn table_level_primary_key() {
    let columns = create_columns("CREATE TABLE t3 (a int, b int, c int, PRIMARY KEY (a, b))");
    let nn: Vec<bool> = columns.iter().map(|c| c.not_null).collect();
    assert_eq!(nn, vec![true, true, false]);
}

#[test]
fn identifier_folding() {
    let CreateTable { name, columns, .. } =
        create("CREATE TABLE \"my schema\".\"My Table\" (\"select\" int, UnQuoted int)");
    assert_eq!(name.key, "my schema.My Table");
    assert_eq!(columns[0].key, "select");
    assert_eq!(columns[1].key, "unquoted");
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
    let drops = extract("ALTER TABLE t DROP COLUMN a, DROP COLUMN b").unwrap();
    let dropped: Vec<String> = drops
        .into_iter()
        .map(|op| match op {
            DdlOp::DropColumn { column, .. } => column,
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
    match one("ALTER TABLE t ALTER COLUMN c TYPE bigint") {
        DdlOp::SetColumnType { type_ref, .. } => assert_eq!(type_ref.key, "int8"),
        other => panic!("{other:?}"),
    }
    for (action, expected) in [("SET", true), ("DROP", false)] {
        match one(&format!("ALTER TABLE t ALTER COLUMN c {action} NOT NULL")) {
            DdlOp::SetNotNull { value, .. } => assert_eq!(value, expected),
            other => panic!("{other:?}"),
        }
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
fn create_type_forms() {
    match one("CREATE TYPE status AS ENUM ('a', 'b')") {
        DdlOp::CreateEnum { name } => assert_eq!(name, "status"),
        other => panic!("{other:?}"),
    }
    match one("CREATE TYPE pair AS (x int, y int)") {
        DdlOp::CreateComposite { name } => assert_eq!(name, "pair"),
        other => panic!("{other:?}"),
    }
    match one("CREATE TYPE bigrange AS RANGE (SUBTYPE = int8)") {
        DdlOp::CreateRange { name, subtype } => {
            assert_eq!(name, "bigrange");
            assert_eq!(subtype.unwrap().key, "int8");
        }
        other => panic!("{other:?}"),
    }
    match one("CREATE DOMAIN us_postal_code AS varchar(10)") {
        DdlOp::CreateDomain { name, base } => {
            assert_eq!(name, "us_postal_code");
            assert_eq!((base.key.as_str(), base.char_len), ("varchar", Some(10)));
        }
        other => panic!("{other:?}"),
    }
    for kind in ["TYPE", "DOMAIN"] {
        match one(&format!("ALTER {kind} old RENAME TO new")) {
            DdlOp::RenameType { name, new } => assert_eq!((name.as_str(), new.as_str()), ("old", "new")),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_schema_can_come_with_its_tables() {
    let sql = "CREATE SCHEMA app CREATE TABLE t (a int) CREATE VIEW v AS SELECT 1 CREATE TABLE app.u (LIKE t, LIKE v)";
    let tables: Vec<(String, bool)> = extract(sql)
        .unwrap()
        .into_iter()
        .map(|op| match op {
            DdlOp::CreateTable(table) => (table.name.key, table.incomplete_columns),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(tables, [("app.t".to_string(), false), ("app.u".to_string(), true)]);
}

#[test]
fn drops() {
    let table = |key: &str| DdlOp::DropTable {
        name: RawName {
            display: key.to_string(),
            key: key.to_string(),
        },
        if_exists: true,
    };
    let dropped = extract("DROP TABLE IF EXISTS a, s.b CASCADE").unwrap();
    assert_eq!(dropped, [table("a"), table("s.b")]);
    let types = extract("DROP TYPE status, app.mood").unwrap();
    let dropped = |name: &str| DdlOp::DropType { name: name.to_string() };
    assert_eq!(types, [dropped("status"), dropped("mood")]);
}

#[test]
fn statements_with_less_common_parts() {
    assert_eq!(extract("DO $$ BEGIN NULL; END $$").unwrap(), []);
    let unlogged = create("CREATE UNLOGGED TABLE ul (a int)");
    assert_eq!((unlogged.name.key.as_str(), unlogged.columns.len()), ("ul", 1));
    assert!(create("CREATE TABLE snap AS SELECT 1 AS one").is_ctas);
    assert_eq!(extract("CREATE MATERIALIZED VIEW snap AS SELECT 1 AS one").unwrap(), []);
}

#[test]
fn columns_from_other_tables() {
    let copies = |sql: &str| {
        let table = create(sql);
        (table.copy_of.map(|name| name.key), table.incomplete_columns)
    };
    for (definition, copy) in [
        ("(LIKE events INCLUDING ALL)", (Some("events"), false)),
        (
            "PARTITION OF events FOR VALUES FROM (1) TO (2)",
            (Some("events"), false),
        ),
        (
            "PARTITION OF events (id WITH OPTIONS NOT NULL) DEFAULT",
            (Some("events"), false),
        ),
        ("(id int)", (None, false)),
        ("(LIKE events, id int)", (None, true)),
        ("(id int, LIKE events)", (None, true)),
        ("(LIKE events, LIKE others)", (None, true)),
        ("() INHERITS (events)", (None, true)),
        ("(LIKE events) INHERITS (others)", (Some("events"), true)),
        ("OF event_type", (None, true)),
    ] {
        let (source, incomplete) = copy;
        let expected = (source.map(str::to_string), incomplete);
        assert_eq!(
            copies(&format!("CREATE TABLE t {definition}")),
            expected,
            "{definition}"
        );
    }
}

#[test]
fn parse_error_is_loud_and_recoverable() {
    assert!(extract("CREATE TABLE t (a int").is_err());
    assert!(extract("SELECT 1").is_ok());
}

#[test]
fn nested_queries_have_a_limit() {
    let unions = |count: usize| {
        extract(&format!(
            "CREATE TABLE t AS SELECT 1{}",
            " UNION ALL SELECT 1".repeat(count)
        ))
    };
    assert!(unions(10).is_ok());
    assert_eq!(unions(200).unwrap_err(), "it is nested too deeply");
    assert!(extract("CREATE TABLE t (a int,)").unwrap_err().contains("syntax error"));
}
