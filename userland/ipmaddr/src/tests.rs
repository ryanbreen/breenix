use super::*;

/// Stand-in /proc/net tables, the ones the reference was observed reading,
/// and a record of the multicast requests sent.
#[derive(Default)]
struct Fake {
    tables: Vec<(&'static str, &'static str)>,
    refuse: Option<i32>,
    requests: Vec<String>,
}

impl System for Fake {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let found = self.tables.iter().find(|(p, _)| Path::new(p) == path);
        found.map(|(_, t)| t.as_bytes().to_vec()).ok_or_else(|| io::Error::from_raw_os_error(2))
    }
    fn multicast(&mut self, add: bool, interface: &[u8], address: &[u8]) -> io::Result<()> {
        let bytes: Vec<String> = address.iter().map(|b| format!("{b:02x}")).collect();
        let verb = if add { "add" } else { "del" };
        self.requests.push(format!("{verb} {} {}", String::from_utf8_lossy(interface), bytes.join(":")));
        match self.refuse {
            Some(errno) => Err(io::Error::from_raw_os_error(errno)),
            None => Ok(()),
        }
    }
}

const DEV_MCAST: &str = "2    eth0            1     0     01005e000001
2    eth0            2     1     333300000001
3    eth1            1     0     01005E7F0001
";
const IGMP: &str = "Idx\tDevice    : Count Querier\tGroup    Users Timer\tReporter
1\tlo        :     1      V3
\t\t\t\t0100007F     1 0:00000000\t\t0
2\teth0      :     2      V2
\t\t\t\t0A00007F     3 0:00000000\t\t1
\t\t\t\t0100007F     1 0:00000000\t\t0
";
const IGMP6: &str = "1    lo              00000000000000000000000000000001     1 0000000C 0
2    eth0            00000000000000000000000000000001     2 00000004 0
2    eth0            00000000000000000000000000000001     1 0000000C 0
";

fn fake() -> Fake {
    Fake {
        tables: vec![("/proc/net/dev_mcast", DEV_MCAST), ("/proc/net/igmp", IGMP), ("/proc/net/igmp6", IGMP6)],
        ..Fake::default()
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

const ETH0: &str = "2:\teth0
\tlink  01:00:5e:00:00:01
\tlink  33:33:00:00:00:01 users 2 static
\tinet  127.0.0.10 users 3
\tinet  127.0.0.1
\tinet6 ::1 users 2
\tinet6 ::1
";

#[test]
fn show_lists_each_interfaces_groups_by_index() {
    let expected = format!("1:\tlo\n\tinet  127.0.0.1\n\tinet6 ::1\n{ETH0}3:\teth1\n\tlink  01:00:5e:7f:00:01\n");
    assert_eq!(call(&mut fake(), &["show"]), (0, expected.clone(), String::new()));
    assert_eq!(call(&mut fake(), &[]).1, expected);
    assert_eq!(call(&mut fake(), &["show", "all"]).1, expected);
}

#[test]
fn show_selects_a_device_and_a_family() {
    assert_eq!(call(&mut fake(), &["show", "dev", "eth0"]).1, ETH0);
    let link = "2:\teth0\n\tlink  01:00:5e:00:00:01\n\tlink  33:33:00:00:00:01 users 2 static\n";
    assert_eq!(call(&mut fake(), &["show", "eth0", "link"]).1, link);
    let inet = "1:\tlo\n\tinet  127.0.0.1\n2:\teth0\n\tinet  127.0.0.10 users 3\n\tinet  127.0.0.1\n";
    assert_eq!(call(&mut fake(), &["show", "ipv4"]).1, inet);
    let inet6 = "1:\tlo\n\tinet6 ::1\n";
    assert_eq!(call(&mut fake(), &["show", "ipv4", "ipv6", "dev", "lo"]).1, inet6);
    // An interface with no group of the family is not shown.
    assert_eq!(call(&mut fake(), &["show", "dev", "lo", "link"]).1, "");
    // Any other word names a device, and the last one named counts.
    assert_eq!(call(&mut fake(), &["show", "inet", "dev", "nosuch", "dev", "lo", "ipv6"]).1, inet6);
    assert_eq!(call(&mut fake(), &["show", "dev", "lo", "inet"]).1, "");
    assert_eq!(call(&mut fake(), &["sh", "dev", "nosuch"]), (0, String::new(), String::new()));
    assert_eq!(call(&mut fake(), &["ls", "dev", "eth1", "ipv4"]).1, "");
}

#[test]
fn missing_tables_are_skipped() {
    let mut f = Fake { tables: vec![("/proc/net/igmp", IGMP)], ..Fake::default() };
    let expected = "1:\tlo\n\tinet  127.0.0.1\n2:\teth0\n\tinet  127.0.0.10 users 3\n\tinet  127.0.0.1\n";
    assert_eq!(call(&mut f, &["show"]), (0, expected.into(), String::new()));
    // Breenix lists the IPv4 table's heading and no groups.
    let mut f = Fake { tables: vec![("/proc/net/igmp", "Idx\tDevice    : Count Querier\tGroup    Users Timer\tReporter\n")], ..Fake::default() };
    assert_eq!(call(&mut f, &["show"]), (0, String::new(), String::new()));
}

#[test]
fn add_and_del_send_the_address() {
    let mut f = fake();
    for args in [
        ["add", "33:33:00:00:00:01", "dev", "eth0"],
        ["del", "01:00:5e:00:00:01", "dev", "eth0"],
        ["a", "01005e000001", "dev", "eth0"],
        ["delete", "33:33", "dev", "eth0"],
        ["add", "3g", "dev", "eth0"],
        ["add", "33:", "dev", "eth0"],
        ["add", ":33::33", "dev", "eth0"],
    ] {
        assert_eq!(call(&mut f, &args), (0, String::new(), String::new()), "{args:?}");
    }
    let expected = [
        "add eth0 33:33:00:00:00:01",
        "del eth0 01:00:5e:00:00:01",
        "add eth0 01:00:5e:00:00:01",
        "del eth0 33:33",
        "add eth0 03",
        "add eth0 33",
        "add eth0 33:33",
    ];
    assert_eq!(f.requests, expected);
}

#[test]
fn a_refused_request_is_reported_as_the_reference_reports_it() {
    for (errno, reason) in [(1, "Operation not permitted"), (19, "No such device"), (22, "Invalid argument")] {
        let mut f = fake();
        f.refuse = Some(errno);
        let expected = (1, String::new(), format!("ioctl: {reason}\n"));
        assert_eq!(call(&mut f, &["add", "33:33:00:00:00:01", "dev", "eth0"]), expected);
    }
}

#[test]
fn usage_mistakes_exit_with_status_three() {
    for args in [
        &["add", "0:1:2:3:4:5", "dev", "eth0"][..],
        &["add", "3", "dev", "lo"],
        &["add", "333", "dev", "lo"],
        &["add", "zz", "dev", "lo"],
        &["add", "127.1.1.1", "dev", "lo"],
        &["add", "33:33:00:00:00:01", "foo", "lo"],
        &["add", "33:33:00:00:00:01", "dev"],
        &["add", "33:33:00:00:00:01", "dev", "lo", "extra"],
        &["add"],
        &["del"],
        &["show", "dev"],
        &["show", "dev", "aaaaaaaaaaaaaaaa"],
        &["dev", "lo"],
        &["showx"],
        &["help"],
        &["-"],
        &["-v"],
        &["-Vx"],
        &["-version"],
        &["-help"],
    ] {
        let mut f = fake();
        assert_eq!(call(&mut f, args), (3, String::new(), USAGE.into()), "{args:?}");
        assert!(f.requests.is_empty(), "{args:?}: {:?}", f.requests);
    }
}

#[test]
fn options_are_matched_by_prefix() {
    let version = format!("{}\n", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
    for args in [&["-V"][..], &["--version"], &["--v", "show"], &["--"], &["-V", "extra"]] {
        assert_eq!(call(&mut fake(), args), (0, version.clone(), String::new()), "{args:?}");
    }
    for args in [&["-h"][..], &["--help"], &["--h"]] {
        assert_eq!(call(&mut fake(), args), (0, USAGE.into(), String::new()), "{args:?}");
    }
    assert_eq!(call(&mut fake(), &["-s", "-stats", "show", "dev", "eth1"]).1, "3:\teth1\n\tlink  01:00:5e:7f:00:01\n");
    // After the command, a word with a dash is a device name.
    assert_eq!(call(&mut fake(), &["show", "-V"]), (0, String::new(), String::new()));
}

#[test]
fn addresses_parse_as_pairs() {
    assert_eq!(parse_address(b"01:00:5e:00:00:01"), Some(vec![1, 0, 0x5e, 0, 0, 1]));
    assert_eq!(parse_address(b"ab"), Some(vec![0xab]));
    assert_eq!(parse_address(b"3333:00"), Some(vec![0x33, 0x33, 0]));
    assert_eq!(parse_address(b"g3"), None);
}
