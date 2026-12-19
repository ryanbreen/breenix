//! RFC 5905 sections 6 to 8. Timestamps are unsigned 32.32 values on
//! the wire. Only first differences wrap, so one exchange can cross 2036.
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(super) const NS: i128 = 1_000_000_000;

pub(super) fn now() -> io::Result<i128> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos() as i128)
}

pub(super) fn stamp(ns: i128) -> u64 {
    ((ns.div_euclid(NS) + 2_208_988_800) << 32 | ((ns.rem_euclid(NS) << 32) / NS)) as u64
}

fn difference(a: u64, b: u64) -> i128 {
    i128::from(a.wrapping_sub(b) as i64) * NS / (1 << 32)
}

pub(super) struct Sample {
    pub offset: i128,
    pub distance: i128,
}

pub(super) fn sample(packet: &[u8], origin: u64, t1: u64, elapsed: i128) -> io::Result<Sample> {
    if packet.len() != 48
        || packet[0] & 0x3f != 0x24
        || packet[0] >> 6 == 3
        || !(1..=15).contains(&packet[1])
    {
        return Err(io::Error::other(
            "invalid or unsynchronized NTPv4 server reply",
        ));
    }
    let read = |at| u64::from_be_bytes(packet[at..at + 8].try_into().unwrap());
    if read(24) != origin {
        return Err(io::Error::other("unmatched NTP origin"));
    }
    let reference = read(16);
    let t2 = read(32);
    let t3 = read(40);
    let processing = difference(t3, t2);
    let delay = elapsed - processing;
    if reference == 0
        || t2 == 0
        || t3 == 0
        || difference(t3, reference) < 0
        || processing < 0
        || delay < -1_000_000
    {
        return Err(io::Error::other("invalid server timestamps"));
    }

    // The two root fields use 16 fractional bits. Only root delay is signed.
    let root_delay = i128::from(i32::from_be_bytes(packet[4..8].try_into().unwrap())) * NS / 65536;
    let dispersion = i128::from(u32::from_be_bytes(packet[8..12].try_into().unwrap())) * NS / 65536;
    let distance = (root_delay.max(0) + delay.max(0)) / 2 + dispersion;
    if distance > NS {
        return Err(io::Error::other("excessive synchronization distance"));
    }
    // T4 is T1 plus the monotonic elapsed interval. Local wall-clock
    // corrections during a request cannot stretch the round-trip delay.
    let offset = (difference(t2, t1) + difference(t3, t1) - elapsed) / 2;
    Ok(Sample {
        offset,
        distance: distance.max(1_000_000),
    })
}

pub(super) struct Query {
    pub socket: UdpSocket,
    pub address: SocketAddr,
    origin: u64,
    t1: u64,
    start: Instant,
}

impl Query {
    pub fn send(address: SocketAddr) -> io::Result<Self> {
        let socket = bu_inet::udp(address, Some(Duration::from_secs(3)))?;
        let mut request = [0; 48];
        request[0] = 0x23;
        request[2] = 6;
        request[3] = (-16i8) as u8;
        // Randomize the low fractional bits of the echoed timestamp. Retain
        // the original T1 for the offset calculation.
        if bu_sys::random_bytes(&mut request[46..])? != 2 {
            return Err(io::Error::other("short random read"));
        }
        let t1 = stamp(now()?);
        let start = Instant::now();
        request[40..46].copy_from_slice(&t1.to_be_bytes()[..6]);
        let origin = u64::from_be_bytes(request[40..].try_into().unwrap());
        if socket.send_to(&request, address)? != request.len() {
            return Err(io::Error::other("short NTP request"));
        }
        Ok(Self {
            socket,
            address,
            origin,
            t1,
            start,
        })
    }

    pub fn receive(self) -> io::Result<Sample> {
        // One extra byte distinguishes an oversized datagram from the
        // unextended header this client supports.
        let mut packet = [0; 49];
        let (n, source) = self.socket.recv_from(&mut packet)?;
        let elapsed = self.start.elapsed().as_nanos() as i128;
        if source != self.address {
            return Err(io::Error::other("wrong NTP source"));
        }
        if n == 48
            && packet[0] & 0x3f == 0x24
            && packet[1] == 0
            && packet[24..32] == self.origin.to_be_bytes()
        {
            return Err(match &packet[12..16] {
                b"DENY" | b"RSTR" => {
                    io::Error::new(io::ErrorKind::ConnectionRefused, "NTP service refused")
                }
                b"RATE" => io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "NTP server requested slower polling",
                ),
                _ => io::Error::other("NTP server unavailable"),
            });
        }
        sample(&packet[..n], self.origin, self.t1, elapsed)
    }
}
