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

const WASTEFUL: &str = "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint);";
const FIXED: &str = "CREATE TABLE t (a boolean, c boolean, b bigint, d bigint);";

/// The parts behind the result for `V1.sql` to `V3.sql`, with more settings in front.
fn run(settings: &str, sql: [&str; 3]) -> Vec<String> {
    let names = ["V1.sql", "V2.sql", "V3.sql"];
    let sources = names.iter().zip(sql);
    let sources = sources.map(|(name, sql)| serde_json::json!({ "name": name, "sql": sql }));
    let sources = serde_json::Value::from_iter(sources);
    let output = lint(&format!(r#"{{{settings}, "sources": {sources}}}"#));
    output.split('\0').map(String::from).collect()
}

fn named(table: &str, sql: &str) -> String {
    sql.replace(" t ", &format!(" {table} "))
}

#[test]
fn the_report_names_the_command_for_the_edits() {
    let sql = [WASTEFUL, &named("u", FIXED), &named("v", WASTEFUL)];
    let report = |settings: &str| run(settings, sql).swap_remove(1);
    let command = r#""fix_command": "fix --after={}""#;
    let hint = "If no migration after 2 has run in production, let rowdiet make the edits: fix --after=2\n";
    let after = r#""after": "1", "after_setting": "after = {}""#;
    let leave_out = "If these migrations have run in production already, leave them out: after = 3\n";
    let both = report(&format!("{after}, {command}"));
    assert!(both.ends_with(&format!("\n{leave_out}{hint}")), "{both}");
    assert!(report(after).ends_with(leave_out));
}

#[test]
fn a_fix_returns_the_new_texts_and_checks_them() {
    let [first, second, third] = ["t", "u", "v"].map(|table| named(table, WASTEFUL));
    let sql = [first.as_str(), &second, &third];
    let edit = |file: &str| format!("fixed {file}:1: move c above b\n");
    let other_code = "Code in other places that uses these columns by position (INSERT without column names, SELECT *) \
                      needs the new order.\n";
    let fixed = [named("u", FIXED), named("v", FIXED)];
    // The check begins at an older migration than the edits.
    let parts = run(r#""fix_after": "2", "after": "1", "fix_command": "fix {}""#, sql);
    assert_eq!(parts[0], "findings");
    assert!(parts[1].starts_with("V2.sql:1: u wastes"), "{}", parts[1]);
    assert!(
        !parts[1].contains("V3.sql") && !parts[1].contains("let rowdiet"),
        "{}",
        parts[1]
    );
    assert!(
        parts[1].ends_with(&format!("<reason>\n{}", left_alone(2))),
        "{}",
        parts[1]
    );
    assert!(parts[2].starts_with("::error file=V2.sql"), "{}", parts[2]);
    assert_eq!(parts[2].lines().count(), 1, "{}", parts[2]);
    let json: serde_json::Value = serde_json::from_str(&parts[3]).unwrap();
    assert_eq!(json["analysis"]["findings"].as_array().unwrap().len(), 1);
    assert_eq!(
        parts[4..],
        [edit("V3.sql") + other_code, "V3.sql".into(), fixed[1].clone()]
    );
    let parts = run(r#""fix_after": "1", "after": "1""#, sql);
    let log = edit("V2.sql") + &edit("V3.sql") + other_code;
    let [u, v] = fixed;
    assert_eq!(parts[..2], ["clean", "ok: 2 new tables in 2 migrations after 1\n"]);
    assert_eq!(parts[4..], [log, "V2.sql".into(), u, "V3.sql".into(), v]);
    let parts = run(r#""fix_after": "none""#, [WASTEFUL, "", ""]);
    assert_eq!(parts[..2], ["clean", "ok: 1 new table in 3 migrations\n"]);
    assert_eq!(parts[4..], [edit("V1.sql") + other_code, "V1.sql".into(), FIXED.into()]);
}

fn left_alone(newest: u8) -> String {
    format!("The migrations up to {newest} and files without a version count as run, so rowdiet has left them alone.\n")
}

#[test]
fn a_fix_says_why_something_is_left() {
    let by_position = WASTEFUL.to_string() + " INSERT INTO t VALUES (true, 1, true, 2);";
    let other = named("u", &by_position);
    let report = |fix_after: u8, sql| {
        let parts = run(&format!(r#""fix_after": "{fix_after}""#), sql);
        assert_eq!((parts[0].as_str(), &parts[4..]), ("findings", &[String::new()][..]));
        parts[1].clone()
    };
    let by_hand = "What is left needs an edit by hand: ";
    // The user gives the version of the new migration itself.
    let too_new = report(3, ["", "", WASTEFUL]);
    assert!(too_new.contains("V3.sql:1: t wastes"), "{too_new}");
    assert!(too_new.ends_with(&left_alone(3)), "{too_new}");
    // What has run needs no edit by hand either.
    let has_run = report(1, [&by_position, "", ""]);
    assert!(has_run.ends_with(&left_alone(1)), "{has_run}");
    let both = report(1, [WASTEFUL, "", &other]);
    assert!(both.contains(&(left_alone(1) + by_hand)), "{both}");
    let new = report(1, ["", "", &by_position]);
    assert!(new.contains(by_hand) && !new.contains("left them alone"), "{new}");
}

/// The user has just said what has run, so no line may doubt it.
#[test]
fn a_fix_leaves_out_what_has_run() {
    let by_position = WASTEFUL.to_string() + " INSERT INTO t VALUES (true, 1, true, 2);";
    let wasteful = named("u", WASTEFUL);
    let left = |sql| run(r#""fix_after": "2", "after_setting": "after = {}""#, sql).swap_remove(1);
    let older = left(["", &wasteful, &by_position]);
    let leave_out = "If they have run in production, leave them out of the check, too: after = 2\n";
    let by_hand = "What is left needs an edit by hand: ";
    assert!(
        older.contains(&format!("<reason>\n{}{leave_out}{by_hand}", left_alone(2))),
        "{older}"
    );
    let new = left(["", "", &by_position]);
    assert!(new.contains(&format!("<reason>\n{by_hand}")), "{new}");
}

#[test]
fn a_fix_can_have_nothing_to_do() {
    let parts = run(r#""fix_after": "3""#, [FIXED, "", ""]);
    assert_eq!((parts[0].as_str(), &parts[4..]), ("clean", &[String::new()][..]));
    let by_position = WASTEFUL.to_string() + " INSERT INTO t VALUES (true, 1, true, 2);";
    let parts = run(
        r#""fix_after": "none", "fix_command": "fix {}""#,
        [&by_position, "", ""],
    );
    assert_eq!((parts[0].as_str(), &parts[4..]), ("findings", &[String::new()][..]));
    assert!(
        parts[1].contains("\nWhat is left needs an edit by hand: "),
        "{}",
        parts[1]
    );
}

#[test]
fn a_fix_does_not_begin_before_the_check() {
    let error = |settings: &str| run(settings, [WASTEFUL, "", ""]).swap_remove(1);
    let too_old = "`after` says that the migrations up to 2 have run, so the edits cannot begin before that";
    assert_eq!(error(r#""after": "2", "fix_after": "1""#), too_old);
    assert_eq!(error(r#""after": "2", "fix_after": "none""#), too_old);
    assert_eq!(
        error(r#""fix_after": "4""#),
        "nothing to check after 4, the newest migration is 3"
    );
    assert_eq!(
        error(r#""fix_after": "N""#),
        "\"N\" is no migration version such as 133 or V133__x.sql"
    );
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
fn a_fix_knows_the_assumed_types() {
    let sql = "CREATE TABLE t (a boolean, v wat, b boolean, w wat);";
    let parts = run(r#""fix_after": "none", "assume": ["wat=fixed:8:d"]"#, [sql, "", ""]);
    assert_eq!(parts[..2], ["clean", "ok: 1 new table in 3 migrations\n"]);
    assert_eq!(parts[6], "CREATE TABLE t (a boolean, b boolean, v wat, w wat);");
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
