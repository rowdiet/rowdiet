use super::*;

fn sources(names: &[&str]) -> Vec<SqlSource> {
    names.iter().map(|name| SqlSource::new(*name, "")).collect()
}

fn order(names: &[&str]) -> Vec<String> {
    let sources = sources(names);
    let series = Series::of(&sources);
    series.migrations.iter().map(|m| m.source.name.clone()).collect()
}

fn start_after(names: &[&str], after: &str) -> Result<(), String> {
    let start = Series::of(&sources(names)).can_start_after(&after.parse().unwrap());
    start.map_err(|error| error.to_string())
}

#[test]
fn versions_decide_across_folders() {
    let names = [
        "b/V10__d.sql",
        "b/V9__c.sql",
        "a/V11__e.sql",
        "a/V2__b.sql",
        "V1__a.sql",
    ];
    let expected = [
        "V1__a.sql",
        "a/V2__b.sql",
        "b/V9__c.sql",
        "b/V10__d.sql",
        "a/V11__e.sql",
    ];
    assert_eq!(order(&names), expected);
    let releases = ["v1.10/x.sql", "v1.2/a.sql", "v1.2/b.sql"];
    assert_eq!(order(&releases), ["v1.2/a.sql", "v1.2/b.sql", "v1.10/x.sql"]);
}

#[test]
fn files_without_a_version_keep_their_order_at_the_end() {
    let names = ["types.sql", "tables.sql", "2.sql", "R__x.sql", "1.sql"];
    assert_eq!(order(&names), ["1.sql", "2.sql", "types.sql", "tables.sql", "R__x.sql"]);
}

#[test]
fn folders_with_the_same_number_count_on_their_own() {
    let names = ["b/V2.sql", "b/V1.sql", "b/R__x.sql", "a/V3.sql", "a/V2.sql"];
    let expected = ["a/V2.sql", "a/V3.sql", "b/V1.sql", "b/V2.sql", "b/R__x.sql"];
    assert_eq!(order(&names), expected);
    let error = "b/V2.sql and a/V2.sql have the same version. \
                 Check their folders one at a time, each with its own `after`";
    assert_eq!(start_after(&names, "2"), Err(error.to_string()));
    assert!(!Series::of(&sources(&names)).has_one_sequence());
    let folders_per_version = ["x/v1.1/a.sql", "y/v1.0/a.sql", "y/v1.1/a.sql"];
    assert!(
        start_after(&folders_per_version, "1.0")
            .unwrap_err()
            .starts_with("x/v1.1/a.sql and y/v1.1/a.sql")
    );
}

#[test]
fn one_folder_may_repeat_a_version_and_dates_count_everywhere() {
    for names in [
        ["a/V1__x.sql", "a/V1__y.sql"],
        ["a/1/up.sql", "a/1/views.sql"],
        ["a/20240101_x.sql", "b/20240101_y.sql"],
        ["a/1718984460_x.sql", "b/1718984460_y.sql"],
    ] {
        assert_eq!(start_after(&names, "1"), Ok(()), "{names:?}");
    }
}

#[test]
fn a_numbered_folder_is_one_migration() {
    let names = ["1_a/up.sql", "1_b/up.sql", "2_c/up.sql"];
    assert_eq!(order(&names), names);
    assert_eq!(start_after(&names, "1"), Ok(()));
}

#[test]
fn a_start_has_to_leave_something_to_come() {
    let names = ["V1__x.sql", "V03__y.sql", "R__z.sql"];
    assert_eq!(start_after(&names, "2"), Ok(()));
    assert_eq!(start_after(&names, "3"), Ok(()));
    assert_eq!(
        start_after(&names, "V4"),
        Err("nothing to check after 4, the newest migration is 03".to_string())
    );
    assert_eq!(
        start_after(&["R__z.sql"], "4"),
        Err("nothing to check after 4, no migration has a version in its name".to_string())
    );
}

#[test]
fn files_that_undo_a_migration_are_left_out() {
    for (migration, undo) in [
        ("1_a.up.sql", "1_a.down.sql"),
        ("1_a/up.sql", "1_a/down.sql"),
        ("1_a/migration.sql", "1_a/down.sql"),
        ("1-a-up.sql", "1-a-down.sql"),
        ("1.do.a.sql", "1.undo.a.sql"),
        ("1.a.sql", "1.a.rollback.sql"),
        ("1_a.sql", "1_a_rollback.sql"),
        ("1_a.sql", "1_ROLLBACK.sql"),
        ("1-upgrade.sql", "1-downgrade.sql"),
        ("1_a.sql", "1_a.reverse.sql"),
        ("1_a.sql", "rollback_1_a.sql"),
        ("V1__a.sql", "rollback_V1__a.sql"),
        ("1_a.sql", "1_rollback_a.sql"),
        ("1_create_a.sql", "1_rollback_a.sql"),
        ("1_a_and_b.sql", "1_ROLLBACK_b.sql"),
        ("1-up-a.sql", "1-DOWN-a.sql"),
        ("1.do_a.sql", "1.undo_a.sql"),
        ("1_create_a.sql", "1_revert_a.sql"),
        ("20240131T120000Z_a.sql", "20240131T120000Z__revert_a.sql"),
        ("1_a/a.sql", "1_a/rollback_a.sql"),
        ("V1__a.sql", "V1__a__undo.sql"),
        ("V1__a.sql", "U1__b.sql"),
        ("db/1_a.sql", "db/down/1_a.sql"),
        ("db/up/1_a.sql", "db/down/1_a.sql"),
        ("db/migrations/1_a.sql", "db/rollbacks/drop_a.sql"),
        ("db\\migrations\\1_a.sql", "db\\Revert\\drop_a.sql"),
        ("db/migrations/2024/1_a.sql", "db/rollback/2024/1_a.sql"),
        ("rollback/service/1_a.sql", "rollback/service/undo/1/drop_a.sql"),
        ("db/1_a.sql", "db/_rollback/1_a.down.sql"),
        ("up.sql", "down.sql"),
        ("add_a/deploy.sql", "add_a/revert.sql"),
        ("deploy/a.sql", "revert/a.sql"),
        ("deploy/app/a.sql", "revert/app/a.sql"),
        ("1_scale_down.up.sql", "1_scale_down.down.sql"),
        ("1_add_rollback.sql", "down/1_add_rollback.sql"),
        ("1_revert_a.up.sql", "1_restore_a.down.sql"),
    ] {
        assert_eq!(order(&[undo, migration]), [migration], "{undo}");
        assert_eq!(order(&[undo]), [undo], "alone");
    }
}

#[test]
fn a_u_undoes_only_next_to_a_v_with_the_same_version() {
    assert_eq!(
        order(&["U1__a.sql", "U3__c.sql", "V1__a.sql", "V2__b.sql"]),
        ["V1__a.sql", "V2__b.sql", "U3__c.sql"]
    );
    assert_eq!(order(&["u2__b.sql", "db/v2__b.sql"]), ["db/v2__b.sql"]);
    assert_eq!(order(&["U1__a.sql", "V1_x.sql"]), ["U1__a.sql", "V1_x.sql"]);
}

#[test]
fn migrations_with_such_a_word_in_their_name_stay() {
    let names = [
        "1_scale_up.sql",
        "2_scale_down.sql",
        "3_down_payment.sql",
        "7_revert_a.sql",
        "57_undo.sql",
        "99_rollback.sql",
        "V99__rollback.sql",
        "rollback.sql",
        "sqitch/deploy/rollback.sql",
        "8_accounts.sql",
        "8_down_payment.sql",
        "20260131_add_charge.sql",
        "20260131_revert_theme.sql",
        "20260131_reverse_charge.sql",
        "20260131_reverts.sql",
        "20260131_add_rollback/migration.sql",
        "20260131_add_refund/migration.sql",
        "1.4/down_payment.sql",
        "1.4/payment.sql",
        "1.4/undo_log.sql",
        "4_countdown.sql",
        "4_x.sql",
        "u5_plan.sql",
        "a/6_x.sql",
        "b/6_calm_down.sql",
        "down_payment.sql",
        "payment.sql",
        "users.sql",
    ];
    let mut kept = order(&names);
    kept.sort_unstable();
    let mut all = names.map(String::from);
    all.sort_unstable();
    assert_eq!(kept, all);
}
