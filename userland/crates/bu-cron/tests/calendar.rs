use bu_cron::parse;
#[test]
fn clock_changes() {
    let j = parse(b"CRON_TZ=UTC\n30 1 * * * fixed\n30 * * * * hourly\n").unwrap();
    assert!(j[0].scheduled(&[3600, 7200]).unwrap());
    assert!(!j[0].scheduled(&[7100, 3600, 5400]).unwrap());
    assert!(j[1].scheduled(&[7100, 3600, 5400]).unwrap());
    assert!(j[0].scheduled(&[91800, 5400]).unwrap());
}
#[test]
fn calendar_and_environment() {
    let jobs=parse(b"CRON_TZ=UTC\nMAILTO=\"\"\n@reboot echo \xff\n0 0 13 jan tue-thu/2 cat%a%b\\%c\nMAILTO=b\n@daily next\n").unwrap();
    assert!(jobs[0].reboot());
    assert_eq!(jobs[0].command, b"echo \xff");
    assert_eq!(jobs[1].input, b"a\nb%c\n");
    assert_eq!(jobs[1].env.get(b"MAILTO".as_slice()).unwrap(), b"");
    assert!(jobs[1].due(0).unwrap()); // Thursday
    assert!(jobs[1].due(12 * 86400).unwrap()); // 13th
    assert!(!jobs[1].due(86400).unwrap());
    assert_eq!(jobs[2].next_after(1, 1440).unwrap(), Some(86400));
}
#[test]
fn reject_invalid() {
    for row in [
        "*/0 * * * * bad\n",
        "0 1 0 * * bad\n",
        "@daily no-newline",
        "@unknown job\n",
        "1 2 3 4 5\n",
    ] {
        assert!(parse(row.as_bytes()).is_err());
    }
}
