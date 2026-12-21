use super::*;
#[test]
fn clock_and_load() {
    let p = Proc::new(concat!(env!("CARGO_MANIFEST_DIR"), "/fixture"));
    assert_eq!(
        report(Some(&p), "pretty", 90061, &Zone::utc(), 0).unwrap(),
        "up 1 day, 1 hour, 1 minute"
    );
    assert_eq!(
        report(Some(&p), "since", 90061, &Zone::utc(), 0).unwrap(),
        "1970-01-01 00:00:00"
    );
    assert_eq!(
        report(Some(&p), "", 90061, &Zone::utc(), 0).unwrap(),
        " 01:01:01 up 1 day,  1:01,  0 users,  load average: 0.15, 1.24, 2.00"
    );
}

#[test]
fn users_are_utmp_login_sessions() {
    let record = |kind, user: &[u8]| bu_utmp::Record {
        kind,
        user: user.to_vec(),
        ..Default::default()
    };
    let records = [
        record(bu_utmp::USER, b"alice"),
        record(bu_utmp::DEAD, b"bob"),
        record(bu_utmp::LOGIN, b"LOGIN"),
        record(bu_utmp::BOOT, b"reboot"),
    ];
    let p = Proc::new(concat!(env!("CARGO_MANIFEST_DIR"), "/fixture"));
    let line = |records: &[bu_utmp::Record]| report(Some(&p), "", 90061, &Zone::utc(), users(records)).unwrap();
    assert_eq!(
        line(&records),
        " 01:01:01 up 1 day,  1:01,  1 user,  load average: 0.15, 1.24, 2.00"
    );
    let two = [record(bu_utmp::USER, b"alice"), record(bu_utmp::USER, b"carol")];
    assert!(line(&two).contains(",  2 users,  "));
}
