use super::*;

fn options(args: &[&str], root: bool) -> Result<Options, String> {
    let args: Vec<OsString> = args.iter().chain(&["::1"]).map(OsString::from).collect();
    match options::parse(&args, root) {
        Ok(Parsed::Run(o)) => Ok(*o),
        Ok(_) => panic!("help or version"),
        Err(stop) => Err(format!("{}: {}", stop.status, stop.reason.display())),
    }
}

/// What the schedule asks for this long after the last of the requests.
fn after(args: &[&str], sent: u64, received: u64, errors: u64, rtt: u64, wait: u64) -> String {
    let o = options(args, true).unwrap();
    let last = Instant::now();
    let mut progress = Progress { sent, received, errors, answered: received, last: Some(last), ..Progress::default() };
    if received > 0 {
        progress.times.add(rtt * 1000);
    }
    match Schedule::new(&o, true).next(&progress, last + Duration::from_millis(wait)) {
        Next::Send => "send".into(),
        Next::Finish => "finish".into(),
        Next::Wait(None) => "wait".into(),
        Next::Wait(Some(at)) => format!("wait {}", (at - last).as_millis()),
    }
}

#[test]
fn the_wait_after_the_last_request_depends_on_the_replies() {
    // Observed: without a reply -W counts, and with one twice the round trip
    // or the interval, whichever is longer.
    assert_eq!(after(&["-c2", "-W3"], 2, 0, 0, 0, 0), "wait 3000");
    assert_eq!(after(&["-c2", "-W3"], 2, 0, 0, 0, 3000), "finish");
    assert_eq!(after(&["-c2", "-W0"], 2, 0, 0, 0, 99_000), "wait");
    assert_eq!(after(&["-c2", "-W3", "-i.4"], 2, 1, 0, 1, 0), "wait 400");
    assert_eq!(after(&["-c2", "-W3", "-i.4"], 2, 1, 0, 300, 0), "wait 600");
}

#[test]
fn a_run_ends_at_its_count_or_with_a_deadline_at_the_first_error() {
    assert_eq!(after(&["-c2"], 2, 1, 1, 1, 0), "finish");
    assert_eq!(after(&["-c2"], 1, 0, 1, 1, 0), "wait 1000");
    assert_eq!(after(&["-c2", "-w9"], 2, 1, 0, 1, 1000), "send");
    assert_eq!(after(&["-c2", "-w9"], 1, 0, 1, 1, 0), "finish");
    assert_eq!(after(&[], 9, 0, 9, 1, 0), "wait 1000");
}

#[test]
fn floods_and_adaptive_runs_wait_for_the_reply() {
    assert_eq!(after(&["-f"], 1, 1, 0, 1, 0), "send");
    assert_eq!(after(&["-f"], 2, 1, 0, 1, 0), "wait 10");
    assert_eq!(after(&["-A"], 2, 1, 0, 1, 10), "wait 1000");
    assert_eq!(after(&["-l3"], 2, 0, 0, 0, 0), "send");
    assert_eq!(after(&["-l3"], 3, 0, 0, 0, 0), "wait 1000");
}

#[test]
fn figures_have_the_precision_of_the_reference() {
    let shown = [(943, "0.943"), (1624, "1.62"), (15_978, "16.0"), (150_052, "150"), (1_035_986, "1036")];
    for (micros, text) in shown {
        assert_eq!(reply_time(micros, false), text);
    }
    assert_eq!(reply_time(1_200_804, true), "1200.804");
    for (sent, received, text) in [(1, 1, "0"), (3, 2, "33.3333"), (2, 1, "50"), (0, 0, "0"), (4, 0, "100")] {
        assert_eq!(loss(sent, received), text);
    }
    let mut times = Times::default();
    [23, 62, 52].into_iter().for_each(|time| times.add(time));
    assert_eq!(times.summary(), "0.023/0.045/0.062/0.016");
    let mut times = Times::default();
    [31, 37, 107].into_iter().for_each(|time| times.add(time));
    assert_eq!(times.status(), "0.031/0.058/0.041/0.107");
}

#[test]
fn bad_operands_get_the_message_and_status_of_the_reference() {
    for (args, reason) in [
        (["-c", "1x"], "1: invalid argument: '1x'"),
        (["-c", "0"], "1: invalid argument: '0': out of range: 1 <= value <= 9223372036854775807"),
        (["-c", "99999999999999999999"], "1: invalid argument: '99999999999999999999': Numerical result out of range"),
        (["-s", "65528"], "1: invalid -s value: '65528': out of range: 0 <= value <= 65527"),
        (["-i", "-1"], "2: bad timing interval: -1"),
        (["-W", "2147484"], "2: bad linger time: 2147484"),
        (["-Q", "0x100"], "2: the decimal value of TOS bits must be in range 0-255: 256"),
        (["-p", "zz"], "2: patterns must be specified as hex digits: zz"),
        (["-M", "bad"], "2: invalid -M argument: bad"),
        (["-l", "4"], "2: cannot set preload to value greater than 3: 4"),
    ] {
        assert_eq!(options(&args, false).err().as_deref(), Some(reason));
    }
    let o = options(&["-i", "1x", "-p", "fff", "-c", " 010"], false).unwrap();
    assert_eq!((o.interval, o.count), (Some(Duration::from_secs(1)), Some(10)));
    assert_eq!(o.pattern.as_deref(), Some(&[0xff, 0x0f][..]));
    assert_eq!(o.warnings[0], "option argument contains garbage: x");
}

/// ping6(1) gives these outcomes for the values of -i and -W.
#[test]
fn text_after_the_seconds_is_a_warning_and_other_bad_seconds_are_errors() {
    let warned = |text: &str| Some(format!("option argument contains garbage: {text}"));
    for (value, time, warning) in [
        ("0.5", Duration::from_millis(500), None),
        ("1x", Duration::from_secs(1), warned("x")),
        ("invalid", Duration::ZERO, warned("invalid")),
    ] {
        let o = options(&["-W", value, "-i", value], false).unwrap();
        // No time at all leaves the wait for a reply without a limit.
        assert_eq!((o.linger, o.interval), (Some(time).filter(|time| !time.is_zero()), Some(time)), "{value}");
        assert_eq!(o.warnings.first(), warning.as_ref(), "{value}");
    }
    for value in ["", "-1", "-1x", "nan", "info", "2147483.648"] {
        assert_eq!(options(&["-W", value], false).err(), Some(format!("2: bad linger time: {value}")));
        assert_eq!(options(&["-i", value], false).err(), Some(format!("2: bad timing interval: {value}")));
    }
}

#[test]
fn a_host_needs_an_ipv6_address() {
    let reason = |host: &str| resolve(OsStr::new(host)).err().map(|stop| stop.reason.into_string().unwrap());
    assert_eq!(reason("::1"), None);
    assert_eq!(reason("::1%1"), None);
    for host in ["127.0.0.1", "127.1"] {
        assert_eq!(reason(host), Some(format!("{host}: Address family for hostname not supported")));
    }
    // An interface's name is a scope for a link-local address only.
    for host in ["", "::z", "::1%lo", "::1%nosuch"] {
        assert_eq!(reason(host), Some(format!("{host}: Name or service not known")));
    }
}

#[test]
fn ping_takes_the_ipv6_form_only_when_asked() {
    let selected = |args: &[&str]| selected(&args.iter().map(OsString::from).collect::<Vec<_>>());
    assert!(selected(&["-c1", "-6", "::1"]) && selected(&["-qn6", "::1"]) && selected(&["-4", "-6", "::1"]));
    assert!(!selected(&["-s", "-6", "::1"]) && !selected(&["-c1", "--", "-6"]));
}

/// The whole command against this host's own loopback, where it has IPv6.
#[test]
fn loopback_answers_and_a_changed_payload_is_noticed() {
    let mut o = options(&["-c2", "-i.01", "-p", "a5", "-n"], false).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    if std::net::UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).is_err() || Socket::open(false).is_err() {
        eprintln!("no IPv6 echo socket here");
        return;
    }
    start("ping6", &o, false, &mut out, &mut err).ok().expect("a run");
    let text = String::from_utf8(out).unwrap();
    assert!(text.starts_with("PATTERN: 0xa5\nPING ::1 (::1) 56 data bytes\n64 bytes from ::1: icmp_seq=1 ttl="), "{text}");
    assert!(text.contains("\n2 packets transmitted, 2 received, 0% packet loss, time "), "{text}");
    assert_eq!(err, b"");

    // The same request with another pattern in the reply.
    o.pattern = None;
    let socket = Socket::open(false).ok().unwrap();
    let mut out = Vec::new();
    let sent = Sent::now();
    let mut run = Run {
        name: "ping6",
        o: &o,
        socket,
        target: resolve(OsStr::new("::1")).ok().unwrap(),
        identifier: 7,
        schedule: Schedule::new(&o, false),
        progress: Progress { sent: 1, ..Progress::default() },
        requests: vec![None, Some(Request { sent, number: 1, answered: false })],
        buffer: [&[REPLY, 0, 0, 0, 0, 7, 0, 1][..], &payload(56, None, sent.wall())].concat(),
        names: None,
        out: &mut out,
        err: &mut err,
    };
    run.buffer[8 + 20] ^= 1;
    let message = Message { from: None, size: 64, hops: Some(64), time: None, trouble: None };
    let from = SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0);
    run.reply(&message, from).unwrap();
    run.reply(&message, from).unwrap();
    assert_eq!((run.progress.received, run.progress.duplicates), (1, 1));
    let text = String::from_utf8(out).unwrap();
    assert!(text.lines().next().unwrap().ends_with(" ms (damaged at data byte 20)"), "{text}");
    assert!(text.lines().nth(1).unwrap().ends_with(" ms (DUP!) (damaged at data byte 20)"), "{text}");
}
