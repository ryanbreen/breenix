//! What the suite cannot hold: totals that depend on the time now, on a time
//! zone, and on more users than its fixtures have, and the options that
//! differ from the reference's.
use super::*;

const HOUR: i64 = 3600;
/// 2023-12-01 00:00 UTC.
const DAY: i64 = 1_701_388_800;

fn record(kind: i16, seconds: i64, user: &str, line: &str) -> Vec<u8> {
    Record { kind, seconds, user: user.into(), line: line.into(), pid: 100, ..Default::default() }
        .encode(Layout::Wide)
        .unwrap()
}

fn login(seconds: i64, user: &str, line: &str) -> Vec<u8> {
    record(USER, seconds, user, line)
}

fn logout(seconds: i64, line: &str) -> Vec<u8> {
    record(DEAD, seconds, "", line)
}

/// The status, output, and errors of `ac OPTIONS -f FILE`, the file's name
/// shown as `F`.
fn go(name: &str, records: &[Vec<u8>], options: &str, zone: &str, now: i64) -> (u8, String, String) {
    let path = std::env::temp_dir().join(format!("ac-{name}-{}", std::process::id()));
    fs::write(&path, records.concat()).unwrap();
    let mut args: Vec<OsString> = vec!["-f".into(), path.clone().into()];
    args.extend(options.split_whitespace().map(OsString::from));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &Zone::posix(zone).unwrap(), now, &mut out, &mut err);
    fs::remove_file(&path).unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap().replace(path.to_str().unwrap(), "F");
    (status, text(out), text(err))
}

#[test]
fn an_open_session_counts_up_to_now() {
    let records = [login(DAY + 22 * HOUR, "bob", "tty1")];
    let now = DAY + 25 * HOUR;
    assert_eq!(go("open", &records, "", "UTC0", now).1, "\ttotal        3.00\n");
    assert_eq!(
        go("open-days", &records, "-dp", "UTC0", now).1,
        "\tbob                                  2.00\n\
         Dec  1\ttotal        2.00\n\
         \tbob                                  1.00\n\
         Today\ttotal        1.00\n"
    );
}

#[test]
fn a_reboot_keeps_only_the_time_counted_at_midnight() {
    // As ac(1) says, and as the reference counts it.
    let records = [login(DAY + 22 * HOUR, "bob", "tty1"), record(BOOT, DAY + 26 * HOUR, "reboot", "~")];
    let now = DAY + 27 * HOUR;
    assert_eq!(go("reboot", &records, "", "UTC0", now).1, "\ttotal        2.00\n");
    assert_eq!(go("reboot-counted", &records, "--reboots", "UTC0", now).1, "\ttotal        4.00\n");
    // With no records on Dec 2, only the first midnight counts, as observed in
    // the reference: -a counts each one, and only with -d.
    let records = [login(DAY + 22 * HOUR, "bob", "tty1"), record(BOOT, DAY + 50 * HOUR, "reboot", "~")];
    let gap = |options: &str| go("reboot-gap", &records, options, "UTC0", DAY + 51 * HOUR).1;
    assert_eq!(gap(""), "\ttotal        2.00\n");
    assert_eq!(gap("--reboots"), "\ttotal       28.00\n");
    assert_eq!(gap("-da"), "Dec  1\ttotal        2.00\nDec  2\ttotal       24.00\n");
    assert_eq!(gap("-a"), "\ttotal        2.00\n");
}

#[test]
fn days_begin_at_local_midnight_across_a_clock_change() {
    // New York's clocks went back on 2023-11-05, a day of 25 hours.
    let start = 1_699_156_800; // 2023-11-05 04:00 UTC, midnight there
    let records = [login(start, "bob", "tty1"), logout(start + 26 * HOUR, "tty1")];
    let (_, out, _) = go("zone", &records, "-d", "EST5EDT,M3.2.0,M11.1.0", start + 49 * HOUR);
    assert_eq!(out, "Nov  5\ttotal       25.00\nNov  6\ttotal        1.00\n");
}

#[test]
fn users_come_in_the_reference_table_order() {
    // Observed in the reference: five users grow its table, which orders bob
    // after root; four do not.
    let logins = |users: &[&str]| -> Vec<Vec<u8>> {
        let each = |(n, user): (usize, &&str)| {
            let line = format!("pts/{n}");
            [login(DAY + n as i64, user, &line), logout(DAY + HOUR + n as i64, &line)].concat()
        };
        users.iter().enumerate().map(each).collect()
    };
    let order = |name: &str, users: &[&str]| -> Vec<String> {
        let out = go(name, &logins(users), "-p", "UTC0", DAY + 2 * HOUR).1;
        out.lines().map(|l| l.split_whitespace().next().unwrap().to_owned()).collect()
    };
    assert_eq!(order("four", &["root", "bob", "zed", "carol"]), ["carol", "zed", "bob", "root", "total"]);
    assert_eq!(order("five", &["root", "bob", "zed", "carol", "alice"]), ["carol", "zed", "root", "alice", "bob", "total"]);
}

#[test]
fn all_days_without_daily_totals_keeps_every_day() {
    // The reference leaves whole days between records out of this total.
    let records = [login(DAY, "bob", "tty1"), logout(DAY + 72 * HOUR, "tty1")];
    assert_eq!(go("all", &records, "-a", "UTC0", DAY + 72 * HOUR).1, "\ttotal       72.00\n");
    // With -d, the days with no records count with the next one that has some.
    let days = |options: &str| go("apart", &records, options, "UTC0", DAY + 97 * HOUR).1;
    assert_eq!(days("-d"), "Dec  1\ttotal       24.00\nDec  4\ttotal       48.00\n");
    assert_eq!(days("-da"), "Dec  1\ttotal       24.00\nDec  2\ttotal       24.00\nDec  3\ttotal       24.00\n");
}

#[test]
fn negative_time_stops_the_run() {
    let records = [login(DAY + 30, "bob", "tty1"), logout(DAY, "tty1")];
    let (status, out, err) = go("negative", &records, "", "UTC0", DAY + HOUR);
    assert_eq!(status, 1);
    assert_eq!(out, "F:2: problem: update user bob (for logout) with -30 seconds?!\n");
    assert_eq!(err, "ac: Possible overflow of time_t!  Can't continue.\n");
}

#[test]
fn a_jump_past_the_day_counts_to_the_end_of_the_day_in_hand() {
    // Observed in the reference: a clock change with no first record moves
    // the time and not the day.
    let records = [
        login(DAY + 23 * HOUR, "bob", "tty1"),
        record(NEW_TIME, DAY + 48 * HOUR, "", "{"),
        login(DAY + 800 * 24 * HOUR, "zed", "tty1"),
        logout(DAY + 800 * 24 * HOUR, "tty1"),
    ];
    let (_, out, _) = go("jump", &records, "--timewarps", "UTC0", DAY + 800 * 24 * HOUR);
    assert_eq!(out, "\ttotal        1.00\n");
}

#[test]
fn help_version_and_a_missing_file() {
    assert!(go("help", &[], "--help", "UTC0", DAY).1.starts_with("Usage: ac"));
    assert_eq!(go("version", &[], "-V", "UTC0", DAY).1, concat!("ac (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"));
    let (status, _, err) = go("bad", &[], "--bogus", "UTC0", DAY);
    assert_eq!((status, err.as_str()), (1, "ac: unrecognized option '--bogus'\nTry 'ac --help' for more information.\n"));
}
