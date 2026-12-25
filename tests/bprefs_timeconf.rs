//! The date and time settings bprefs-helper writes and Preferences checks:
//! each value's rule, the network time flag the time client obeys, the
//! servers file rewrite that keeps its comments, and the pane's readers of
//! /etc/localtime's link, init's published service state, and the time
//! client's state file.
// The test uses the file writers; the request's change is bprefs_helper_request's.
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs_helper/timechange.rs"]
mod timechange;
#[path = "../userspace/programs/src/bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "../userspace/programs/src/network_time.rs"]
mod network_time;
// The test uses the parsers, not the live read.
#[allow(dead_code)]
#[path = "../userspace/programs/src/bprefs/datetime.rs"]
mod datetime;

use datetime::{Service, Sync, Zone};

#[test]
fn a_zone_name_stays_inside_the_zone_directory() {
    for good in ["UTC", "Europe/Paris", "America/Argentina/Buenos_Aires", "Etc/GMT+5", "Etc/GMT-14", "America/Port-au-Prince", "posixrules"] {
        assert_eq!(timeconf::zone_name(good.as_bytes()), Ok(good));
    }
    let bad = [
        &b""[..],
        b"/etc/shadow",
        b"../../etc/shadow",
        b"Europe/../../../etc/shadow",
        b"Europe/./Paris",
        b"Europe//Paris",
        b"Europe/Paris/",
        b".hidden",
        b"Europe/.hidden",
        b"-u",
        b"Europe/Paris ",
        b"Europe\\Paris",
        b"Europe/Par\xc3\xads",
        b"Zone\xff",
    ];
    for name in bad {
        assert!(timeconf::zone_name(name).is_err(), "{name:?}");
    }
    assert!(timeconf::zone_name(&[b'a'; timeconf::MAX_ZONE]).is_ok());
    assert!(timeconf::zone_name(&[b'a'; timeconf::MAX_ZONE + 1]).is_err());
}

#[test]
fn time_servers_are_names_or_addresses_listed_once() {
    assert_eq!(timeconf::servers(b""), Ok(vec![]));
    assert_eq!(timeconf::servers(b" time.example,192.0.2.123  ntp-2.example "), Ok(vec!["time.example".into(), "192.0.2.123".into(), "ntp-2.example".into()]));
    assert_eq!(timeconf::servers(b"a.example A.EXAMPLE"), Err("a time server is listed twice"));
    assert_eq!(timeconf::servers(b"a b c d e"), Err("at most four time servers"));
    for bad in [&b"-o"[..], b"a-.example", b"a..example", b"time_server", b"[::1]", b"t\xffme"] {
        assert_eq!(timeconf::servers(bad), Err("a time server is a host name or an IPv4 address"), "{bad:?}");
    }
    let label = "a".repeat(63);
    assert!(timeconf::servers(label.as_bytes()).is_ok());
    assert!(timeconf::servers(format!("{label}a").as_bytes()).is_err(), "a label is at most 63 characters");
}

#[test]
fn a_local_time_is_a_real_date_written_back_whole() {
    assert_eq!(timeconf::local_time(b"2031-05-06 07:08:09"), Ok("2031-05-06 07:08:09".into()));
    assert_eq!(timeconf::local_time(b"2031-05-06T07:08"), Ok("2031-05-06 07:08:00".into()));
    assert_eq!(timeconf::local_time(b" 2028-02-29 23:59:59 "), Ok("2028-02-29 23:59:59".into()));
    assert_eq!(timeconf::local_time(b"2000-02-29 00:00"), Ok("2000-02-29 00:00:00".into()));
    // As the 12-hour desktop writes it.
    assert_eq!(timeconf::local_time(b"2031-05-06 7:08:09 PM"), Ok("2031-05-06 19:08:09".into()));
    assert_eq!(timeconf::local_time(b"2031-05-06 12:00 am"), Ok("2031-05-06 00:00:00".into()));
    assert_eq!(timeconf::local_time(b"2031-05-06 12:59 PM"), Ok("2031-05-06 12:59:00".into()));
    for bad in [
        &b"2031-02-29 00:00"[..],
        b"2100-02-28 00:00",
        b"1999-12-31 23:59:59",
        b"2031-13-01 00:00",
        b"2031-04-31 00:00",
        b"2031-05-00 00:00",
        b"2031-05-06 24:00",
        b"2031-05-06 07:60",
        b"2031-05-06 07:08:60",
        b"2031-05-06",
        b"2031/05/06 07:08",
        b"2031-05-06 7:08:09",
        b"2031-05-06 13:08 PM",
        b"2031-05-06 0:08 AM",
        b"PM",
        b"+031-05-06 07:08",
        b"@1900000000",
        b"next tuesday",
    ] {
        assert!(timeconf::local_time(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn network_time_is_off_only_when_the_flag_says_off() {
    assert!(network_time::enabled(None), "no file: on, as before the setting existed");
    assert!(network_time::enabled(Some(b"")));
    assert!(network_time::enabled(Some(b"on\n")));
    assert!(!network_time::enabled(Some(b"off\n")));
    assert!(!network_time::enabled(Some(b"# set by Preferences\n\n  off  \n")));
    assert!(network_time::enabled(Some(b"Off\n")), "only the helper's own word turns it off");
    assert!(network_time::enabled(Some(b"offline\n")));
    assert_eq!(timechange::flag_file(false), b"off\n");
    assert_eq!(timechange::flag_file(true), b"on\n");
    assert!(!network_time::enabled(Some(timechange::flag_file(false))));
    assert!(network_time::enabled(Some(timechange::flag_file(true))));
}

#[test]
fn the_servers_file_keeps_its_comments_and_replaces_its_servers() {
    let servers = vec!["time.example".to_string(), "192.0.2.123".to_string()];
    let file = b"# site servers\n10.0.2.2 10.0.2.3\n\n# backup\nold.example\n";
    let out = timechange::servers_file(file, &servers);
    assert_eq!(out, b"# site servers\ntime.example\n192.0.2.123\n\n# backup\n");
    assert_eq!(datetime::listed_servers(&out), servers);
    assert_eq!(timechange::servers_file(b"", &servers), b"time.example\n192.0.2.123\n");
    assert_eq!(timechange::servers_file(b"# only a comment", &servers), b"# only a comment\ntime.example\n192.0.2.123\n");
    assert_eq!(timechange::servers_file(file, &[]), b"# site servers\n\n# backup\n", "no servers: DHCP's");
    // What the time client reads from a file the site staged.
    assert_eq!(datetime::listed_servers(b"10.0.2.2\n  # off\n10.0.2.3 10.0.2.4\n"), ["10.0.2.2", "10.0.2.3", "10.0.2.4"]);
}

#[test]
fn the_zone_is_named_by_its_link_into_the_zone_directory() {
    assert_eq!(datetime::zone_of(None, None).name(), Some("UTC"));
    // Without the file it is the zone the bar and Files show, by its name if it has one (DEV-678 (1)).
    assert_eq!(datetime::zone_of(None, Some("EST5EDT,M3.2.0,M11.1.0")).name(), Some("America/New_York"));
    let other = datetime::zone_of(None, Some("PET5"));
    assert_eq!((other.name(), other.shown()), (None, "PET5".into()));
    assert_eq!(datetime::zone_of(Some("/usr/share/zoneinfo/Europe/Paris"), None), Zone::Named("Europe/Paris".into()));
    assert_eq!(datetime::zone_of(Some("/usr/share/zoneinfo/Europe/Paris"), None).name(), Some("Europe/Paris"));
    for elsewhere in ["/tmp/zone", "../usr/share/zoneinfo/UTC", "/usr/share/zoneinfo/../../../tmp/zone", "/usr/share/zoneinfoX/UTC"] {
        let zone = datetime::zone_of(Some(elsewhere), None);
        assert_eq!(zone, Zone::Link(elsewhere.into()));
        assert_eq!((zone.name(), zone.shown()), (None, format!("Linked to {elsewhere}")));
    }
    assert_eq!(Zone::File.name(), None);
}

#[test]
fn the_time_clients_service_and_synchronizations_are_read_exactly() {
    let state = "supervisor pid=1 began=10 entropy=20 network=30\n\
service sshd state=running user=root restart=always needs=entropy pid=22 starts=1 first=40 since=40 next=0 quick-failures=0 last-exit=\n\
service ntp state=running user=root restart=on-failure needs=network-up pid=25 starts=2 first=50 since=900 next=0 quick-failures=0 last-exit=exit:0\n";
    assert_eq!(datetime::parse_service(state, "ntp"), Some(Service { state: "running".into(), pid: 25, starts: 2 }));
    assert_eq!(datetime::parse_service(state, "nt"), None);
    assert_eq!(datetime::parse_service("service ntp state=stopped pid=0 starts=3\n", "ntp"), Some(Service { state: "stopped".into(), pid: 0, starts: 3 }));
    assert_eq!(datetime::parse_sync("2 1500 3601500 site\n"), Some(Sync { syncs: 2, last_ms: 3_601_500, source: "site".into() }));
    assert_eq!(datetime::parse_sync(""), None);
    assert_eq!(datetime::parse_sync("2 1500 site\n"), None);
    assert_eq!(datetime::parse_sync("x 1500 9 site\n"), None);
}
