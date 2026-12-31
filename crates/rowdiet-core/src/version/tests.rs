use super::*;

fn version(path: &str) -> Option<String> {
    Version::of_path(path).map(|version| version.to_string())
}

fn assert_order(names: &[&str]) {
    for pair in names.windows(2) {
        let [first, second] = [pair[0], pair[1]].map(|name| Version::of_path(name).unwrap());
        assert!(first < second, "{first} should come before {second}");
    }
}

#[test]
fn a_version_prints_as_the_name_has_it() {
    for (path, expected) in [
        ("db/migration/V0133__create_x.sql", "0133"),
        ("V1_2__x.sql", "1_2"),
        ("V1.2.3__x.sql", "1.2.3"),
        ("db\\migration\\V7__x.sql", "7"),
        ("U7__undo.sql", "7"),
        ("b7__baseline.sql", "7"),
        ("20240101120000_init/migration.sql", "20240101120000"),
        (
            "migrations/2024-01-01-000000-0000_init/up.sql",
            "2024-01-01-000000-0000",
        ),
        ("v2/V9__x.sql", "9"),
        ("001 create x.sql", "001"),
        ("7.sql", "7"),
        ("133", "133"),
    ] {
        assert_eq!(version(path).as_deref(), Some(expected), "{path}");
        assert_eq!(expected.parse::<Version>().ok(), Version::of_path(path), "{path}");
        assert_eq!(path.parse::<Version>().ok(), Version::of_path(path), "{path}");
    }
}

#[test]
fn a_timestamp_may_have_a_letter_in_front_of_the_time() {
    for (path, expected) in [
        ("2024.01.05T10.00.00.users.sql", "2024.01.05T10.00.00"),
        ("2024-01-05T10-00-00_users.sql", "2024-01-05T10-00-00"),
        ("2024-01-05T10:00:00.000Z_users.sql", "2024-01-05T10:00:00.000Z"),
        ("V20240105T100000Z__users.sql", "20240105T100000Z"),
        ("20240105t1000.sql", "20240105t1000"),
        ("20240105Tables.sql", "20240105"),
        ("2024-01-05Table.sql", "2024-01"),
        ("12T5_x.sql", "12"),
        ("1_2T5_x.sql", "1"),
    ] {
        assert_eq!(version(path).as_deref(), Some(expected), "{path}");
        assert_eq!(expected.parse::<Version>().ok(), Version::of_path(path), "{path}");
    }
    assert_order(&[
        "2024.01.05T10.00.00.users.sql",
        "2024.01.05T10.00.01.a.sql",
        "2024.01.20T09.00.00.orders.sql",
    ]);
    assert_order(&["20240105T100000Z_a.sql", "20240105T100001Z_a.sql", "20240106_a.sql"]);
}

#[test]
fn digits_in_a_word_are_no_version() {
    for (path, expected) in [
        ("0012_2fa_codes.sql", Some("0012")),
        ("V1_5_3ds.sql", Some("1_5")),
        ("00background_updates.sql", Some("00")),
        ("b2b_orders.sql", None),
        ("u2f/devices.sql", None),
    ] {
        assert_eq!(version(path).as_deref(), expected, "{path}");
    }
}

#[test]
fn paths_without_a_version() {
    for path in [
        "R__views.sql",
        "Vx.sql",
        "db/schema.sql",
        "20240101_init/sql/tables.sql",
        "V99999999999999999999__x.sql",
        "<stdin>",
        "",
    ] {
        assert_eq!(version(path), None, "{path}");
    }
    let error = "main".parse::<Version>().unwrap_err();
    assert_eq!(
        error.to_string(),
        "\"main\" is no migration version such as 133 or V133__x.sql"
    );
}

#[test]
fn versions_compare_as_numbers() {
    assert_order(&["V1__a.sql", "V2__b.sql", "V10__c.sql"]);
    assert_order(&["V1__a.sql", "V1_2__b.sql", "V1_10__c.sql", "V2__d.sql"]);
    assert_order(&["1718984460", "1718984460_1", "1718984461"]);
    assert_order(&["v1.2/a.sql", "v1.10/a.sql"]);
    assert_eq!(Version::of_path("V01__a.sql"), Version::of_path("1"));
    assert_eq!(Version::of_path("V2.0__a.sql"), Version::of_path("2"));
    assert_ne!(Version::of_path("1"), Version::of_path("2"));
    assert_order(&["0", "0.0.1", "2.0", "2.0.1", "2.1.0", "2.10"]);
}

#[test]
fn dates_compare_as_dates_in_every_form() {
    assert_order(&[
        "00000000000000_setup",
        "1500000000",
        "20170820180453",
        "2018-03-17-045712",
        "2018-03-17-045712-0001",
        "2018-03-18_x",
        "20190101",
        "20251014000000",
        "20251015211003000",
        "20251015211003001",
        "2025-10-15-211004-0000",
        "20251015211005",
        "2025101521100600099",
    ]);
    // These are no dates, but releases by year or running numbers.
    assert_order(&["2024.10.9", "2024.10.10", "2024.11.1"]);
    assert_order(&["2024_01_99", "2024_01_100"]);
    assert_order(&["2000000-1-11", "2000000-11-1"]);
    assert_order(&["1.9.30.40", "1.9.30.400000", "1.10.3.40", "1.10.3.400000"]);
    assert_order(&["2024", "2025", "20190101"]);
}

#[test]
fn only_times_mean_the_same_everywhere() {
    for (text, time) in [
        ("0", false),
        ("999999999", false),
        ("1.19", false),
        ("1000000000", true),
        ("2024-01-31", true),
    ] {
        assert_eq!(text.parse::<Version>().unwrap().is_time(), time, "{text}");
    }
}
