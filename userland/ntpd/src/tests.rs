use super::*;

#[test]
fn isolated_spike() {
    let start = Instant::now();
    let mut spike = None;
    let mut applied = Vec::new();
    for (seconds, offset) in [
        (0, NS / 1000),
        (64, 500 * NS),
        (128, NS / 1000),
        // A second bad reply after 900 seconds of silence is still a spike.
        (1024, 500 * NS),
        (1924, 500 * NS),
        (1988, NS / 1000),
    ] {
        adjust(
            0,
            offset,
            &mut false,
            seconds == 0,
            &mut spike,
            start + Duration::from_secs(seconds),
            |c| {
                applied.push(c);
                Ok(())
            },
        )
        .unwrap();
    }
    // The first update steps; the later small ones slew.
    let ms = bu_sys::Timespec {
        tv_sec: 0,
        tv_nsec: 1_000_000,
    };
    assert_eq!(
        applied,
        [
            Correction::Step(ms),
            Correction::Slew(1_000_000),
            Correction::Slew(1_000_000)
        ]
    );
}

#[test]
fn offsets_within_the_step_threshold_slew_after_the_first() {
    let mut applied = Vec::new();
    for (first, offset) in [(true, 5), (false, -STEPT), (false, STEPT + 1)] {
        adjust(
            NS,
            offset,
            &mut false,
            first,
            &mut None,
            Instant::now(),
            |c| {
                applied.push(c);
                Ok(())
            },
        )
        .unwrap();
    }
    // A step beyond the threshold waits for WATCH; the first one does not.
    assert_eq!(
        applied,
        [
            Correction::Step(bu_sys::Timespec {
                tv_sec: 1,
                tv_nsec: 5
            }),
            Correction::Slew(-128_000_000)
        ]
    );
}

#[test]
fn dhcp_offers_servers_only_when_the_file_names_none() {
    let dir = std::env::temp_dir().join(format!("ntpd-dhcp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pnp = dir.join("pnp");
    std::fs::write(
        &pnp,
        b"#PROTO: DHCP\ndomain example\nnameserver 10.0.0.1\nntpserver 10.0.0.2\n\
          ntpserver 10.0.0.2\nntpserver 224.0.0.1\nntpserver \xff\nntpserver 10.0.0.3\n",
    )
    .unwrap();
    let hosts: Vec<_> = config::dhcp(&pnp)
        .iter()
        .map(|p| p.address.to_string())
        .collect();
    let absent = config::dhcp(&dir.join("absent"));
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(hosts, ["10.0.0.2:123", "10.0.0.3:123"]);
    assert!(absent.is_empty());
    let (empty, _) = configure("empty", b"driftfile /x\n");
    let empty = empty.unwrap();
    assert!(empty.dhcp && empty.peers.is_empty());
    let (named, _) = configure("named", b"server 127.0.0.1\n");
    assert!(!named.unwrap().dhcp);
}

#[test]
fn every_lease_change_reaches_the_servers() {
    let dir = std::env::temp_dir().join(format!("ntpd-lease-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pnp = dir.join("pnp");
    let hosts = |peers: &[config::Association]| -> Vec<String> {
        peers.iter().map(|p| p.address.to_string()).collect()
    };
    let mut peers = Vec::new();
    std::fs::write(&pnp, b"ntpserver 10.0.0.2\n").unwrap();
    config::lease(&mut peers, &pnp);
    let first = hosts(&peers);
    // A renewed lease that adds a server: the kept one keeps its schedule.
    peers[0].poll = 7;
    peers[0].skip = 1;
    std::fs::write(&pnp, b"ntpserver 10.0.0.2\nntpserver 10.0.0.4\n").unwrap();
    config::lease(&mut peers, &pnp);
    let added = hosts(&peers);
    let kept = (peers[0].poll, peers[0].skip);
    // An unchanged lease leaves every server as it was.
    config::lease(&mut peers, &pnp);
    let same = (hosts(&peers), peers[0].poll, peers[0].skip);
    // A lease naming other servers replaces them all.
    std::fs::write(&pnp, b"ntpserver 10.0.0.5\n").unwrap();
    config::lease(&mut peers, &pnp);
    let replaced = hosts(&peers);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(first, ["10.0.0.2:123"]);
    assert_eq!(added, ["10.0.0.2:123", "10.0.0.4:123"]);
    assert_eq!(kept, (7, 1));
    assert_eq!(same, (added, 7, 1));
    assert_eq!(replaced, ["10.0.0.5:123"]);
}

/// Polls at intervals of `step` seconds for a day with a clock that is 10 s
/// wrong.
/// Returns when the clock was corrected.
fn corrected(step: u64, lost: impl Fn(u64) -> bool) -> Option<u64> {
    let start = Instant::now();
    let mut clock = Clock {
        gate: false,
        synchronized: true,
        spike: None,
    };
    for n in 1..=86_400 / step {
        let result = if lost(n) {
            Err(io::Error::other("no time server replied"))
        } else {
            Ok(Some(10 * NS))
        };
        let mut set = false;
        let at = start + Duration::from_secs(n * step);
        clock
            .poll(&result, 0, at, |_| {
                set = true;
                Ok(())
            })
            .unwrap();
        if set {
            return Some(n * step);
        }
    }
    None
}

#[test]
fn lost_polls_do_not_restart_the_wait() {
    assert_eq!(corrected(64, |_| false), Some(1024));
    for every in [20, 15, 10] {
        let at = corrected(64, |n| n % every == 0).unwrap();
        assert!((1024..=1088).contains(&at), "1 in {every}: {at}");
    }
    // One server is dead, and the other asked for half of the polls.
    assert!(corrected(64, |n| n % 2 == 0).unwrap() <= 1088);
    // A server that asked for the longest interval still sets the clock.
    assert_eq!(corrected(1024, |_| false), Some(5 * 1024));
    // Silence is not agreement.
    assert_eq!(corrected(64, |n| (2..1000).contains(&n)), Some(1011 * 64));
}

fn configure(name: &str, text: &[u8]) -> (io::Result<Config>, Vec<String>) {
    let path = std::env::temp_dir().join(format!("ntpd-{name}-{}", std::process::id()));
    std::fs::write(&path, text).unwrap();
    let mut warnings = Vec::new();
    let result = config::load(path.as_os_str(), &mut |w| warnings.push(w));
    std::fs::remove_file(path).unwrap();
    (result, warnings)
}

#[test]
fn server_configuration_starts_with_warnings() {
    let (config, warnings) = configure(
        "full",
        b"# comment\n\ndriftfile /var/lib/ntp.drift\nleapfile /usr/share/leap\n\
          tos maxclock 11\ntos minclock 4 minsane 3\n\
          server 127.0.0.1 prefer minpoll 4\nserver 127.0.0.2 iburst noselect\n\
          server 127.127.1.0\nfudge 127.127.1.0 stratum 10\npeer 127.0.0.3\n\
          keys /etc/ntp/\xff\ndisable monitor\n\
          restrict default kod nomodify noquery limited\nrestrict -6 ::1\n\
          restrict 127.0.0.0 mask 255.0.0.0 nopeer\n",
    );
    let config = config.unwrap();
    let hosts: Vec<_> = config
        .peers
        .iter()
        .map(|p| p.address.ip().to_string())
        .collect();
    assert_eq!(hosts, ["127.0.0.1", "127.0.0.3"]);
    assert_eq!(config.minsane, 3);
    let words = |line: &str| -> Vec<&str> {
        warnings
            .iter()
            .filter_map(|w| w.strip_prefix(line)?.strip_prefix(": "))
            .map(|w| w.split([' ', ',']).next().unwrap())
            .collect()
    };
    assert_eq!(words("line 3"), ["driftfile"]);
    assert_eq!(words("line 6"), ["minclock"]);
    assert_eq!(words("line 7"), ["prefer", "minpoll"]);
    assert_eq!(words("line 8"), ["noselect"]);
    assert_eq!(words("line 9"), ["reference"]);
    assert_eq!(words("line 13"), ["monitor"]);
    assert_eq!(warnings.len(), 14);
}

#[test]
fn lost_protection_and_unknown_words_stop_the_client() {
    for (line, word) in [
        ("server 127.0.0.1 key 1", "key"),
        ("server 127.0.0.1 nts", "nts"),
        ("nts ca /etc/ca", "nts"),
        ("crypto pw x", "crypto"),
        ("restrict default ignore", "ignore"),
        ("restrict default noserve", "noserve"),
        ("restrict source notrust", "notrust"),
        ("disable ntp", "disable ntp"),
        ("drfitfile /x", "drfitfile"),
        ("server 127.0.0.1 perfer", "perfer"),
        ("restrict default nomodfy", "nomodfy"),
        ("server 127.0.0.1 minpoll 18", "exponent"),
        ("tos minsane x", "minsane"),
    ] {
        let (result, _) = configure("bad", format!("server 127.0.0.9\n{line}\n").as_bytes());
        let error = result.err().expect(line).to_string();
        assert!(error.starts_with("line 2: "), "{error}");
        assert!(error.contains(word), "{error}");
    }
}

#[test]
fn includes_are_relative_to_their_file() {
    let dir = std::env::temp_dir().join(format!("ntpd-include-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("a"), "includefile b\nserver 127.0.0.1\n").unwrap();
    std::fs::write(dir.join("b"), "server 127.0.0.2\n").unwrap();
    std::fs::write(dir.join("loop"), "includefile loop\n").unwrap();
    let load = |name| config::load(dir.join(name).as_os_str(), &mut |_| {});
    let (both, endless) = (load("a"), load("loop"));
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(both.unwrap().peers.len(), 2);
    assert!(endless.is_err());
}

#[test]
fn include_reads_the_conf_files_of_a_directory() {
    let dir = std::env::temp_dir().join(format!("ntpd-directory-{}", std::process::id()));
    let parts = dir.join("conf.d");
    std::fs::create_dir_all(parts.join("old.conf")).unwrap();
    for (name, text) in [
        ("b.conf", "server 127.0.0.2\n"),
        ("a.conf", "includefile more\n"),
        ("more", "server 127.0.0.1\n"),
        ("c.conf~", "server 127.0.0.9\n"),
    ] {
        std::fs::write(parts.join(name), text).unwrap();
    }
    let main = dir.join("ntp.conf");
    std::fs::write(&main, "includefile conf.d\nserver 127.0.0.3\n").unwrap();
    let load = || config::load(main.as_os_str(), &mut |_| {});
    let all = load();
    // The files share one budget of 64 KiB.
    for name in ["d.conf", "e.conf"] {
        std::fs::write(parts.join(name), "#".repeat(40 * 1024)).unwrap();
    }
    let large = load();
    std::fs::remove_dir_all(&dir).unwrap();
    let peers = all.unwrap().peers;
    let hosts: Vec<_> = peers.iter().map(|p| p.address.ip().to_string()).collect();
    assert_eq!(hosts, ["127.0.0.1", "127.0.0.2", "127.0.0.3"]);
    assert!(large.err().unwrap().to_string().contains("64 KiB"));
}

#[test]
fn minsane_needs_enough_replies() {
    let reading = || Sample {
        offset: 5,
        distance: 10,
    };
    assert!(combine(&[reading(), reading()], 3).is_err());
    assert_eq!(combine(&[reading(), reading()], 2).unwrap(), Some(5));
    assert_eq!(combine(&[], 3).unwrap(), None);
}
use wire::{sample, stamp};

#[test]
fn four_timestamps_straddle_era_boundary() {
    // T1 = rollover - .5, T2 = rollover + .25, T3 = rollover + .5,
    // and T4 = rollover + .25. The server is half a second ahead.
    let sent = 2_085_978_495_500_000_000;
    let origin = stamp(sent);
    assert_eq!(origin, 0xffff_ffff_8000_0000);
    let mut reply = [0; 48];
    reply[0] = 0x24;
    reply[1] = 2;
    reply[16..24].copy_from_slice(&origin.to_be_bytes());
    reply[24..32].copy_from_slice(&origin.to_be_bytes());
    reply[32..40].copy_from_slice(&0x4000_0000_u64.to_be_bytes());
    reply[40..].copy_from_slice(&0x8000_0000_u64.to_be_bytes());
    let decode = |packet: &[u8]| sample(packet, origin, origin, 750_000_000);
    assert_eq!(decode(&reply).unwrap().offset, 500_000_000);
    for (at, value) in [
        (0, 0xe4),
        (0, 0x23),
        (1, 0),
        (1, 16),
        (24, 0),
        (40, 1),
        (8, 8),
    ] {
        let mut bad = reply;
        bad[at] = value;
        assert!(decode(&bad).is_err(), "accepted byte {value} at {at}");
    }
    assert!(decode(&reply[..47]).is_err());
}

#[test]
fn first_adjustment_consumes_panicgate() {
    let mut gate = true;
    let now = 3000 * NS + NS / 4;
    let mut applied = Vec::new();
    let mut set = |t| {
        applied.push(t);
        Ok(())
    };
    adjust(
        now,
        -1500 * NS - NS / 2,
        &mut gate,
        true,
        &mut None,
        Instant::now(),
        &mut set,
    )
    .unwrap();
    assert!(adjust(
        now,
        1001 * NS,
        &mut gate,
        false,
        &mut None,
        Instant::now(),
        &mut set
    )
    .is_err());
    assert_eq!(
        applied,
        [Correction::Step(bu_sys::Timespec {
            tv_sec: 1499,
            tv_nsec: 750_000_000
        })]
    );
}

#[test]
fn require_a_majority_of_overlapping_intervals() {
    let reading = |offset| Sample {
        offset,
        distance: 10,
    };
    assert!(select(&[reading(42), reading(-50)]).is_err());
    let chosen = select(&[reading(42), reading(-50), reading(39)]).unwrap();
    assert!((39..=42).contains(&chosen));
}

#[test]
fn kiss_codes() -> io::Result<()> {
    use std::net::{Ipv4Addr, UdpSocket};
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    for (code, expected) in [
        (b"INIT", io::ErrorKind::Other),
        (b"RATE", io::ErrorKind::WouldBlock),
        (b"DENY", io::ErrorKind::ConnectionRefused),
        (b"RSTR", io::ErrorKind::ConnectionRefused),
    ] {
        let query = Query::send(server.local_addr()?)?;
        let mut packet = [0; 48];
        let (_, addr) = server.recv_from(&mut packet)?;
        packet[0] = 0x24;
        packet.copy_within(40..48, 24);
        packet[12..16].copy_from_slice(code);
        server.send_to(&packet, addr)?;
        assert_eq!(query.receive().err().unwrap().kind(), expected);
    }
    Ok(())
}

#[test]
fn rate_pause_is_not_a_failed_poll() {
    let mut peers = [Association {
        address: (std::net::Ipv4Addr::LOCALHOST, 123).into(),
        iburst: false,
        disabled: false,
        poll: 7,
        skip: 1,
    }];
    assert!(collect(&mut peers, false).is_ok_and(|samples| samples.is_empty()));
    assert_eq!(peers[0].skip, 0);
}
