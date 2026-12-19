use bu_syslog::*;
#[test]
fn exact_levels_share_a_destination() {
    let r = rules(b"*.=info;*.=notice /log").unwrap();
    assert!(r[0].matches(14) && r[0].matches(13) && !r[0].matches(12));
}
#[test]
fn priorities_and_exclusions() {
    let rules = rules(b"*.info;mail.none;local3.!=warning /log\xff\n").unwrap();
    let r = &rules[0];
    assert!(!r.matches(priority(b"mail.alert").unwrap()));
    assert!(r.matches(priority(b"LOCAL3.err").unwrap()));
    assert!(!r.matches(priority(b"local3.warn").unwrap()));
    assert!(!r.matches(15));
    assert_eq!(r.action, b"/log\xff");
}
#[test]
fn wire() {
    let wire = Message {
        pri: 13,
        host: b"-",
        stamp: b"-",
        tag: b"job",
        pid: b"42",
        modern: true,
    }
    .encode(b"ok\xff");
    assert_eq!(wire, b"<13>1 - - job 42 - - ok\xff");
    assert_eq!(decode(&wire), (13, &wire[4..]));
    assert_eq!(decode(b"<192>outside"), (13, b"<192>outside".as_slice()));
}
