use super::*;

const OURS: [u8; 6] = [2, 0, 0, 0, 0, 0x0a];
const THEIRS: [u8; 6] = [2, 0, 0, 0, 0, 0x0b];
const SOURCE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 10);
const NEIGHBOUR: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 11);
/// Another address of ours, whose traffic a source rule routes through wb.
const SECOND: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 12);
const LATENCY: Duration = Duration::from_micros(521);

/// A simulated link with one neighbour, on a clock that advances only as
/// arping waits. The neighbour answers each request for its address
/// 0.521 ms later, as the reference's capture across a veth pair showed.
struct Fake {
    now: Duration,
    privileged: bool,
    devices: Vec<Device>,
    answers: bool,
    pending: Vec<Frame>,
    sent: Vec<(Vec<u8>, Vec<u8>)>,
    interrupt_at: Option<Duration>,
    claimed: Vec<Ipv4Addr>,
    /// Whether the kernel answers route lookups; Breenix has no rtnetlink.
    rtnetlink: bool,
    /// Each route lookup's target and source.
    lookups: Vec<(Ipv4Addr, Option<Ipv4Addr>)>,
    /// How long after the time asked for a wait with nothing to receive
    /// ends, as poll(2) may overrun its timeout.
    late: Duration,
}

fn device(name: &str, flags: u16) -> Device {
    Device { name: name.as_bytes().to_vec(), index: 3, flags, hatype: 1, address: OURS.to_vec() }
}

fn fake() -> Fake {
    Fake {
        now: Duration::ZERO,
        privileged: true,
        devices: vec![
            device("wa", IFF_UP),
            device("wb", IFF_UP),
            Device { name: b"lo".to_vec(), index: 1, flags: IFF_UP | IFF_LOOPBACK, hatype: 772, address: vec![0; 6] },
            device("wd", IFF_UP | IFF_NOARP),
            device("wx", IFF_NOARP),
        ],
        answers: true,
        pending: Vec::new(),
        sent: Vec::new(),
        interrupt_at: None,
        claimed: Vec::new(),
        rtnetlink: true,
        lookups: Vec::new(),
        late: Duration::ZERO,
    }
}

impl Network for Fake {
    fn open(&mut self) -> io::Result<()> {
        if self.privileged {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(1))
        }
    }
    fn resolve(&mut self, _: &OsStr) -> Result<Ipv4Addr, String> {
        Err("Temporary failure in name resolution".into())
    }
    fn device(&mut self, name: &[u8]) -> io::Result<Device> {
        self.devices.iter().find(|d| d.name == name).cloned().ok_or_else(|| io::Error::from_raw_os_error(19))
    }
    fn source(&mut self, to: Ipv4Addr) -> io::Result<Ipv4Addr> {
        Ok(if to == Ipv4Addr::LOCALHOST { to } else { SOURCE })
    }
    fn link(&mut self, to: Ipv4Addr, source: Option<Ipv4Addr>) -> io::Result<(Vec<u8>, Option<Ipv4Addr>)> {
        self.lookups.push((to, source));
        if !self.rtnetlink {
            return Err(io::ErrorKind::Unsupported.into());
        }
        // The kernel names the source it prefers when it was given none.
        let name = match source {
            _ if to == Ipv4Addr::LOCALHOST => "lo",
            Some(SECOND) => "wb",
            _ => "wa",
        };
        let preferred = if to == Ipv4Addr::LOCALHOST { to } else { SOURCE };
        Ok((name.into(), source.is_none().then_some(preferred)))
    }
    fn claim(&mut self, source: Ipv4Addr) -> io::Result<()> {
        self.claimed.push(source);
        if source == SOURCE || source == SECOND {
            Ok(())
        } else {
            // EADDRNOTAVAIL, which the hosts number differently.
            Err(io::Error::from_raw_os_error(if cfg!(target_os = "macos") { 49 } else { 99 }))
        }
    }
    fn bind(&mut self, _: &Device) -> io::Result<()> {
        Ok(())
    }
    fn send(&mut self, payload: &[u8], to: &LinkAddress) -> io::Result<()> {
        self.sent.push((payload.to_vec(), to.address.clone()));
        let target = Ipv4Addr::new(payload[24], payload[25], payload[26], payload[27]);
        let operation = u16::from_be_bytes([payload[6], payload[7]]);
        if self.answers && target == NEIGHBOUR && operation == REQUEST {
            // The reply goes to the sender's addresses.
            let mut reply = payload[..8].to_vec();
            reply[7] = REPLY as u8;
            reply.extend_from_slice(&THEIRS);
            reply.extend_from_slice(&NEIGHBOUR.octets());
            reply.extend_from_slice(&payload[8..18]);
            let from = LinkAddress { ifindex: 3, protocol: ETH_P_ARP, hatype: 1, pkttype: 0, address: THEIRS.to_vec() };
            self.pending.push(Frame { payload: reply, from, at: self.now + LATENCY });
        }
        // The kernel also hands a packet socket its own outgoing frames.
        let echo = LinkAddress { ifindex: 3, protocol: ETH_P_ARP, hatype: 1, pkttype: PACKET_OUTGOING, address: OURS.to_vec() };
        self.pending.insert(0, Frame { payload: payload.to_vec(), from: echo, at: self.now });
        Ok(())
    }
    fn receive(&mut self, until: Duration) -> io::Result<Option<Frame>> {
        let until = self.interrupt_at.map_or(until, |at| until.min(at));
        if let Some(i) = self.pending.iter().position(|f| f.at <= until) {
            let frame = self.pending.remove(i);
            self.now = self.now.max(frame.at);
            return Ok(Some(frame));
        }
        if until > self.now {
            self.now = until + self.late;
        }
        Ok(None)
    }
    fn now(&self) -> Duration {
        self.now
    }
    fn interrupted(&self) -> bool {
        self.interrupt_at.is_some_and(|at| self.now >= at)
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

const HEAD: &str = "ARPING 127.0.0.11 from 127.0.0.10 wa\n";
const REPLY_LINE: &str = "Unicast reply from 127.0.0.11 [02:00:00:00:00:0B]  0.521ms\n";

fn replies(n: usize) -> String {
    REPLY_LINE.repeat(n)
}

#[test]
fn a_count_sends_that_many_probes_switching_to_unicast() {
    let mut f = fake();
    let (status, out, err) = call(&mut f, &["-c", "2", "-I", "wa", "127.0.0.11"]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(out, format!("{HEAD}{}Sent 2 probes (1 broadcast(s))\nReceived 2 response(s)\n", replies(2)));
    assert_eq!(f.sent[0].1, [0xff; 6]);
    assert_eq!(f.sent[1].1, THEIRS);
}

#[test]
fn probes_are_arp_requests_from_our_addresses() {
    let mut f = fake();
    call(&mut f, &["-c", "1", "-I", "wa", "127.0.0.11"]);
    let mut expected = vec![0, 1, 8, 0, 6, 4, 0, 1];
    expected.extend_from_slice(&OURS);
    expected.extend_from_slice(&SOURCE.octets());
    expected.extend_from_slice(&[0xff; 6]);
    expected.extend_from_slice(&NEIGHBOUR.octets());
    assert_eq!(f.sent[0].0, expected);
    // -A sends a reply naming our own address twice.
    let mut f = fake();
    call(&mut f, &["-c", "1", "-A", "-I", "wa", "127.0.0.10"]);
    let p = &f.sent[0].0;
    assert_eq!((p[7], &p[14..18], &p[18..24], &p[24..28]), (2, &SOURCE.octets()[..], &OURS[..], &SOURCE.octets()[..]));
}

#[test]
fn broadcast_only_keeps_broadcasting() {
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-c", "3", "-b", "-I", "wa", "127.0.0.11"]);
    assert_eq!(status, 0);
    assert_eq!(out, format!("{HEAD}{}Sent 3 probes (3 broadcast(s))\nReceived 3 response(s)\n", replies(3)));
}

#[test]
fn quiet_prints_nothing() {
    assert_eq!(call(&mut fake(), &["-c", "1", "-q", "-I", "wa", "127.0.0.11"]), (0, String::new(), String::new()));
    assert_eq!(call(&mut fake(), &["-c", "2", "-D", "-q", "-I", "wa", "127.0.0.11"]), (1, String::new(), String::new()));
}

#[test]
fn first_reply_ends_with_f() {
    let summary = "Sent 1 probes (1 broadcast(s))\nReceived 1 response(s)\n";
    assert_eq!(call(&mut fake(), &["-f", "-I", "wa", "127.0.0.11"]).1, format!("{HEAD}{}{summary}", replies(1)));
    assert_eq!(call(&mut fake(), &["-c", "2", "-f", "-I", "wa", "127.0.0.11"]).1, format!("{HEAD}{}{summary}", replies(1)));
}

#[test]
fn a_deadline_counts_replies() {
    let (status, out, _) = call(&mut fake(), &["-c", "2", "-w", "3", "-I", "wa", "127.0.0.11"]);
    assert_eq!((status, out), (0, format!("{HEAD}{}Sent 2 probes (1 broadcast(s))\nReceived 2 response(s)\n", replies(2))));
    // Five replies cannot come in three seconds: the probe sent at the
    // deadline gets no answer before arping stops.
    let (status, out, _) = call(&mut fake(), &["-w", "3", "-c", "5", "-I", "wa", "127.0.0.11"]);
    assert_eq!((status, out), (1, format!("{HEAD}{}Sent 4 probes (1 broadcast(s))\nReceived 3 response(s)\n", replies(3))));
    let silent = "ARPING 127.0.0.99 from 127.0.0.10 wa\nSent 3 probes (3 broadcast(s))\nReceived 0 response(s)\n";
    assert_eq!(call(&mut fake(), &["-w", "2", "-I", "wa", "127.0.0.99"]), (1, silent.into(), String::new()));
}

#[test]
fn a_deadline_cuts_a_long_interval_short() {
    // With a minute between probes, a two-second deadline ends the wait at
    // two seconds, and no probe goes out after it.
    let mut f = fake();
    let silent = "ARPING 127.0.0.99 from 127.0.0.10 wa\nSent 1 probes (1 broadcast(s))\nReceived 0 response(s)\n";
    assert_eq!(call(&mut f, &["-i", "60", "-w", "2", "-I", "wa", "127.0.0.99"]), (1, silent.into(), String::new()));
    assert_eq!((f.sent.len(), f.now), (1, Duration::from_secs(2)));
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-i", "60", "-w", "2", "-c", "3", "-I", "wa", "127.0.0.11"]);
    assert_eq!((status, out), (1, format!("{HEAD}{}Sent 1 probes (1 broadcast(s))\nReceived 1 response(s)\n", replies(1))));
    assert_eq!((f.sent.len(), f.now), (1, Duration::from_secs(2)));
}

#[test]
fn no_probe_goes_out_after_the_deadline_however_late_the_wait_ends() {
    // The probe due at one second is woken for at 2.1 seconds, past the
    // two-second deadline, so it is not sent.
    let mut f = fake();
    f.late = Duration::from_millis(1100);
    let silent = "ARPING 127.0.0.99 from 127.0.0.10 wa\nSent 1 probes (1 broadcast(s))\nReceived 0 response(s)\n";
    assert_eq!(call(&mut f, &["-i", "1", "-w", "2", "-I", "wa", "127.0.0.99"]), (1, silent.into(), String::new()));
    assert_eq!((f.sent.len(), f.now), (1, Duration::from_millis(2100)));
}

#[test]
fn the_link_is_the_output_interface_of_the_resolved_route() {
    let request = route_request(NEIGHBOUR, Some(SOURCE));
    let attr = |kind: u16, data: &[u8]| {
        let mut a = (4 + data.len() as u16).to_ne_bytes().to_vec();
        a.extend(kind.to_ne_bytes());
        a.extend(data);
        a
    };
    let mut expected = 44u32.to_ne_bytes().to_vec();
    expected.extend(26u16.to_ne_bytes());
    expected.extend(1u16.to_ne_bytes());
    expected.extend(1u32.to_ne_bytes());
    expected.extend([0, 0, 0, 0, 2, 32, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    expected.extend(attr(1, &NEIGHBOUR.octets()));
    expected.extend(attr(2, &SOURCE.octets()));
    assert_eq!(request, expected);
    // Without a source, the request has neither its prefix nor its attribute.
    let mut expected = expected[..36].to_vec();
    expected[0..4].copy_from_slice(&36u32.to_ne_bytes());
    expected[18] = 0;
    assert_eq!(route_request(NEIGHBOUR, None), expected);
    // Answers as the kernel writes them: a header, then the body.
    let message = |kind: u16, body: &[u8]| {
        let mut m = (16 + body.len() as u32).to_ne_bytes().to_vec();
        m.extend(kind.to_ne_bytes());
        m.extend([0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        m.extend(body);
        m
    };
    let rtmsg = [2, 32, 0, 0, 255, 2, 254, 2, 0, 0, 0, 0];
    let route = |attrs: &[Vec<u8>]| message(24, &[&rtmsg[..], &attrs.concat()].concat());
    let local = route(&[
        attr(15, &255u32.to_ne_bytes()),
        attr(1, &NEIGHBOUR.octets()),
        attr(4, &1u32.to_ne_bytes()),
        attr(7, &SOURCE.octets()),
    ]);
    assert_eq!(route_answer(&local).unwrap(), (1, Some(SOURCE)));
    let sourced = route(&[attr(4, &1u32.to_ne_bytes()), attr(2, &SOURCE.octets())]);
    assert_eq!(route_answer(&sourced).unwrap(), (1, None));
    // An answer naming no output interface leaves the link unknown.
    let none = route(&[attr(1, &NEIGHBOUR.octets())]);
    assert_eq!(route_answer(&none).unwrap_err().kind(), io::ErrorKind::NetworkUnreachable);
    // An error answer is its errno (ENETUNREACH here).
    let error = message(2, &[&(-101i32).to_ne_bytes()[..], &request[..16]].concat());
    assert_eq!(route_answer(&error).unwrap_err().raw_os_error(), Some(101));
    // A message longer than what arrived, or an attribute running past its
    // message, is refused.
    assert_eq!(route_answer(&local[..40]).unwrap_err().kind(), io::ErrorKind::InvalidData);
    let mut overrun = local.clone();
    overrun[28..30].copy_from_slice(&200u16.to_ne_bytes());
    assert_eq!(route_answer(&overrun).unwrap_err().kind(), io::ErrorKind::InvalidData);
}

/// The host's link is the one the kernel's own route lookup names. A
/// loopback address is routed by the local table, which /proc/net/route
/// does not list, so in a container whose main table has only a subnet and
/// a default route it must still come out as `lo`.
#[cfg(target_os = "linux")]
#[test]
fn the_host_takes_the_link_from_the_resolved_route() {
    let to = Ipv4Addr::LOCALHOST;
    let mut host = Host::new();
    assert_eq!(host.link(to, None).unwrap(), (b"lo".to_vec(), Some(to)));
    assert_eq!(host.link(to, Some(to)).unwrap().0, b"lo");
    assert_eq!(host.source(to).unwrap(), to);
}

#[test]
fn the_long_help_and_version_forms_succeed() {
    assert_eq!(call(&mut fake(), &["--help"]), (0, USAGE.into(), String::new()));
    let (status, out, err) = call(&mut fake(), &["--version"]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert!(out.starts_with("arping (Wonderland) "), "{out}");
    // After --, they are operands.
    assert_eq!(call(&mut fake(), &["--", "--help", "x"]).0, 2);
}

#[test]
fn no_reply_fails() {
    let expected = "ARPING 127.0.0.99 from 127.0.0.10 wa\nSent 1 probes (1 broadcast(s))\nReceived 0 response(s)\n";
    assert_eq!(call(&mut fake(), &["-c", "1", "-I", "wa", "127.0.0.99"]), (1, expected.into(), String::new()));
}

#[test]
fn duplicate_detection_succeeds_on_silence() {
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-c", "2", "-D", "-I", "wa", "127.0.0.11"]);
    let expected = format!("ARPING 127.0.0.11 from 0.0.0.0 wa\n{}Sent 1 probes (1 broadcast(s))\nReceived 1 response(s)\n", replies(1));
    assert_eq!((status, out), (1, expected));
    assert_eq!(f.sent[0].0[14..18], [0, 0, 0, 0]);
    let expected = "ARPING 127.0.0.99 from 0.0.0.0 wa\nSent 1 probes (1 broadcast(s))\nReceived 0 response(s)\n";
    assert_eq!(call(&mut fake(), &["-c", "1", "-D", "-I", "wa", "127.0.0.99"]), (0, expected.into(), String::new()));
}

#[test]
fn unsolicited_modes_expect_no_reply() {
    let expected = "ARPING 127.0.0.10 from 127.0.0.10 wa\nSent 1 probes (1 broadcast(s))\nReceived 0 response(s)\n";
    assert_eq!(call(&mut fake(), &["-c", "1", "-U", "-I", "wa", "127.0.0.10"]), (0, expected.into(), String::new()));
    assert_eq!(call(&mut fake(), &["-c", "1", "-A", "-I", "wa", "127.0.0.10"]), (0, expected.into(), String::new()));
}

#[test]
fn a_source_must_be_ours() {
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-c", "1", "-s", "127.0.0.10", "-I", "wa", "127.0.0.11"]);
    assert_eq!((status, out), (0, format!("{HEAD}{}Sent 1 probes (1 broadcast(s))\nReceived 1 response(s)\n", replies(1))));
    let expected = (2, String::new(), "arping: bind: Cannot assign requested address\n".into());
    assert_eq!(call(&mut fake(), &["-c", "1", "-s", "127.0.0.77", "-I", "wa", "127.0.0.11"]), expected);
}

#[test]
fn the_route_picks_the_device() {
    let (status, out, _) = call(&mut fake(), &["-c", "1", "127.0.0.11"]);
    assert_eq!((status, out), (0, format!("{HEAD}{}Sent 1 probes (1 broadcast(s))\nReceived 1 response(s)\n", replies(1))));
    assert_eq!(call(&mut fake(), &["-c", "1", "127.0.0.1"]), (2, "Interface \"lo\" is not ARPable\n".into(), String::new()));
}

#[test]
fn an_explicit_interface_needs_no_route_lookup() {
    // Breenix has no rtnetlink, and a sandbox can refuse it on Linux.
    for args in [
        &["-c", "3", "-I", "wa", "127.0.0.11"][..],
        &["-c", "1", "-s", "127.0.0.10", "-I", "wa", "127.0.0.11"],
        &["-c", "1", "-D", "-I", "wa", "127.0.0.99"],
        &["-c", "1", "-U", "-I", "wa", "127.0.0.10"],
    ] {
        let mut f = fake();
        f.rtnetlink = false;
        let (status, _, err) = call(&mut f, args);
        assert_eq!((status, err.as_str()), (0, ""), "{args:?}");
        assert!(f.lookups.is_empty() && !f.sent.is_empty(), "{args:?}: {:?}", f.lookups);
    }
    // Without -I, no lookup means no link, and nothing is sent.
    let mut f = fake();
    f.rtnetlink = false;
    let (status, out, err) = call(&mut f, &["-c", "1", "127.0.0.11"]);
    assert_eq!((status, out.as_str()), (2, ""));
    assert!(err.starts_with("arping: connect: "), "{err}");
    assert!(f.sent.is_empty());
}

#[test]
fn an_explicit_source_is_checked_and_then_routed() {
    // A source rule sends SECOND's traffic through wb, so -s decides the link.
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-c", "1", "-s", "127.0.0.12", "127.0.0.11"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("ARPING 127.0.0.11 from 127.0.0.12 wb\n"), "{out}");
    assert_eq!((&f.lookups[..], &f.claimed[..]), (&[(NEIGHBOUR, Some(SECOND))][..], &[SECOND][..]));
    // Without -s, the kernel is given no source to route from.
    let mut f = fake();
    assert_eq!(call(&mut f, &["-c", "1", "127.0.0.11"]).0, 0);
    assert_eq!(f.lookups, [(NEIGHBOUR, None)]);
    // A source that is not ours is refused before the lookup.
    let mut f = fake();
    let expected = (2, String::new(), "arping: bind: Cannot assign requested address\n".into());
    assert_eq!(call(&mut f, &["-c", "1", "-s", "127.0.0.77", "127.0.0.11"]), expected);
    assert!(f.lookups.is_empty() && f.sent.is_empty(), "{:?}", f.lookups);
}

#[test]
fn unusable_devices_are_refused() {
    assert_eq!(call(&mut fake(), &["-c", "1", "-I", "lo", "127.0.0.1"]), (2, "Interface \"lo\" is not ARPable\n".into(), String::new()));
    assert_eq!(call(&mut fake(), &["-c", "1", "-I", "wd", "127.0.0.11"]), (2, "Interface \"wd\" is not ARPable\n".into(), String::new()));
    assert_eq!(call(&mut fake(), &["-c", "1", "-I", "wx", "127.0.0.11"]), (2, "Interface \"wx\" is down\n".into(), String::new()));
    // Duplicate detection where no neighbour can answer succeeds.
    assert_eq!(call(&mut fake(), &["-c", "1", "-D", "127.0.0.1"]).0, 0);
    let expected = (2, String::new(), "arping: Device nosuch not available.\n".into());
    assert_eq!(call(&mut fake(), &["-c", "1", "-I", "nosuch", "127.0.0.11"]), expected);
}

#[test]
fn names_resolve_before_the_device_is_checked() {
    let expected = (2, String::new(), "arping: nosuch.invalid: Temporary failure in name resolution\n".into());
    assert_eq!(call(&mut fake(), &["-I", "nosuch", "nosuch.invalid"]), expected);
    // inet_aton(3) spellings need no resolver.
    for spelling in ["0x7f000001", "127.1", "127.0.0.1", "0177.0.0.1"] {
        assert_eq!(call(&mut fake(), &["-c", "1", "-I", "lo", spelling]).1, "Interface \"lo\" is not ARPable\n", "{spelling}");
    }
}

#[test]
fn without_a_packet_socket_nothing_else_is_tried() {
    let mut f = fake();
    f.privileged = false;
    let expected = (2, String::new(), "arping: socket: Operation not permitted\n".into());
    assert_eq!(call(&mut f, &["-c", "1", "-I", "nosuch", "nosuch.invalid"]), expected);
    assert!(f.sent.is_empty());
}

#[test]
fn an_interrupt_prints_the_totals() {
    let mut f = fake();
    f.interrupt_at = Some(Duration::from_millis(8500));
    let (status, out, _) = call(&mut f, &["-I", "wa", "127.0.0.11"]);
    assert_eq!((status, out), (0, format!("{HEAD}{}Sent 9 probes (1 broadcast(s))\nReceived 9 response(s)\n", replies(9))));
}

#[test]
fn option_values_are_checked() {
    let refused = |args: &[&str]| call(&mut fake(), args);
    assert_eq!(refused(&["-c", "abc", "127.0.0.1"]), (1, String::new(), "arping: invalid argument: 'abc'\n".into()));
    assert_eq!(refused(&["-i", "0.2", "127.0.0.1"]), (1, String::new(), "arping: invalid argument: '0.2'\n".into()));
    let range = |v: &str, low: u8| format!("arping: invalid argument: '{v}': out of range: {low} <= value <= 2147483647\n");
    assert_eq!(refused(&["-c", "0", "127.0.0.1"]).2, range("0", 1));
    assert_eq!(refused(&["-c", "-1", "127.0.0.1"]).2, range("-1", 1));
    assert_eq!(refused(&["-w", "-1", "127.0.0.1"]).2, range("-1", 0));
    assert_eq!(refused(&["-i", "2147483648", "127.0.0.1"]).2, range("2147483648", 0));
    assert_eq!(refused(&["-w", "0", "-I", "lo", "127.0.0.1"]).0, 2);
}

#[test]
fn usage_mistakes_exit_with_status_two() {
    for args in [&[][..], &["-h"], &["127.0.0.1", "extra"]] {
        assert_eq!(call(&mut fake(), args), (2, String::new(), USAGE.into()), "{args:?}");
    }
    assert_eq!(call(&mut fake(), &["-x"]), (2, String::new(), format!("arping: invalid option -- 'x'\n{USAGE}")));
    assert_eq!(call(&mut fake(), &["-c"]), (2, String::new(), format!("arping: option requires an argument -- 'c'\n{USAGE}")));
}

#[test]
fn addresses_parse_as_inet_aton_parses_them() {
    assert_eq!(inet_aton(b"127.1"), Some(Ipv4Addr::new(127, 0, 0, 1)));
    assert_eq!(inet_aton(b"127.1.258"), Some(Ipv4Addr::new(127, 1, 1, 2)));
    assert_eq!(inet_aton(b"0x7F.010.0.1"), Some(Ipv4Addr::new(127, 8, 0, 1)));
    assert_eq!(inet_aton(b"127.0.0.256"), None);
    assert_eq!(inet_aton(b"127.0.0.1.5"), None);
    assert_eq!(inet_aton(b"host"), None);
    assert_eq!(inet_aton(b""), None);
}
