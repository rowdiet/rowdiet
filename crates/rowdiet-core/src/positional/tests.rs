use super::*;

fn read(sql: &str) -> Uses {
    let mut uses = Uses::default();
    uses.read(sql, (0, 1));
    uses
}

/// What uses the tables `t` and `u` and the rows of the function `f`, as `line part name`. A star counts for each word
/// around it, so the others are left out.
fn uses(sql: &str) -> Vec<String> {
    let uses = read(sql);
    let of = |name: &str| {
        let places = uses.places.get(name).into_iter().flatten();
        let places = places.map(|(&(_, line), part)| format!("{line} {part} {name}"));
        places.collect::<Vec<_>>()
    };
    let mut found = ["t", "u", "f()"].map(of).concat();
    found.sort();
    found
}

#[test]
fn some_statements_use_columns_by_position() {
    for (sql, expected) in [
        ("INSERT INTO s.T VALUES (1)", &["INSERT t"][..]),
        ("insert into s.T values(1)", &["INSERT t"]),
        ("INSERT INTO s.T AS new VALUES (1)", &["INSERT t"]),
        ("INSERT INTO s.T OVERRIDING SYSTEM VALUE VALUES (1)", &["INSERT t"]),
        ("INSERT INTO s.T SELECT 1", &["INSERT t"]),
        ("INSERT INTO s.T WITH x AS (SELECT 1) SELECT * FROM x", &["INSERT t"]),
        (
            "INSERT INTO t ((SELECT DISTINCT * FROM u))",
            &["INSERT t", "SELECT * u"],
        ),
        ("INSERT INTO t AS x (SELECT 1)", &["INSERT t"]),
        ("INSERT INTO t SELECT * FROM t", &["INSERT t"]),
        ("INSERT INTO t (a) SELECT * FROM u", &["SELECT * u"]),
        ("INSERT INTO t (a) SELECT * FROM ONLY u", &["SELECT * u"]),
        ("INSERT INTO t (a) SELECT 1 UNION ALL SELECT * FROM u", &["SELECT * u"]),
        (
            "INSERT INTO t (a) VALUES (1), (2) UNION ALL SELECT * FROM u",
            &["SELECT * u"],
        ),
        (
            "INSERT INTO t (a) SELECT x.a, u.* FROM (VALUES ((1)), (2)) AS x (a) CROSS JOIN u",
            &["SELECT * u"],
        ),
        ("INSERT INTO t (a) SELECT *, now() FROM u", &["SELECT * u"]),
        ("INSERT INTO t (a) SELECT now(), * FROM u", &["SELECT * u"]),
        ("INSERT INTO t (a) SELECT x.*, 1 FROM u x", &["SELECT * u"]),
        ("INSERT INTO t (a) SELECT ALL * FROM u", &["SELECT * u"]),
        ("INSERT INTO t (a) SELECT DISTINCT ON (a) * FROM u", &["SELECT * u"]),
        ("INSERT INTO t (a) SELECT DISTINCT ON (a) *, 1 FROM u", &["SELECT * u"]),
        ("SELECT DISTINCT ON (a) * INTO x FROM u", &["SELECT * u"]),
        ("SELECT INTO x, y * FROM u", &["SELECT * u"]),
        ("PERFORM * FROM u", &["SELECT * u"]),
        (
            "INSERT INTO t (a) SELECT * FROM jsonb_populate_record(null::u, '{}')",
            &["SELECT * u"],
        ),
        ("INSERT INTO t (a) SELECT * FROM unnest($1::app.U[])", &["SELECT * u"]),
        ("INSERT INTO t TABLE u", &["INSERT t", "TABLE u"]),
        ("INSERT INTO t (a) TABLE u", &["TABLE u"]),
        ("INSERT INTO t (a) SELECT 1 UNION TABLE u", &["TABLE u"]),
        ("INSERT INTO t (a) SELECT 1 UNION ALL TABLE u", &["TABLE u"]),
        ("INSERT INTO t (a) SELECT 1 EXCEPT TABLE u", &["TABLE u"]),
        ("INSERT INTO t (a) SELECT 1 INTERSECT TABLE u", &["TABLE u"]),
        ("WITH x AS (TABLE u) INSERT INTO t (a) SELECT 1", &["TABLE u"]),
        ("RETURN QUERY TABLE u", &["TABLE u"]),
        ("CREATE TABLE t AS TABLE u", &["TABLE t", "TABLE u"]),
        ("CREATE VIEW v (a, b) AS SELECT * FROM u", &["SELECT * u"]),
        (
            "CREATE RULE r AS ON INSERT TO u DO INSTEAD INSERT INTO t VALUES (NEW.*)",
            &["INSERT t", "NEW.* u"],
        ),
        (
            "CREATE RULE r AS ON DELETE TO u DO ALSO INSERT INTO t (a) SELECT OLD.*",
            &["OLD.* u"],
        ),
        ("UPDATE t SET (a, b) = (SELECT * FROM u)", &["SELECT * t", "SELECT * u"]),
        ("WITH x AS (DELETE FROM u RETURNING *) SELECT 1", &["RETURNING * u"]),
        ("WITH x AS (DELETE FROM u RETURNING 7, *) SELECT 1", &["SELECT * u"]),
        (
            "WITH x AS (INSERT INTO t (a) VALUES (1) RETURNING *) SELECT 1",
            &["RETURNING * t"],
        ),
        ("INSERT INTO t (a) VALUES (1) RETURNING *", &["RETURNING * t"]),
        ("INSERT INTO t AS x (a) SELECT 1 RETURNING 1, x.*", &["SELECT * t"]),
        (
            "INSERT INTO t (a, b) VALUES (1, 2) ON CONFLICT (a) DO UPDATE SET (a, b) = ROW (EXCLUDED.*)",
            &["SELECT * t"],
        ),
        (
            "WITH x AS (INSERT INTO u (a) VALUES (1)) INSERT INTO t VALUES (1)",
            &["INSERT t"],
        ),
        (
            "MERGE INTO t USING u ON (t.a = u.a) WHEN NOT MATCHED THEN INSERT VALUES (1)",
            &["INSERT t", "INSERT u"],
        ),
        (
            "MERGE INTO t USING s.U ON (t.a = 1) WHEN NOT MATCHED THEN INSERT OVERRIDING USER VALUE VALUES (1)",
            &["INSERT t", "INSERT u"],
        ),
        ("COPY s.T FROM stdin", &["COPY t"]),
        ("COPY s.T FROM '/tmp/t.csv' WITH (FORMAT csv)", &["COPY t"]),
        ("COPY s.T TO stdout", &["COPY t"]),
        (
            "CREATE FOREIGN TABLE IF NOT EXISTS s.T (a int) SERVER x",
            &["FOREIGN TABLE t"],
        ),
        ("INSERT INTO t (a) VALUES (1)", &[]),
        ("INSERT INTO t(a, b) SELECT 1, 2", &[]),
        ("INSERT INTO t AS new (a) VALUES (1)", &[]),
        ("INSERT INTO t DEFAULT VALUES", &[]),
        ("INSERT INTO t (a) SELECT 1 RETURNING a", &[]),
        ("INSERT INTO t (a) SELECT count(*) FROM u", &[]),
        ("INSERT INTO t (a) SELECT (1 + 2) * a FROM u", &[]),
        ("INSERT INTO t (a) SELECT old * 2 FROM u", &[]),
        ("INSERT INTO t (a) VALUES (1), (f(1) || (SELECT * FROM u))", &[]),
        (
            "MERGE INTO t USING u ON (t.a = u.a) WHEN NOT MATCHED THEN INSERT (a) VALUES (1)",
            &[],
        ),
        ("COPY t (a) FROM stdin", &[]),
        ("COPY t (a) TO stdout", &[]),
        ("COPY (SELECT a FROM t) TO stdout", &[]),
        ("SELECT * FROM create_hypertable('t', 'at')", &[]),
        ("UPDATE t SET a = 1", &[]),
        ("GRANT INSERT ON t TO app", &[]),
        ("LOCK TABLE t", &[]),
        ("CREATE TABLE t (a int, b int)", &[]),
        ("COMMENT ON TABLE t IS 'replaces the foreign table u'", &[]),
        ("ALTER TABLE t ADD CONSTRAINT x CHECK (a * b > 0)", &[]),
    ] {
        let expected: Vec<String> = expected.iter().map(|part| format!("1 {part}")).collect();
        assert_eq!(uses(sql), expected, "{sql}");
    }
}

#[test]
fn a_text_in_quotes_can_run_as_sql() {
    for (sql, expected) in [
        (
            "CREATE FUNCTION f() RETURNS SETOF t AS $$\n  SELECT a FROM t;\n  SELECT *\n  FROM u;\n$$ LANGUAGE sql",
            &["1 RETURNS t", "3 SELECT * f()", "3 SELECT * u"][..],
        ),
        (
            "CREATE OR REPLACE FUNCTION f() RETURNS void LANGUAGE sql AS '\nINSERT INTO t VALUES (''a'')'",
            &["2 INSERT t"],
        ),
        // A name can hold a `$`, and here the quote begins right behind it.
        (
            "CREATE FUNCTION f() RETURNS SETOF record LANGUAGE sql AS $$SELECT * FROM u$$",
            &["1 SELECT * f()", "1 SELECT * u"],
        ),
        (
            "CREATE PROCEDURE f() AS $x$ DECLARE r t%ROWTYPE; BEGIN\nEXECUTE 'INSERT INTO u SELECT 1'; END $x$",
            &["1 %ROWTYPE t", "2 INSERT u"],
        ),
        (
            "CREATE OR REPLACE FUNCTION a.F() RETURNS trigger AS $$ BEGIN\nINSERT INTO t VALUES (1, NEW.*);\nINSERT INTO t (a) SELECT (OLD).*;\nEND $$",
            &["2 INSERT t", "2 NEW.* f()", "3 OLD.* f()"],
        ),
        (
            "CREATE FUNCTION f() RETURNS trigger AS $$ BEGIN\nEXECUTE 'INSERT INTO u SELECT ($1).*' USING NEW;\nEND $$",
            &["2 INSERT u", "2 SELECT * f()"],
        ),
        (
            "CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql BEGIN ATOMIC INSERT INTO t VALUES (a)",
            &["1 INSERT t"],
        ),
        (
            "DO $$ BEGIN CREATE FUNCTION f() RETURNS int AS 'SELECT 1'; INSERT INTO t SELECT * FROM u; END $$",
            &["1 INSERT t", "1 SELECT * u"],
        ),
        (
            "SELECT 'don''t', 'a /* b', '--', E'\\'', $1;\nSELECT 'it';\nCOPY t FROM 'x'",
            &["3 COPY t"],
        ),
        (
            "SELECT $a$ $b$ $c$ $d$ INSERT INTO t VALUES (1) $d$ $c$ $b$ $a$",
            &["1 INSERT t"],
        ),
        (
            "SELECT $a$ $b$ $c$ $d$ $e$ INSERT INTO t VALUES (1) $e$ $d$ $c$ $b$ $a$",
            &[],
        ),
    ] {
        assert_eq!(uses(sql), expected, "{sql}");
    }
}

#[test]
fn a_star_counts_for_the_tables_around_it() {
    let sql = "CREATE VIEW v AS\nSELECT * FROM t\nUNION ALL\nSELECT * FROM u";
    assert_eq!(uses(sql), ["2 SELECT * t", "4 SELECT * u"]);
}

#[test]
fn only_a_star_counts_for_all_words() {
    let names = |sql: &str| read(sql).places.into_keys().collect::<Vec<_>>();
    for sql in [
        "INSERT INTO s.T AS x SELECT a FROM b",
        "COPY s.T FROM stdin WITH (FORMAT csv)",
        "CREATE FUNCTION f(a b) RETURNS SETOF s.T AS 'SELECT 1'",
        "CREATE FUNCTION f(a b) RETURNS s.T[] AS 'SELECT 1'",
        "DECLARE a s.T%ROWTYPE; b c",
        "DECLARE a s.T%ROWTYPE[]; b c",
    ] {
        assert_eq!(names(sql), ["t"], "{sql}");
    }
    // Every name that Postgres takes.
    for name in ["_2021", "\"2021\"", "счёт", "订单", "€"] {
        assert_eq!(names(&format!("COPY {name} TO stdout")), [name.trim_matches('"')]);
    }
    let sql = "INSERT INTO a (b) SELECT x.*, 1, 's.u' FROM s.T, %I";
    assert_eq!(names(sql), ["b", "from", "insert", "into", "select", "t"]);
}

#[test]
fn some_names_stand_for_the_columns_of_a_table() {
    let links = |sql: &str| {
        let links = read(sql).links.into_iter();
        let links = links.flat_map(|(name, others)| others.into_iter().map(move |other| format!("{name} > {other}")));
        links.collect::<Vec<_>>()
    };
    for (sql, expected) in [
        (
            "CREATE TABLE IF NOT EXISTS a.u (LIKE b.T INCLUDING ALL)",
            &["t > u"][..],
        ),
        ("CREATE TEMP TABLE u (id int, LIKE t) ON COMMIT DROP", &["t > u"]),
        ("CREATE TABLE u PARTITION OF s.T DEFAULT", &["t > u", "u > t"]),
        ("CREATE TABLE u (id int) INHERITS (t, s.v)", &["t > u", "v > u"]),
        (
            "ALTER TABLE IF EXISTS ONLY t ATTACH PARTITION s.U DEFAULT",
            &["t > u", "u > t"],
        ),
        ("ALTER TABLE t DETACH PARTITION s.U CONCURRENTLY", &["t > u", "u > t"]),
        ("ALTER TABLE u INHERIT s.T", &["t > u"]),
        ("ALTER TABLE IF EXISTS ONLY t RENAME TO u", &["t > u", "u > t"]),
        (
            "CREATE TRIGGER x AFTER INSERT OR UPDATE OF a, b ON s.T FOR EACH ROW EXECUTE FUNCTION app.F()",
            &["t > f()"],
        ),
        (
            "CREATE OR REPLACE TRIGGER x BEFORE DELETE ON s.T EXECUTE PROCEDURE app.f('on')",
            &["t > f()"],
        ),
        (
            "CREATE CONSTRAINT TRIGGER x AFTER INSERT ON s.T DEFERRABLE EXECUTE FUNCTION app.f()",
            &["t > f()"],
        ),
        (
            "DO $$ BEGIN IF true THEN CREATE TRIGGER x AFTER INSERT ON s.t EXECUTE FUNCTION app.f(); END IF; END $$",
            &["t > f()"],
        ),
        (
            "CREATE FUNCTION f() RETURNS void AS $$ BEGIN CREATE TEMP TABLE u (LIKE t); END $$",
            &["t > u"],
        ),
        ("SELECT format('CREATE TABLE log_%s (LIKE t)', year)", &["t > log_%s"]),
        ("SELECT format('CREATE TABLE %I (LIKE t)', name)", &[]),
        ("CREATE TABLE u OF t", &[]),
        ("CREATE TABLE t (a text, b text CHECK (a LIKE b))", &[]),
        ("ALTER TABLE t RENAME COLUMN a TO b", &[]),
        ("ALTER TABLE t RENAME a TO b", &[]),
        ("ALTER INDEX t RENAME TO u", &[]),
        ("ALTER INDEX t ATTACH PARTITION u", &[]),
        ("ALTER TABLE t DISABLE TRIGGER x", &[]),
        ("CREATE EVENT TRIGGER x ON sql_drop EXECUTE FUNCTION f()", &[]),
    ] {
        assert_eq!(links(sql), expected, "{sql}");
    }
}

#[test]
fn a_name_keeps_its_first_places() {
    let mut uses = Uses::default();
    for migration in (0..9).rev() {
        uses.read("COPY t TO stdout;\nINSERT INTO t SELECT * FROM t", (migration, 5));
    }
    let places = [
        ((0, 5), "COPY"),
        ((0, 6), "INSERT"),
        ((1, 5), "COPY"),
        ((1, 6), "INSERT"),
    ];
    assert_eq!(uses.of("t"), Places::from(places));
}
