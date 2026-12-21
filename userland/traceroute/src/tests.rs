use super::*;

#[test]
fn only_matching_port_unreachable_completes_udp() {
    assert_eq!(report(Some((3, 3)), false, true), Hop::Reached);
    assert_ne!(report(Some((3, 3)), true, true), Hop::Reached);
    assert_ne!(report(Some((3, 3)), false, false), Hop::Reached);
    assert_eq!(report(Some((11, 0)), false, false), Hop::Next(""));
    assert_eq!(report(Some((3, 1)), false, false), Hop::Stop("!H"));
    assert_eq!(report(Some((3, 2)), false, true), Hop::Stop("!P"));
    assert_eq!(report(Some((3, 7)), false, false), Hop::Stop("!H"));
    assert_eq!(report(Some((3, 8)), false, false), Hop::Stop("!U"));
    assert_eq!(report(Some((11, 1)), false, false), Hop::Next("!T"));
}

#[test]
fn numeric_icmp_with_nondefault_bounds() {
    let args = ["-nI", "--tries=2", "-m4", "-w", "1", "target"].map(OsString::from);
    let o = Options::parse(&args).unwrap();
    assert!(o.icmp);
    assert_eq!((o.tries, o.max, o.wait), (2, 4, Duration::from_secs(1)));
}

#[test]
fn time_exceeded_then_silence_stops_at_max_hop() {
    let args = ["-m2", "-q1", "-w1", "target"].map(OsString::from);
    let options = Options::parse(&args).unwrap();
    let mut calls = Vec::new();
    let mut output = Vec::new();
    let start = Instant::now();
    let status = trace(
        options,
        Ipv4Addr::LOCALHOST,
        &mut output,
        |_, seq, ttl, deadline| {
            calls.push((ttl, deadline));
            Ok((ttl == 1).then_some((
                Answer {
                    from: Ipv4Addr::UNSPECIFIED,
                    seq,
                    ttl: None,
                    time: None,
                    error: Some((11, 0)),
                },
                Duration::ZERO,
            )))
        },
    )
    .unwrap();
    let end = Instant::now();
    assert_eq!(status, ExitCode::FAILURE);
    assert_eq!(calls.iter().map(|c| c.0).collect::<Vec<_>>(), [1, 2]);
    for (_, deadline) in calls {
        let sent = deadline - Duration::from_secs(1);
        assert!((start..=end).contains(&sent));
    }
    let output = String::from_utf8(output).unwrap();
    assert_eq!(output.lines().last().unwrap().trim(), "2   *");
}

#[test]
fn usage_option_is_not_help() {
    assert!(help(&["--help".into()]));
    assert!(help(&["-?".into()]));
    assert!(!help(&["--usage".into()]));
}
