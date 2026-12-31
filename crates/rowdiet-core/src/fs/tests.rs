use super::*;

/// A folder that is gone at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str, files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir().join(format!("rowdiet-fs-{}-{tag}", std::process::id()));
        for (name, content) in files {
            let file = root.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        }
        Self(root)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn after(version: &str) -> Config {
    Config {
        after: Some(version.parse().unwrap()),
        ..Config::default()
    }
}

#[test]
fn files_without_a_version_come_by_name() {
    let add = "ALTER TABLE account ADD COLUMN a int;";
    let create = "CREATE TABLE account (id bigint);";
    let folder = Folder::new("names", &[("account.sql", create), ("account_limits.sql", add)]);
    let analysis = analyze_dir(&folder.0, &Config::default()).unwrap();
    assert_eq!((analysis.tables[0].natts, analysis.notes.len()), (2, 0));
}

#[test]
fn the_name_of_the_folder_is_no_version() {
    let folder = Folder::new("numbered", &[("2_app/V3__a.sql", ""), ("2_app/R__view.sql", "")]);
    let analysis = analyze_dir(folder.0.join("2_app"), &after("1")).unwrap();
    assert_eq!(analysis.checked.migrations, 1);
}

#[test]
fn recursion_spans_subdirectories_and_extension_case() {
    let files = [
        ("V1__init.sql", "CREATE TABLE n (a int NOT NULL);"),
        ("sub/V2__more.SQL", "ALTER TABLE n ADD COLUMN b bigint NOT NULL;"),
        (
            "sub/deeper/V10__even.Sql",
            "ALTER TABLE n ADD COLUMN c smallint NOT NULL;",
        ),
    ];
    let folder = Folder::new("nested", &files);
    let analysis = analyze_dir(&folder.0, &Config::default()).unwrap();
    assert_eq!(analysis.tables[0].natts, 3, "notes: {:?}", analysis.notes);
    assert!(analysis.notes.is_empty(), "{:?}", analysis.notes);
}

#[cfg(unix)]
#[test]
fn symlinked_directories_are_not_entered() {
    // One fixture, both hazards: a loop link pointing back up (a cycle would collect V1 once
    // per traversal depth) and a directory reachable only through a link.
    let files = [
        ("scanned/V1__init.sql", "CREATE TABLE s (a int NOT NULL);"),
        ("outside/V2__linked.sql", "ALTER TABLE s ADD COLUMN b bigint NOT NULL;"),
    ];
    let folder = Folder::new("symdir", &files);
    let scanned = folder.0.join("scanned");
    std::os::unix::fs::symlink(&folder.0, scanned.join("loop")).unwrap();
    std::os::unix::fs::symlink(folder.0.join("outside"), scanned.join("linked")).unwrap();
    assert_eq!(collect_sql_files(&scanned).unwrap(), [scanned.join("V1__init.sql")]);
}

#[cfg(unix)]
#[test]
fn symlinked_sql_files_are_read_through() {
    let folder = Folder::new("symfile", &[("target.sql", "CREATE TABLE via_link (a int NOT NULL);")]);
    let scanned = folder.0.join("scanned");
    std::fs::create_dir(&scanned).unwrap();
    std::os::unix::fs::symlink("../target.sql", scanned.join("V1__link.sql")).unwrap();
    let analysis = analyze_dir(&scanned, &Config::default()).unwrap();
    assert_eq!(analysis.tables.len(), 1, "notes: {:?}", analysis.notes);
    assert_eq!(analysis.tables[0].display, "via_link");
}

#[test]
fn hidden_entries_are_skipped_but_a_hidden_root_works() {
    let files = [
        (".migrations/V1__init.sql", ""),
        (".migrations/.stray.sql", ""),
        (".migrations/.editor/V9__junk.sql", ""),
    ];
    let folder = Folder::new("hidden", &files);
    let root = folder.0.join(".migrations");
    assert_eq!(collect_sql_files(&root).unwrap(), [root.join("V1__init.sql")]);
}

#[test]
fn a_file_in_another_encoding_is_read() {
    let folder = Folder::new("latin", &[("V1.sql", "")]);
    std::fs::write(folder.0.join("V1.sql"), b"CREATE TABLE t (a int); -- caf\xe9").unwrap();
    let analysis = analyze_dir(&folder.0, &Config::default()).unwrap();
    assert_eq!(analysis.tables.len(), 1);
}

#[test]
fn a_directory_without_sql_is_an_error() {
    let folder = Folder::new("empty", &[("readme.txt", "not sql")]);
    let error = analyze_dir(&folder.0, &Config::default()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(error.to_string(), format!("{}: no .sql files here", folder.0.display()));
}

#[test]
fn a_wrong_start_is_an_error() {
    let folder = Folder::new("after", &[("V1.sql", ""), ("V2.sql", "")]);
    let run = |version: &str| analyze_dir(&folder.0, &after(version));
    assert_eq!(run("1").unwrap().checked.migrations, 1);
    assert_eq!(run("3").unwrap_err().kind(), io::ErrorKind::InvalidInput);
}
