use super::*;

const INPUT: &str = r#"{
  "sources": [{"name": "V1__m.sql", "sql": "CREATE TABLE m (a int NOT NULL, b bigint NOT NULL, c int NOT NULL, d bigint NOT NULL);"}]
}"#;

/// The result, the report, the commands and the JSON.
fn checked(input: &str) -> [String; 4] {
    let parts: Vec<String> = lint(input).split('\0').map(String::from).collect();
    parts.try_into().unwrap()
}

fn error(input: &str) -> String {
    lint(input).strip_prefix("error\0").unwrap().to_string()
}

fn json(input: &str) -> serde_json::Value {
    serde_json::from_str(&checked(input)[3]).unwrap()
}

#[test]
fn lint_end_to_end() {
    let [result, report, commands, _] = checked(INPUT);
    assert_eq!(result, "findings");
    let start = "V1__m.sql:1: m wastes about 8 bytes per row\n    fix: move c above b\n";
    assert!(report.starts_with(start), "{report}");
    assert!(report.ends_with("-- rowdiet:ignore <reason>\n"), "{report}");
    assert!(commands.starts_with("::error file=V1__m.sql,line=1,title=rowdiet::V1__m.sql:1: m wastes"));
    assert_eq!(commands.lines().count(), 1);
    let out = json(INPUT);
    assert_eq!(out["analysis"]["findings"].as_array().unwrap().len(), 1);
    assert_eq!(out["analysis"]["tables"][0]["avoidable_bytes_per_row"], 8.0);
}

#[test]
fn a_result_for_each_way_to_end() {
    let result = |sql: &str| {
        checked(&serde_json::json!({ "sources": [{ "name": "V1.sql", "sql": sql }] }).to_string())[0].clone()
    };
    assert_eq!(result("CREATE TABLE t (a bigint);"), "clean");
    assert_eq!(result("CREATE TABLE t (a wat_type);"), "warnings");
    assert_eq!(
        result("CREATE TABLE t (a wat_type, b text, c bigint, d text);"),
        "findings"
    );
}

#[test]
fn after_leaves_out_older_migrations() {
    let after = |version: &str| INPUT.replacen('{', &format!(r#"{{"after": "{version}", "#), 1);
    assert_eq!(checked(&after("0"))[0], "findings");
    assert_eq!(checked(&after("V1__m.sql"))[1], "ok: no migrations after 1\n");
    assert_eq!(
        error(&after("2")),
        "nothing to check after 2, the newest migration is 1"
    );
    assert_eq!(
        error(&after("")),
        "\"\" is no migration version such as 133 or V133__x.sql"
    );
}

#[test]
fn the_report_spells_after_like_the_host() {
    let [_, report, ..] = checked(&INPUT.replacen('{', r#"{"after_setting": "<after>{}</after>", "#, 1));
    let last = "\nIf these migrations have run in production already, leave them out: <after>1</after>\n";
    assert!(report.ends_with(last), "{report}");
}

#[test]
fn the_text_of_an_error_stays_on_its_line() {
    let source = |name: &str| serde_json::json!({ "name": name, "sql": "" });
    let sources = [source("a/V1\n::error::x.sql"), source("b/V1.sql")];
    let error = error(&serde_json::json!({ "sources": sources, "after": "1" }).to_string());
    let start = "a/V1\\n::error::x.sql and b/V1.sql have the same version";
    assert!(error.starts_with(start), "{error}");
}

#[test]
fn bad_input_reports_error() {
    assert!(error("not json").starts_with("bad input JSON"));
    assert!(error(r#"{"sources": [], "assume": ["nope"]}"#).contains("assume-type"));
    for input in [
        r#"{"sources": [], "baseline": "{}"}"#,
        r#"{"sources": [{"name": "a.sql", "sql": "", "baseline": ""}]}"#,
    ] {
        let error = error(input);
        assert!(error.starts_with("bad input JSON: unknown field `baseline`"), "{error}");
    }
}

#[test]
fn assume_specs_apply() {
    let input = r#"{
      "sources": [{"name": "V1__t.sql", "sql": "CREATE TABLE t (v wat_type NOT NULL, id bigint NOT NULL);"}],
      "assume": ["wat_type=fixed:8:d"]
    }"#;
    let out = json(input);
    assert_eq!(out["analysis"]["tables"][0]["tier"], "exact");
    assert_eq!(out["analysis"]["notes"].as_array().unwrap().len(), 0);
}

#[test]
fn abi_roundtrip() {
    let bytes = INPUT.as_bytes();
    let input_ptr = rowdiet_alloc(bytes.len());
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), input_ptr, bytes.len()) };
    let (out_ptr, out_len) = unsafe { lint_raw(input_ptr, bytes.len()) };
    let output = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
    assert_eq!(output, lint(INPUT).as_bytes());
}

#[test]
fn packed_return_layout() {
    assert_eq!(pack(0x1234, 0x56), 0x0000_1234_0000_0056);
    assert_eq!(pack(u32::MAX, u32::MAX), u64::MAX);
}
