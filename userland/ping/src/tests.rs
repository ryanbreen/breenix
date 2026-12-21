use super::*;

#[test]
fn send_cadence_and_last_wait_are_independent() {
    let args = ["-4q", "-c2", "-i", "1.25", "-W3", "-s0", "target"].map(OsString::from);
    let o = Options::parse(&args).unwrap();
    assert_eq!(o.size, 0);
    assert!(o.quiet);
    let now = Instant::now();
    assert_eq!(o.deadline(now, 1) - now, Duration::from_millis(1250));
    assert_eq!(o.deadline(now, 2) - now, Duration::from_secs(3));
}

#[test]
fn late_duplicate_cannot_count_twice_or_replace_a_newer_send() {
    let mut pending = Pending::default();
    pending.insert(4, 17);
    pending.insert(5, 21);
    assert_eq!(pending.take(4), Some(17));
    assert_eq!(pending.take(4), None);
    pending.insert(5 + WINDOW as u16, 33);
    assert_eq!(pending.take(5), None);
    assert_eq!(pending.take(5 + WINDOW as u16), Some(33));
}

#[test]
fn usage_option_is_not_help() {
    assert!(help(&["--help".into()]));
    assert!(help(&["-?".into()]));
    assert!(!help(&["--usage".into()]));
}
