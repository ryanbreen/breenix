//! What a capture cannot show: the pinned container may not add a tunnel, and
//! the ones it lists depend on the drivers in its kernel. The expected lines
//! are net-tools 2.10's iptunnel's for the same tunnels, observed as a black
//! box in a privileged container.
use super::*;

/// lo, one tunnel driver's base device, and the tunnels a test adds.
struct Fake {
    tunnels: Vec<Tunnel>,
    requests: Vec<(String, Change, Tunnel)>,
    refuse: Option<i32>,
}

// errno(3): the same numbers on every host here.
const EPERM: i32 = 1;
const ENODEV: i32 = 19;

impl Default for Fake {
    fn default() -> Self {
        Self { tunnels: vec![Tunnel::new("gre0", GRE)], requests: Vec::new(), refuse: None }
    }
}

impl Kernel for Fake {
    fn interfaces(&mut self) -> io::Result<Vec<u8>> {
        let mut table = String::from("Inter-|   Receive\n face |bytes\n    lo:       0       0    0\n");
        for tunnel in &self.tunnels {
            let counters = (101..109).chain(201..209).map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
            table += &format!("{:>6}: {counters}\n", tunnel.name);
        }
        Ok(table.into_bytes())
    }
    fn kind(&mut self, name: &str) -> io::Result<u16> {
        match name {
            "lo" => Ok(772),
            _ if self.tunnels.iter().any(|t| t.name == name) => Ok(778),
            _ => Err(io::Error::from_raw_os_error(ENODEV)),
        }
    }
    fn index(&mut self, name: &str) -> io::Result<u32> {
        if name == "lo" { Ok(1) } else { Err(io::Error::from_raw_os_error(ENODEV)) }
    }
    fn name(&mut self, index: u32) -> io::Result<String> {
        assert_eq!(index, 1);
        Ok("lo".into())
    }
    fn get(&mut self, device: &str) -> io::Result<Tunnel> {
        assert_ne!(device, "lo", "a private request reached an interface that is no tunnel");
        let found = self.tunnels.iter().find(|t| t.name == device);
        found.cloned().ok_or_else(|| io::Error::from_raw_os_error(ENODEV))
    }
    fn change(&mut self, device: &str, tunnel: &Tunnel, change: Change) -> io::Result<()> {
        assert_ne!(device, "lo", "a private request reached an interface that is no tunnel");
        if let Some(errno) = self.refuse {
            return Err(io::Error::from_raw_os_error(errno));
        }
        self.requests.push((device.into(), change, tunnel.clone()));
        match change {
            Change::Add => self.tunnels.push(tunnel.clone()),
            Change::Change => *self.tunnels.iter_mut().find(|t| t.name == device).unwrap() = tunnel.clone(),
            Change::Delete => self.tunnels.retain(|t| t.name != device),
        }
        Ok(())
    }
}

fn call(fake: &mut Fake, line: &str) -> (u8, String, String) {
    let args: Vec<OsString> = line.split(' ').filter(|w| !w.is_empty()).map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// Add the tunnel `t` and show it.
fn shown(settings: &str) -> String {
    let mut fake = Fake::default();
    assert_eq!(call(&mut fake, &format!("add t {settings}")), (0, String::new(), String::new()));
    call(&mut fake, "show t").1
}

#[test]
fn each_setting_shows_as_the_reference_shows_it() {
    assert_eq!(
        shown("mode gre remote 127.0.0.2 local 127.0.0.1 ttl 5 key 7 csum seq"),
        "t: gre/ip  remote 127.0.0.2  local 127.0.0.1  ttl 5  key 0.0.0.7
  Drop packets out of sequence.
  Checksum in received packet is required.
  Sequence packets on output.
  Checksum output packets.\n"
    );
    assert_eq!(
        shown("mode gre remote 127.0.0.4 ocsum oseq tos inherit nopmtudisc dev lo"),
        "t: gre/ip  remote 127.0.0.4  local any  dev lo  ttl inherit  tos inherit nopmtudisc
  Sequence packets on output.
  Checksum output packets.\n"
    );
    for (settings, line) in [
        ("mode ipip remote 127.0.0.5 ttl 64 tos 1", "ip/ip  remote 127.0.0.5  local any  ttl 64  tos inherit"),
        ("mode sit remote 127.0.0.6 dev lo", "ipv6/ip  remote 127.0.0.6  local any  dev lo  ttl inherit "),
        ("mode ipip remote 127.1 tos 7", "ip/ip  remote 127.1.0.0  local any  ttl inherit  tos inherit/06 "),
        ("mode ipip local 127.0.0.1 ttl 010 tos 0x10", "ip/ip  remote any  local 127.0.0.1  ttl 8  tos 10 "),
        ("mode gre ikey 5", "gre/ip  remote any  local any  ttl inherit  ikey 0.0.0.5 "),
        ("mode gre ikey 127.1.2.3 okey 258", "gre/ip  remote any  local any  ttl inherit  ikey 127.1.2.3  okey 0.0.1.2 "),
    ] {
        assert_eq!(shown(settings), format!("t: {line}\n"), "{settings}");
    }
}

#[test]
fn a_new_tunnel_goes_through_its_drivers_base_device() {
    let mut fake = Fake::default();
    for line in ["add t mode ipip remote 127.0.0.2", "a sit5", "add mode gre remote 127.0.0.3"] {
        assert_eq!(call(&mut fake, line).0, 0, "{line}");
    }
    let sent: Vec<_> = fake.requests.iter().map(|(device, _, t)| (device.as_str(), t.name.as_str(), t.protocol)).collect();
    assert_eq!(sent, [("tunl0", "t", 4), ("sit0", "sit5", 41), ("gre0", "", 47)]);
    assert!(fake.requests.iter().all(|(_, change, t)| *change == Change::Add && t.dont_fragment));
    assert_eq!(call(&mut fake, "add a-name-too-long-to-use mode ipip").0, 255);
    assert_eq!(fake.requests.len(), 3);
}

/// The reference sends a change to the base device, which matches a tunnel by
/// its addresses: a wrong name then changes another tunnel.
#[test]
fn a_change_reaches_only_the_named_tunnel_and_keeps_the_rest() {
    let mut fake = Fake::default();
    call(&mut fake, "add t mode gre remote 127.0.0.2 key 7 tos 0x10");
    assert_eq!(call(&mut fake, "change t mode gre ttl 9").0, 0);
    let line = "t: gre/ip  remote 127.0.0.2  local any  ttl 9  tos 10  key 0.0.0.7\n";
    assert_eq!(call(&mut fake, "show t").1, line);
    let missing = (255, String::new(), "ioctl: No such device\n".into());
    assert_eq!(call(&mut fake, "change other mode gre ttl 4"), missing);
    assert_eq!(call(&mut fake, "del other"), missing);
    assert_eq!(call(&mut fake, "del t"), (0, String::new(), String::new()));
    assert_eq!(call(&mut fake, "show t"), (0, String::new(), String::new()));
}

#[test]
fn an_interface_that_is_no_tunnel_gets_no_private_request() {
    for line in ["show lo mode ipip", "change lo mode ipip ttl 3", "del lo", "del lo mode gre"] {
        let (status, out, err) = call(&mut Fake::default(), line);
        assert_eq!((status, out.as_str(), err.as_str()), (255, "", "ioctl: Operation not supported\n"), "{line}");
    }
    assert_eq!(call(&mut Fake::default(), "show lo"), (0, String::new(), String::new()));
}

#[test]
fn show_selects_by_address_device_and_key() {
    let mut fake = Fake::default();
    call(&mut fake, "add a mode gre remote 127.0.0.2 key 7");
    call(&mut fake, "add b mode ipip local 127.0.0.1 dev lo");
    let names = |fake: &mut Fake, line: &str| -> Vec<String> {
        let (status, out, _) = call(fake, line);
        assert_eq!(status, 0, "{line}");
        out.lines().filter_map(|l| l.split_once(": ")).map(|(name, _)| name.into()).collect()
    };
    for (line, expected) in [
        ("", &["gre0", "a", "b"][..]),
        ("list", &["gre0", "a", "b"]),
        ("sh remote 127.0.0.2", &["a"]),
        ("show local 127.0.0.1", &["b"]),
        ("show dev lo", &["b"]),
        ("show key 7", &["a"]),
        ("show ikey 6", &[]),
        ("show remote any ttl 9", &["gre0", "a", "b"]),
        // The reference shows the base device alone, whatever else is given.
        ("show mode gre", &["gre0"]),
        ("show mode gre remote 127.0.0.2", &["gre0"]),
        ("show a mode gre", &["a"]),
        ("show gre0", &["gre0"]),
    ] {
        assert_eq!(names(&mut fake, line), expected, "{line}");
    }
}

/// As in the reference, a device must be there even where it selects nothing.
#[test]
fn show_needs_the_device_it_is_given() {
    let missing = (255, String::new(), "ioctl: No such device\n".into());
    for line in ["show dev eth1", "show mode gre dev eth1", "show gre0 mode gre dev eth1"] {
        assert_eq!(call(&mut Fake::default(), line), missing, "{line}");
    }
    assert_eq!(call(&mut Fake::default(), "show mode gre dev lo").0, 0);
}

#[test]
fn statistics_follow_each_tunnel() {
    let expected = "gre0: gre/ip  remote any  local any  ttl inherit  nopmtudisc
RX: Packets    Bytes        Errors CsumErrs OutOfSeq Mcasts
    102        101          103    106      105      108    \x20
TX: Packets    Bytes        Errors DeadLoop NoRoute  NoBufs
    202        201          203    206      207      204  \x20

";
    assert_eq!(call(&mut Fake::default(), "-s show").1, expected);
    assert_eq!(call(&mut Fake::default(), "-statistics show gre0").1, expected);
}

#[test]
fn a_refusal_reports_the_kernels_reason() {
    let mut fake = Fake { refuse: Some(EPERM), ..Fake::default() };
    let refused = (255, String::new(), "ioctl: Operation not permitted\n".into());
    assert_eq!(call(&mut fake, "add t mode ipip"), refused);
    assert_eq!(call(&mut fake, "del gre0"), refused);
}

#[test]
fn help_and_version() {
    assert_eq!(call(&mut Fake::default(), "-h"), (0, USAGE.into(), String::new()));
    assert_eq!(call(&mut Fake::default(), "--version show").0, 0);
    assert_eq!(call(&mut Fake::default(), "help"), (3, String::new(), USAGE.into()));
    assert_eq!(call(&mut Fake::default(), "add a b"), (3, String::new(), USAGE.into()));
    assert_eq!(call(&mut Fake::default(), "-f"), (3, String::new(), USAGE.into()));
}
