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
        (1024, 500 * NS),
        (1924, 500 * NS),
    ] {
        adjust(
            0,
            offset,
            &mut false,
            seconds == 0,
            &mut spike,
            start + Duration::from_secs(seconds),
            |t| {
                applied.push(t.tv_sec);
                Ok(())
            },
        )
        .unwrap();
    }
    assert_eq!(applied, [0, 0, 500]);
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
        [bu_sys::Timespec {
            tv_sec: 1499,
            tv_nsec: 750_000_000
        }]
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
