//! End-to-end tests of the compiled `rowdiet` binary against the fixture migration sets:
//! exit codes, output formats, and where the check starts.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The binary, without the variables that a CI runner sets.
fn bin() -> Command {
    plain(Command::new(env!("CARGO_BIN_EXE_rowdiet")))
}

fn plain(mut command: Command) -> Command {
    command.env_remove("GITHUB_ACTIONS").env_remove("GITHUB_WORKSPACE");
    command
}

fn fixtures(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(sub)
}

fn run_with_stdin(command: &mut Command, sql: impl AsRef<[u8]>) -> Output {
    let piped = command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = piped.spawn().unwrap();
    child.stdin.take().unwrap().write_all(sql.as_ref()).unwrap();
    child.wait_with_output().unwrap()
}

fn stdout(out: &Output) -> &str {
    std::str::from_utf8(&out.stdout).unwrap()
}

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap()
}

/// A migration directory that is gone at the end of the test.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str, files: &[(&str, &str)]) -> Self {
        let dir = std::env::temp_dir().join(format!("rowdiet-cli-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, content) in files {
            let file = dir.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        }
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_finding_fails_the_run() {
    let out = bin().current_dir(fixtures("")).arg("wasteful").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stdout(&out),
        "\
wasteful/V1__init.sql:1: account wastes about 12 bytes per row
    fix: move id, balance above active

Postgres pads columns to align them, so their order changes the size of the rows (https://rowdiet.dev). Reordering is free until the migration has run in production.
To keep an order, add a comment to the statement: -- rowdiet:ignore <reason>
If these migrations have run in production already, leave them out: --after 1
If none of the checked migrations has run in production, let rowdiet make the edits: --fix --after none
"
    );
}

#[test]
fn a_clean_run_prints_one_line() {
    let out = bin().arg(fixtures("optimal")).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out), "ok: 1 new table in 1 migration\n");
}

#[test]
fn after_leaves_out_what_has_run() {
    let run = |after: &str| {
        let out = bin()
            .arg(fixtures("wasteful"))
            .args(["--after", after])
            .output()
            .unwrap();
        let messages = format!("{}{}", stdout(&out), String::from_utf8_lossy(&out.stderr));
        (out.status.code().unwrap(), messages)
    };
    let added = "ok: 2 added columns in 1 migration after 1\n";
    assert_eq!(run("1"), (0, added.to_string()));
    let nothing = "ok: no migrations after 2\n";
    assert_eq!(run("V2__add_flags.sql"), (0, nothing.to_string()));
    // So a user can add what the report names to the command of the check.
    let twice = bin()
        .arg(fixtures("wasteful"))
        .args(["--after", "none", "--after", "1"])
        .output()
        .unwrap();
    assert_eq!(stdout(&twice), added);
    let past_the_end = "rowdiet: nothing to check after 3, the newest migration is 2\n";
    assert_eq!(run("3"), (2, past_the_end.to_string()));
    let (code, message) = run("main");
    assert_eq!(code, 2);
    assert!(message.contains("\"main\" is no migration version"), "{message}");
}

#[test]
fn a_failed_run_names_the_start_that_leaves_everything_out() {
    let sql = "CREATE TABLE t (a boolean, b bigint, c boolean, d bigint)";
    let versions = TempDir::new("hint", &[("V1.sql", ""), ("V2_10__x.sql", sql), ("V3.sql", "")]);
    let hint = "\nIf these migrations have run in production already, leave them out: --after";
    for args in [&[][..], &["--after", "1"], &["--format", "github"]] {
        let out = bin().arg(&versions.0).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(stdout(&out).contains(&format!("{hint} 2_10\n")), "{}", stdout(&out));
    }
    let none = TempDir::new("no-hint", &[("schema.sql", sql)]);
    let out = bin().arg(&none.0).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!stdout(&out).contains(hint), "{}", stdout(&out));
}

/// The website and the plugins read these names, so a change here breaks them.
#[test]
fn json_carries_the_findings_and_the_tables() {
    let sql = "CREATE TABLE \"Event\" (id uuid NOT NULL, at timestamptz NOT NULL, x wat_type);
CREATE TABLE t (a boolean, b bigint, c char(3), d bigint);";
    let checkout = TempDir::new("json", &[]);
    std::fs::create_dir(checkout.0.join("db")).unwrap();
    std::fs::write(checkout.0.join("db/V1_2__x.sql"), sql).unwrap();
    let out = bin()
        .current_dir(&checkout.0)
        .args(["db", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let at = |line: u32| serde_json::json!({ "source": "db/V1_2__x.sql", "line": line });
    let column = |name: &str, type_name: &str, kind: serde_json::Value, not_null: bool| serde_json::json!({ "name": name, "type_display": type_name, "kind": kind, "not_null": not_null });
    let order = |gaps: &[f64], padding: f64| serde_json::json!({ "gaps": gaps, "padding": padding, "footprint": null, "rows_per_page": null });
    let bigint = serde_json::json!({ "fixed": { "len": 8, "align": "double" } });
    let expected = serde_json::json!({
        "rowdiet": env!("CARGO_PKG_VERSION"),
        "analysis": {
            "findings": [{
                "origin": at(2),
                "table": "t",
                "added": false,
                "bytes_per_row": 8.0,
                "fix": "move c above b",
                "edit": { "byte_start": 105, "byte_end": 124, "text": "c char(3), b bigint" },
                "order": ["a", "c", "b", "d"],
            }],
            "checked": { "migrations": 1, "tables": 2, "columns": 0 },
            "after": null,
            "clean_after": "1_2",
            "tables": [
                {
                    "name": "Event",
                    "display": "\"Event\"",
                    "origin": at(1),
                    "ignored": false,
                    "incomplete": false,
                    "tier": "estimate",
                    "natts": 3,
                    "columns": [
                        column("id", "uuid", serde_json::json!({ "fixed": { "len": 16, "align": "char" } }), true),
                        column("at", "timestamptz", bigint.clone(), true),
                        column("x", "wat_type", serde_json::json!({ "varlena": { "align": "double", "usual_len": null } }), false),
                    ],
                    "header": 24,
                    "current": order(&[0.0, 0.0, 0.0, 3.5], 3.5),
                    "suggested": order(&[0.0, 0.0, 0.0, 3.5], 3.5),
                    "suggested_order": ["id", "at", "x"],
                    "avoidable_bytes_per_row": 0.0,
                },
                {
                    "name": "t",
                    "display": "t",
                    "origin": at(2),
                    "ignored": false,
                    "incomplete": false,
                    "tier": "estimate",
                    "natts": 4,
                    "columns": [
                        column("a", "bool", serde_json::json!({ "fixed": { "len": 1, "align": "char" } }), false),
                        column("b", "int8", bigint.clone(), false),
                        column("c", "bpchar(3)", serde_json::json!({ "varlena": { "align": "int", "usual_len": 4 } }), false),
                        column("d", "int8", bigint, false),
                    ],
                    "header": 24,
                    "current": order(&[0.0, 7.0, 0.0, 4.0, 0.0], 11.0),
                    "suggested": order(&[0.0, 0.0, 3.0, 0.0, 0.0], 3.0),
                    "suggested_order": ["a", "c", "b", "d"],
                    "avoidable_bytes_per_row": 8.0,
                },
            ],
            "notes": [{
                "origin": at(1),
                "kind": "unknown_type",
                "warning": true,
                "detail": "type wat_type is unknown and counts as text (describe it with --assume-type, with assumeTypes in Gradle and Maven, or with Config::assume)",
            }],
        },
    });
    assert_eq!(json(&out), expected);
}

mod github_actions {
    use super::*;

    fn in_actions() -> Command {
        let mut command = bin();
        command.env("GITHUB_ACTIONS", "true");
        command
    }

    #[test]
    fn get_annotations_without_a_flag() {
        let out = in_actions()
            .env("GITHUB_WORKSPACE", fixtures("").parent().unwrap())
            .current_dir(fixtures("wasteful"))
            .arg(".")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let expected = "::error file=fixtures/wasteful/V1__init.sql,line=1,title=rowdiet::\
                        fixtures/wasteful/V1__init.sql:1: account wastes about 12 bytes per row\
                        %0A    fix: move id, balance above active%0A";
        assert!(stdout(&out).starts_with(expected), "{}", stdout(&out));
    }

    #[test]
    fn name_the_files_of_warnings_the_same_way() {
        let dir = TempDir::new("checkout", &[("V1.sql", "CREATE TABLE t (a int) nonsense;")]);
        let out = in_actions()
            .env("GITHUB_WORKSPACE", dir.0.parent().unwrap())
            .current_dir(&dir.0)
            .arg(".")
            .output()
            .unwrap();
        let folder = dir.0.file_name().unwrap().to_str().unwrap();
        let expected = format!("::warning file={folder}/V1.sql,line=1,title=rowdiet::{folder}/V1.sql:1: table t");
        assert!(stdout(&out).starts_with(&expected), "{}", stdout(&out));
    }

    #[test]
    fn keep_the_paths_that_are_outside_the_checkout() {
        let out = in_actions()
            .env("GITHUB_WORKSPACE", fixtures("optimal"))
            .current_dir(fixtures(""))
            .arg("wasteful")
            .output()
            .unwrap();
        assert!(
            stdout(&out).starts_with("::error file=wasteful/V1__init.sql,line=1,"),
            "{}",
            stdout(&out)
        );
    }

    // The version counts as the path has it, and the annotation goes to the real file.
    #[cfg(unix)]
    #[test]
    fn follow_a_link_to_its_file() {
        let checkout = TempDir::new(
            "link",
            &[("shared.sql", "CREATE TABLE t (a int, b bigint, c int, d bigint)")],
        );
        std::fs::create_dir(checkout.0.join("db")).unwrap();
        std::os::unix::fs::symlink("../shared.sql", checkout.0.join("db/V5__t.sql")).unwrap();
        let run = |after: &str| {
            let mut command = in_actions();
            command.env("GITHUB_WORKSPACE", &checkout.0).current_dir(&checkout.0);
            command.args(["db", "--after", after]).output().unwrap()
        };
        let out = run("4");
        assert!(
            stdout(&out).starts_with("::error file=shared.sql,line=1,"),
            "{}",
            stdout(&out)
        );
        assert_eq!(stdout(&run("5")), "ok: no migrations after 5\n");
    }

    #[test]
    fn stdin_next_to_a_folder_keeps_its_name() {
        let mut command = in_actions();
        command.env("GITHUB_WORKSPACE", fixtures("").parent().unwrap());
        command.current_dir(fixtures("")).args(["-", "wasteful"]);
        let out = run_with_stdin(&mut command, "CREATE TABLE t (a int, b bigint, c int, d bigint);");
        for file in ["<stdin>", "fixtures/wasteful/V1__init.sql"] {
            let annotation = format!("::error file={file},line=1,");
            assert!(stdout(&out).contains(&annotation), "{}", stdout(&out));
        }
    }

    #[test]
    fn a_chosen_format_wins() {
        let text = in_actions()
            .arg(fixtures("wasteful"))
            .args(["--format", "text"])
            .output()
            .unwrap();
        assert!(!stdout(&text).contains("::error"), "{}", stdout(&text));
        let github = bin()
            .arg(fixtures("wasteful"))
            .args(["--format", "github"])
            .output()
            .unwrap();
        assert!(stdout(&github).starts_with("::error file="), "{}", stdout(&github));
        let elsewhere = bin()
            .env("GITHUB_ACTIONS", "false")
            .arg(fixtures("wasteful"))
            .output()
            .unwrap();
        assert!(!stdout(&elsewhere).contains("::error"), "{}", stdout(&elsewhere));
    }
}

#[test]
fn stdin_source() {
    let sql = "CREATE TABLE t (a int, b bigint, c int, d bigint);";
    let out = run_with_stdin(bin().arg("-"), sql);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).starts_with("<stdin>:1: t wastes about 8 bytes per row\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_wrong_byte_in_stdin_stops_nothing() {
    let sql = b"CREATE TABLE t (a int, b bigint, c int, d bigint); -- caf\xe9";
    assert_eq!(run_with_stdin(bin().arg("-"), sql).status.code(), Some(1));
}

#[test]
fn an_empty_stdin_is_an_error() {
    let out = bin().arg("-").stdin(Stdio::null()).output().unwrap();
    let message = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), message.as_str()),
        (Some(2), "rowdiet: stdin is empty\n")
    );
}

#[test]
fn paths_without_migrations_are_errors() {
    let empty = TempDir::new("empty", &[("readme.txt", "not sql")]);
    for (path, reason) in [
        (empty.0.as_path(), "no .sql files here"),
        (Path::new("no/such.sql"), ""),
    ] {
        let out = bin().arg(path).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        let message = String::from_utf8(out.stderr).unwrap();
        let expected = format!("rowdiet: {}: {reason}", path.display());
        assert!(message.starts_with(&expected), "{message}");
    }
}

#[test]
fn cargo_subcommand_shim() {
    let run = |fixture: &str| {
        plain(Command::new(env!("CARGO_BIN_EXE_cargo-rowdiet")))
            .arg("rowdiet")
            .arg(fixtures(fixture))
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(run("optimal"), Some(0));
    assert_eq!(run("wasteful"), Some(1));
}

#[test]
fn help_and_version_are_no_errors() {
    for (flag, start) in [("--help", "Finds the columns"), ("--version", "rowdiet ")] {
        let out = bin().arg(flag).output().unwrap();
        assert_eq!((out.status.code(), out.stderr.len()), (Some(0), 0), "{flag}");
        assert!(stdout(&out).starts_with(start), "{}", stdout(&out));
    }
}

#[test]
fn flags_of_the_first_version_point_to_the_upgrade_notes() {
    for (args, flags) in [
        ("--update-baseline --rows 1000", "--update-baseline, --rows"),
        (
            "--fail-on-degraded --suggest --accept t",
            "--fail-on-degraded, --suggest, --accept",
        ),
        (
            "--parser pg-exact --fail-over=8 --baseline b.json",
            "--parser, --fail-over, --baseline",
        ),
        ("--after 1 --baseline=b.json", "--baseline"),
    ] {
        let out = bin().args(args.split(' ')).arg(fixtures("optimal")).output().unwrap();
        let message = String::from_utf8(out.stderr).unwrap();
        let expected = format!(
            "rowdiet: gone since version 0.2: {flags}, see https://github.com/rowdiet/rowdiet#upgrade-from-01\n"
        );
        assert_eq!((out.status.code(), message), (Some(2), expected), "{args}");
    }
}

/// Linux has a device that is always full.
#[cfg(target_os = "linux")]
#[test]
fn a_report_that_cannot_be_written_is_an_error() {
    let full = std::fs::File::options().write(true).open("/dev/full").unwrap();
    let out = bin().arg(fixtures("optimal")).stdout(full).output().unwrap();
    let message = String::from_utf8(out.stderr).unwrap();
    assert!(message.starts_with("rowdiet: cannot write the report: "), "{message}");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_reader_that_left_changes_nothing() {
    let mut child = bin()
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let sql = b"CREATE TABLE t (a int, b bigint, c int, d bigint);";
    child.stdin.take().unwrap().write_all(sql).unwrap();
    let out = child.wait_with_output().unwrap();
    let message = String::from_utf8(out.stderr).unwrap();
    assert_eq!((out.status.code(), message.as_str()), (Some(1), ""));
}

#[test]
fn an_unreadable_table_warns() {
    let dir = TempDir::new(
        "unreadable",
        &[("V1__b.sql", "SELECT 1;\nCREATE TABLE broken (a @@@ int);")],
    );
    let out = bin().arg(&dir.0).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let warning = "V1__b.sql:2: warning: table broken is not checked, its CREATE TABLE cannot be read: ";
    assert!(stdout(&out).contains(warning), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("\nno findings, but 1 warning in 1 migration\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_type_can_be_described() {
    let dir = TempDir::new("assume", &[("V1.sql", "CREATE TABLE t (a int, b ean13, c int);")]);
    let run = |spec: &str| bin().arg(&dir.0).args(["--assume-type", spec]).output().unwrap();
    let out = run("ean13=fixed:8:d");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).contains("V1.sql:1: t wastes about 8 bytes per row\n"),
        "{}",
        stdout(&out)
    );
    let out = run("ean13=fixed:8");
    let message = String::from_utf8(out.stderr).unwrap();
    let usage = "rowdiet: --assume-type `ean13=fixed:8`: expected NAME=varlena:ALIGN or NAME=fixed:LEN:ALIGN\n";
    assert_eq!((out.status.code(), message.as_str()), (Some(2), usage));
}

#[test]
fn a_file_that_two_paths_name_counts_once() {
    let dir = TempDir::new("twice", &[("V1.sql", "CREATE TABLE t (id bigint);")]);
    let paths = [".", "V1.sql", "./V1.sql"].map(|path| dir.0.join(path));
    let out = bin().args(paths).output().unwrap();
    assert_eq!(stdout(&out), "ok: 1 new table in 1 migration\n");
}

#[test]
fn files_without_versions_run_in_the_order_of_their_names() {
    let files = [
        ("account.sql", "CREATE TABLE account (id bigint);"),
        (
            "account_limits.sql",
            "ALTER TABLE account ADD low integer, ADD total bigint, ADD high integer;",
        ),
    ];
    let dir = TempDir::new("names", &files);
    let out = bin().current_dir(&dir.0).arg(".").output().unwrap();
    let start = "./account_limits.sql:1: the columns added to account waste about 8 bytes per row\n";
    assert!(stdout(&out).starts_with(start), "{}", stdout(&out));
}

#[test]
fn folders_and_files_make_one_sequence() {
    let create = "CREATE TABLE o (a boolean, b bigint);";
    let one = TempDir::new("one", &[("V1__create.sql", create), ("V10__x.sql", "")]);
    let other = TempDir::new("other", &[("V2__alter.sql", "ALTER TABLE o ADD COLUMN c int;")]);
    for paths in [
        [&one.0, &other.0],
        [&other.0, &one.0],
        [&other.0.join("V2__alter.sql"), &one.0],
    ] {
        let out = bin().args(["--format", "json"]).args(paths).output().unwrap();
        assert_eq!(json(&out)["analysis"]["tables"][0]["natts"], 3);
    }
    let run = |after: &str| {
        bin()
            .args([&one.0, &other.0])
            .args(["--after", after])
            .output()
            .unwrap()
    };
    assert_eq!(stdout(&run("1")), "ok: 1 added column in 2 migrations after 1\n");
    assert_eq!(stdout(&run("2")), "ok: no columns to check in 1 migration after 2\n");
}

mod fix {
    use super::*;

    const WASTEFUL: &str = "CREATE TABLE t (\n  a boolean, -- é\n  b bigint, -- b\n  c boolean,\n  d bigint\n);\n";
    const FIXED: &str = "CREATE TABLE t (\n  a boolean, -- é\n  c boolean,\n  b bigint, -- b\n  d bigint\n);\n";
    const POSITIONS: &str = "Code in other places that uses these columns by position (INSERT without column names, \
                             SELECT *) needs the new order.\n";
    const OK: &str = "ok: 1 new table in 1 migration\n";

    /// Exit code, stdout and stderr of `rowdiet --fix` in the folder.
    fn run(folder: &TempDir, args: &[&str]) -> (i32, String, String) {
        let out = bin()
            .current_dir(&folder.0)
            .arg("--fix")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
        (out.status.code().unwrap(), text(&out.stdout), text(&out.stderr))
    }

    fn read(folder: &TempDir, name: &str) -> String {
        std::fs::read_to_string(folder.0.join(name)).unwrap()
    }

    #[test]
    fn makes_each_edit_once() {
        let table = |sql: &str, name: &str| sql.replace(" t ", &format!(" {name} "));
        let two = |columns: &str, sql: &str| format!("ALTER TABLE t {columns};\n{}", table(sql, "v"));
        let [second, third] = [
            table(WASTEFUL, "u"),
            two("ADD e int, ADD f bigint, ADD g int", WASTEFUL),
        ];
        let files = [("V1.sql", WASTEFUL), ("V2.sql", &second), ("V3.sql", &third)];
        let folder = TempDir::new("fix", &files);
        let fixed = "fixed ./V2.sql:1: move c above b\n\
                     fixed ./V3.sql:1: move g above f\n\
                     fixed ./V3.sql:2: move c above b\n";
        let ok = "ok: 2 new tables and 3 added columns in 2 migrations after 1\n";
        let [second, third] = [table(FIXED, "u"), two("ADD e int, ADD g int, ADD f bigint", FIXED)];
        for messages in [format!("{fixed}{POSITIONS}"), String::new()] {
            assert_eq!(run(&folder, &[".", "--after", "1"]), (0, ok.to_string(), messages));
            assert_eq!(files.map(|(name, _)| read(&folder, name)), [WASTEFUL, &second, &third]);
        }
    }

    #[test]
    fn reports_what_is_left() {
        let insert = "INSERT INTO u VALUES (true, 1, true, 2);\n";
        let by_hand = WASTEFUL.replace(" t ", " u ") + insert;
        // It goes on behind a finding without an edit.
        let folder = TempDir::new("fix-left", &[("V1.sql", &by_hand), ("V2.sql", WASTEFUL)]);
        for (fixed, format) in [(true, "text"), (false, "github")] {
            let (code, report, messages) = run(&folder, &["V1.sql", "V2.sql", "--format", format]);
            assert_eq!(code, 1);
            assert!(!report.contains("V2.sql"), "{report}");
            assert!(
                report.contains("then check what uses the columns by position: the INSERT at line 7"),
                "{report}"
            );
            let hint = "<reason>\nWhat is left needs an edit by hand: something uses the columns by position, a comment, \
                        a comma or a second column of the same name is in the way, several statements add them, or \
                        they stand in a DO block, in a CREATE SCHEMA or in a file that is not UTF-8.\n";
            assert!(report.ends_with(hint), "{report}");
            assert_eq!(
                messages.starts_with("fixed V2.sql:1: move c above b\n"),
                fixed,
                "{messages}"
            );
        }
        assert_eq!(read(&folder, "V1.sql"), by_hand);
        let check = bin().arg(folder.0.join("V1.sql")).output().unwrap();
        assert!(
            stdout(&check).ends_with("leave them out: --after 1\n"),
            "{}",
            stdout(&check)
        );
    }

    #[test]
    fn takes_only_what_has_not_run() {
        let folder = TempDir::new("fix-guard", &[("V1.sql", WASTEFUL)]);
        let after = "rowdiet: --fix on a folder needs --after N, where N is the newest version that has run in \
                     production, or 'none' if none has. Without versions, name only the files that have not run: \
                     --fix sees only these.\n";
        let stdin = "rowdiet: --fix changes files, so it cannot take stdin or a pipe\n";
        for (args, message) in [
            (&["."][..], after),
            (&["V1.sql", "."], after),
            (&["V1.sql", "-"], stdin),
            #[cfg(unix)]
            (&["V1.sql", "/dev/stdin"], stdin),
        ] {
            assert_eq!(run(&folder, args), (2, String::new(), message.to_string()));
        }
        let (code, _, message) = run(&folder, &["V1.sql", "V2.sql"]);
        assert!(code == 2 && message.starts_with("rowdiet: V2.sql: "), "{message}");
        assert_eq!(read(&folder, "V1.sql"), WASTEFUL);
        for (args, ok) in [
            (&["V1.sql"][..], OK),
            (&[".", "--after", "0"], "ok: 1 new table in 1 migration after 0\n"),
            (&[".", "--after", "none"], OK),
        ] {
            std::fs::write(folder.0.join("V1.sql"), WASTEFUL).unwrap();
            let (code, report, _) = run(&folder, args);
            assert_eq!((code, report.as_str()), (0, ok));
            assert_eq!(read(&folder, "V1.sql"), FIXED);
        }
    }

    #[test]
    fn says_how_to_get_the_edits() {
        let check = |args: &[&str], stdin: &str| {
            let files = [
                ("db/V1.sql", FIXED),
                ("db/V2.sql", &WASTEFUL.replace(" t ", " u ")),
                ("plain/t.sql", WASTEFUL),
            ];
            let folder = TempDir::new("fix-hint", &files);
            let mut run = bin()
                .current_dir(&folder.0)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            run.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
            let out = run.wait_with_output().unwrap();
            assert_eq!(out.status.code(), Some(1), "{args:?}");
            let hint = stdout(&out).lines().find(|line| line.contains("let rowdiet"));
            hint.unwrap_or_default().to_string()
        };
        let after = |version: u8| {
            format!(
                "If no migration after {version} has run in production, let rowdiet make the edits: --fix --after \
                 {version}"
            )
        };
        let none =
            "If none of the checked migrations has run in production, let rowdiet make the edits: --fix --after none";
        for (args, hint) in [
            (&["db"][..], after(1)),
            (&["db", "--after", "0"], after(1)),
            (&["db/V1.sql", "db/V2.sql"], after(1)),
            // The older ones can have run, since rowdiet does not see them.
            (&["db/V2.sql"], none.to_string()),
            (&["db/V2.sql", "--after", "0"], after(0)),
            (&["plain"], none.to_string()),
            (&["plain/t.sql"], none.to_string()),
            (&["db", "--format", "github"], after(1)),
        ] {
            assert_eq!(check(args, ""), hint, "{args:?}");
        }
        assert_eq!(check(&["-"], WASTEFUL), "");
        #[cfg(unix)]
        assert_eq!(check(&["/dev/stdin"], WASTEFUL), "");
    }

    /// Each of these drops asks for another edit of the new table.
    #[test]
    fn goes_on_until_nothing_is_left() {
        let table = "CREATE TABLE t (\n  a boolean,\n  b bigint,\n  c text,\n  d bigint,\n  e bigint,\n  f bigint,\n  \
                     g bigint,\n  h int\n);\n";
        let drops = ["f", "b", "d", "e", "a"].map(|column| format!("ALTER TABLE t DROP COLUMN {column};\n"));
        let names = ["V2.sql", "V3.sql", "V4.sql", "V5.sql", "V6.sql"];
        let later = names.into_iter().zip(drops.iter().map(String::as_str));
        let files: Vec<(&str, &str)> = [("V1.sql", table)].into_iter().chain(later).collect();
        let folder = TempDir::new("fix-again", &files);
        let (code, report, messages) = run(&folder, &[".", "--after", "0"]);
        assert_eq!(
            (code, report.as_str()),
            (0, "ok: 1 new table in 6 migrations after 0\n")
        );
        assert_eq!(messages.matches("fixed ./V1.sql:1: ").count(), 6, "{messages}");
        assert_eq!(messages.matches(POSITIONS).count(), 1, "{messages}");
    }

    #[test]
    fn leaves_every_file_alone_when_one_cannot_change() {
        let fine = FIXED.replace(" t ", " v ");
        let last = WASTEFUL.replace(" t ", " u ");
        let folder = TempDir::new(
            "fix-error",
            &[("V1.sql", WASTEFUL), ("V2.sql", &last), ("V3.sql", &fine)],
        );
        let set_readonly = |name: &str, readonly: bool| {
            let file = folder.0.join(name);
            let mut permissions = std::fs::metadata(&file).unwrap().permissions();
            permissions.set_readonly(readonly);
            std::fs::set_permissions(&file, permissions).unwrap();
            // The administrator can write to such a file.
            std::fs::OpenOptions::new().write(true).open(&file).is_err()
        };
        let args = ["V1.sql", "V2.sql", "V3.sql"];
        if set_readonly("V2.sql", true) {
            let (code, report, message) = run(&folder, &args);
            assert_eq!((code, report.as_str()), (2, ""));
            assert!(message.starts_with("rowdiet: V2.sql: "), "{message}");
            assert!(message.ends_with(", so --fix has written nothing\n"), "{message}");
            assert_eq!([read(&folder, "V1.sql"), read(&folder, "V2.sql")], [WASTEFUL, &last]);
        }
        // A file that needs no edit can be read-only.
        set_readonly("V2.sql", false);
        set_readonly("V3.sql", true);
        assert_eq!(run(&folder, &args).0, 0);
        assert_eq!(read(&folder, "V1.sql"), FIXED);
    }

    /// The second file is larger than the shell allows.
    #[cfg(unix)]
    #[test]
    fn names_the_files_to_look_at_after_an_error() {
        let large = WASTEFUL.to_string() + &"-- x\n".repeat(1000);
        let folder = TempDir::new(
            "fix-torn",
            &[("V1.sql", WASTEFUL), ("V2.sql", &large), ("V3.sql", WASTEFUL)],
        );
        let out = plain(Command::new("sh"))
            .current_dir(&folder.0)
            .args([
                "-c",
                "trap '' XFSZ; ulimit -f 1; exec \"$0\" --fix V1.sql V2.sql V3.sql",
            ])
            .arg(env!("CARGO_BIN_EXE_rowdiet"))
            .output()
            .unwrap();
        assert_eq!((out.status.code(), stdout(&out)), (Some(2), ""));
        let message = String::from_utf8(out.stderr).unwrap();
        assert!(message.starts_with("rowdiet: V2.sql: "), "{message}");
        assert!(
            message.ends_with(". Check what --fix has changed: V1.sql, V2.sql\n"),
            "{message}"
        );
        assert_eq!([read(&folder, "V1.sql"), read(&folder, "V3.sql")], [FIXED, WASTEFUL]);
        // And none is left empty.
        assert_eq!(read(&folder, "V2.sql").len(), large.len());
    }

    #[test]
    fn leaves_a_file_that_is_no_utf8() {
        let latin1: Vec<u8> = WASTEFUL.chars().map(|c| c as u8).collect();
        let folder = TempDir::new("fix-latin1", &[("V1.sql", WASTEFUL), ("V2.sql", "")]);
        std::fs::write(folder.0.join("V2.sql"), &latin1).unwrap();
        let (code, report, _) = run(&folder, &["V1.sql", "V2.sql"]);
        assert_eq!(code, 1);
        assert!(report.contains("or in a file that is not UTF-8"), "{report}");
        assert_eq!(read(&folder, "V1.sql"), FIXED);
        assert_eq!(std::fs::read(folder.0.join("V2.sql")).unwrap(), latin1);
    }

    #[test]
    fn makes_all_edits_when_nobody_reads_its_messages() {
        // More tables than passes.
        let tables = |table: &str| -> String { (0..101).map(|n| table.replace(" t ", &format!(" t{n} "))).collect() };
        let folder = TempDir::new("fix-pipe", &[("V1.sql", &tables(WASTEFUL))]);
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let status = bin()
            .current_dir(&folder.0)
            .args(["--fix", "V1.sql"])
            .stdout(Stdio::null())
            .stderr(writer)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0));
        assert_eq!(read(&folder, "V1.sql"), tables(FIXED));
    }

    /// The annotations name the files from the root of the checkout, which can be another folder.
    #[test]
    fn finds_its_files_in_a_workflow() {
        let folder = TempDir::new("fix-github", &[("db/V1.sql", WASTEFUL)]);
        let out = bin()
            .current_dir(folder.0.join("db"))
            .env("GITHUB_WORKSPACE", &folder.0)
            .args(["V1.sql", "--fix", "--format", "github"])
            .output()
            .unwrap();
        assert_eq!((out.status.code(), stdout(&out)), (Some(0), OK));
        assert_eq!(read(&folder, "db/V1.sql"), FIXED);
    }

    #[test]
    fn keeps_json_apart_from_its_messages() {
        let folder = TempDir::new("fix-json", &[("V1.sql", WASTEFUL)]);
        let (code, report, messages) = run(&folder, &["V1.sql", "--format", "json"]);
        assert_eq!(code, 0);
        let report: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(report["analysis"]["findings"], serde_json::json!([]));
        assert_eq!(messages, format!("fixed V1.sql:1: move c above b\n{POSITIONS}"));
    }
}

/// Names in the migrations come from the pull request, and the runner takes commands from the log.
mod hostile_names {
    use super::*;

    /// Lines the GitHub runner would execute: a `::` command after leading whitespace, or `##[` anywhere.
    fn workflow_commands(output: &str) -> Vec<&str> {
        output
            .split(['\n', '\r'])
            .filter(|line| line.trim_start().starts_with("::") || line.contains("##["))
            .collect()
    }

    fn run(format: &str) -> Output {
        bin()
            .arg(fixtures("injection"))
            .args(["--format", format])
            .output()
            .unwrap()
    }

    #[test]
    fn stay_text_in_the_text_report() {
        let out = run("text");
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(workflow_commands(stdout(&out)), [""; 0], "{}", stdout(&out));
        for shape in [
            "::error file",
            "::stop-commands::",
            "::add-mask::",
            "::error::TYPE-NOTE",
        ] {
            let escaped = format!(r"\n{shape}");
            assert!(
                stdout(&out).contains(&escaped),
                "{shape} not shown escaped:\n{}",
                stdout(&out)
            );
        }
    }

    #[test]
    fn stay_inside_their_annotation() {
        let out = run("github");
        assert!(!stdout(&out).contains('\r'), "{}", stdout(&out));
        let commands = workflow_commands(stdout(&out));
        assert_eq!(commands.len(), 6, "{}", stdout(&out));
        for command in commands {
            let level = if command.contains("TYPE-NOTE") {
                "warning"
            } else {
                "error"
            };
            assert!(command.starts_with(&format!("::{level} file=")), "{command}");
        }
        assert!(
            stdout(&out).contains(r#"move "c\n::stop-commands::tok2" above "b "#),
            "{}",
            stdout(&out)
        );
    }

    #[test]
    fn stay_on_the_line_of_an_error() {
        let out = bin().arg("no\n::error::such.sql").output().unwrap();
        let message = String::from_utf8(out.stderr).unwrap();
        assert!(message.starts_with(r"rowdiet: no\n::error::such.sql: "), "{message}");
        assert_eq!(workflow_commands(&message), [""; 0]);
        // A shell expands `*.sql` to names that look like options.
        let out = bin().arg("--no\n::error::such.sql").output().unwrap();
        let message = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(message.starts_with("error: unexpected argument '--no\n"), "{message}");
        assert_eq!(workflow_commands(&message), [""; 0], "{message}");
    }

    #[test]
    fn stay_on_the_line_of_an_edit() {
        let sql = "CREATE TABLE t (a boolean, b bigint, \"\n::error::c\" boolean, d bigint);";
        let folder = TempDir::new("hostile-fix", &[("V1\n::error::.sql", sql)]);
        let out = bin().arg(&folder.0).args(["--fix", "--after", "0"]).output().unwrap();
        let message = String::from_utf8(out.stderr).unwrap();
        assert!(
            message.contains(r#"V1\n::error::.sql:1: move "\n::error::c" above b"#),
            "{message}"
        );
        assert_eq!(workflow_commands(&message), [""; 0]);
    }

    #[test]
    fn round_trip_in_json() {
        let out = run("json");
        assert_eq!(workflow_commands(stdout(&out)), [""; 0]);
        let value = json(&out);
        let tables = value["analysis"]["tables"].as_array().unwrap();
        let names: Vec<&str> = tables.iter().map(|table| table["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"evil\r\n::add-mask::secret"), "{names:?}");
        assert!(names.contains(&"bracket ##[error]INJECTED-V1"), "{names:?}");
    }
}
