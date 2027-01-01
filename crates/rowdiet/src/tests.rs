use super::*;

/// The second of two files changes between the check and the fix.
#[test]
fn a_file_that_is_no_longer_what_was_checked_stops_the_fix() {
    let folder = std::env::temp_dir().join(format!("rowdiet-changed-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let files = ["V1.sql", "V2.sql"].map(|name| folder.join(name));
    let table = |name: &str| format!("CREATE TABLE {name} (a boolean, b bigint, c boolean, d bigint);");
    let sources = [(&files[0], table("t")), (&files[1], table("u"))].map(|(file, sql)| {
        std::fs::write(file, &sql).unwrap();
        SqlSource::new(file.to_str().unwrap(), sql)
    });
    let fix_all = || {
        let config = Config::default();
        fix(analyze(&sources, &config).unwrap(), &sources, &config).unwrap_err()
    };
    std::fs::write(&files[1], table("v")).unwrap();
    let changed = fix_all();
    let left = files.each_ref().map(|file| std::fs::read_to_string(file).unwrap());
    // This is also what happens to a path that is not UTF-8, because the name of its source is another one.
    std::fs::remove_file(&files[1]).unwrap();
    let gone = fix_all();
    let first = std::fs::read_to_string(&files[0]).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    let name = &sources[1].name;
    assert_eq!(
        changed,
        format!("{name}: it has changed since the check, so --fix has written nothing")
    );
    assert_eq!(left, [table("t"), table("v")]);
    assert!(gone.starts_with(&format!("{name}: ")), "{gone}");
    assert_eq!(first, table("t"));
}
