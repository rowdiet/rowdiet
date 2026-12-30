use super::*;

const INPUT: &str = r#"{
  "sources": [{"name": "V1__m.sql", "sql": "CREATE TABLE m (a int NOT NULL, b bigint NOT NULL, c int NOT NULL, d bigint NOT NULL);"}]
}"#;

fn lint(input: &str) -> serde_json::Value {
    serde_json::from_str(&lint_json(input)).unwrap()
}

#[test]
fn lint_json_end_to_end() {
    let out = lint(INPUT);
    assert_eq!(out["analysis"]["findings"].as_array().unwrap().len(), 1);
    assert_eq!(out["analysis"]["tables"][0]["avoidable_bytes_per_row"], 8.0);
    let report = "V1__m.sql:1: m wastes about 8 bytes per row\n    fix: move c above b\n";
    assert!(out["text"].as_str().unwrap().starts_with(report), "{out}");
    let command = "::error file=V1__m.sql,line=1,title=rowdiet::";
    assert!(out["github"].as_str().unwrap().starts_with(command), "{out}");
    let expected_parser = if cfg!(feature = "pg-exact") {
        "pg-exact"
    } else {
        "sqlparser"
    };
    assert_eq!(out["parser"], expected_parser);
}

#[test]
fn after_leaves_out_older_migrations() {
    let after = |version: &str| lint(&INPUT.replacen('{', &format!(r#"{{"after": "{version}", "#), 1));
    assert_eq!(after("0")["analysis"]["findings"].as_array().unwrap().len(), 1);
    assert_eq!(after("V1__m.sql")["text"], "ok: no migrations after 1\n");
    assert_eq!(
        after("2")["error"],
        "nothing to check after 2, the newest migration is 1"
    );
    assert_eq!(
        after("")["error"],
        "\"\" is no migration version such as 133 or V133__x.sql"
    );
}

#[test]
fn the_text_of_an_error_stays_on_its_line() {
    let source = |name: &str| serde_json::json!({ "name": name, "sql": "" });
    let sources = [source("a/V1\n::error::x.sql"), source("b/V1.sql")];
    let out = lint(&serde_json::json!({ "sources": sources, "after": "1" }).to_string());
    let start = "a/V1\\n::error::x.sql and b/V1.sql have the same version";
    assert!(out["error"].as_str().unwrap().starts_with(start), "{out}");
}

#[test]
fn bad_input_reports_error() {
    let out = lint("not json");
    assert!(out["error"].as_str().unwrap().starts_with("bad input JSON"));
    let out = lint(r#"{"sources": [], "assume": ["nope"]}"#);
    assert!(out["error"].as_str().unwrap().contains("assume-type"));
    let out = lint(r#"{"sources": [], "baseline": "{}"}"#);
    let problem = "bad input JSON: unknown field `baseline`";
    assert!(out["error"].as_str().unwrap().starts_with(problem), "{out}");
}

#[test]
fn each_module_has_its_parser() {
    // sqlparser has no exclusion constraints.
    let sql = "CREATE TABLE room (id bigint, EXCLUDE USING gist (id WITH =));";
    let out = lint(&serde_json::json!({ "sources": [{ "name": "V1.sql", "sql": sql }] }).to_string());
    let tables = out["analysis"]["tables"].as_array().unwrap().len();
    assert_eq!(tables, usize::from(cfg!(feature = "pg-exact")));
}

#[test]
fn assume_specs_apply() {
    let input = r#"{
      "sources": [{"name": "V1__t.sql", "sql": "CREATE TABLE t (v wat_type NOT NULL, id bigint NOT NULL);"}],
      "assume": ["wat_type=fixed:8:d"]
    }"#;
    let out = lint(input);
    assert_eq!(out["analysis"]["tables"][0]["tier"], "exact");
    assert_eq!(out["analysis"]["notes"].as_array().unwrap().len(), 0);
}

#[test]
fn abi_roundtrip() {
    let bytes = INPUT.as_bytes();
    let input_ptr = rowdiet_alloc(bytes.len());
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), input_ptr, bytes.len()) };
    let (out_ptr, out_len) = unsafe { lint_raw(input_ptr, bytes.len()) };
    let json = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
    assert_eq!(json, lint_json(INPUT).as_bytes());
    rowdiet_free(input_ptr, bytes.len());
    rowdiet_free(out_ptr, out_len);
}

#[test]
fn packed_return_layout() {
    assert_eq!(pack(0x1234, 0x56), 0x0000_1234_0000_0056);
    assert_eq!(pack(u32::MAX, u32::MAX), u64::MAX);
}
