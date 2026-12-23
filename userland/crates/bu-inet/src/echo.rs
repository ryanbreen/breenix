//! RFC 792 echo, quoted datagrams, and hop reports.
use std::{
    ffi::OsStr,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    os::fd::AsFd,
    time::{Duration, Instant, SystemTime},
};

#[cfg(any(target_os = "linux", target_os = "breenix"))]
mod queue;
#[cfg(test)]
mod tests;
pub mod timestamp;

pub fn destination(host: &OsStr) -> io::Result<Ipv4Addr> {
    crate::endpoints(host.as_encoded_bytes(), 0)?
        .into_iter()
        .find_map(|a| match a {
            SocketAddr::V4(v) => Some(*v.ip()),
            _ => None,
        })
        .ok_or_else(|| io::Error::other("no IPv4 address"))
}

fn word(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn checksum(b: &[u8]) -> u16 {
    let mut sum: u32 = b
        .chunks(2)
        .map(|w| u32::from(u16::from_be_bytes([w[0], w.get(1).copied().unwrap_or(0)])))
        .sum();
    while sum > 65535 {
        sum = (sum & 65535) + (sum >> 16);
    }
    !(sum as u16)
}

fn request(id: u16, seq: u16, size: usize) -> Vec<u8> {
    let mut b = vec![0; size + 8];
    b[0] = 8;
    b[4..6].copy_from_slice(&id.to_be_bytes());
    b[6..8].copy_from_slice(&seq.to_be_bytes());
    for (i, v) in b[8..].iter_mut().enumerate() {
        *v = i as u8
    }
    let check = checksum(&b);
    b[2..4].copy_from_slice(&check.to_be_bytes());
    b
}

fn reply(b: &[u8], id: u16, size: usize) -> Option<u16> {
    (b.len() == size + 8
        && b[..2] == [0, 0]
        && word(b, 4) == id
        && checksum(b) == 0
        && b[8..].iter().enumerate().all(|(i, v)| *v == i as u8))
    .then(|| word(b, 6))
}

fn ipv4_body(ip: &[u8], protocol: u8) -> Option<&[u8]> {
    if ip.len() < 20 || ip[0] >> 4 != 4 || ip[9] != protocol || word(ip, 6) & 0x1fff != 0 {
        return None;
    }
    let start = usize::from(ip[0] & 15) * 4;
    if start < 20 {
        return None;
    }
    ip.get(start..)
}

fn valid_error(icmp: &[u8]) -> bool {
    // macOS delivers the quoted IP length in native order. Reconstruct
    // that field before checking the ICMP checksum over the wire bytes.
    #[cfg(target_os = "macos")]
    if icmp.len() >= 28 {
        let mut wire = icmp.to_vec();
        wire[10..12].copy_from_slice(&u16::from_ne_bytes([icmp[10], icmp[11]]).to_be_bytes());
        return checksum(&wire) == 0;
    }
    checksum(icmp) == 0
}

fn quoted(ip: &[u8], dest: SocketAddrV4, id: u16, seq: u16) -> bool {
    let echo = dest.port() == 0;
    let Some(h) = ipv4_body(ip, if echo { 1 } else { 17 }) else {
        return false;
    };
    if h.len() < 8 || ip[16..20] != dest.ip().octets() {
        return false;
    }
    if echo {
        h[..2] == [8, 0] && word(h, 4) == id && word(h, 6) == seq
    } else {
        word(h, 0) == id && word(h, 2) == dest.port()
    }
}

/// A realtime kernel stamp includes no scheduler delay. Bound it by
/// elapsed monotonic time in case the wall clock changed in flight.
#[derive(Clone, Copy)]
pub struct Sent(Instant, SystemTime);
impl Sent {
    pub fn now() -> Self {
        Self(Instant::now(), SystemTime::now())
    }
    /// The time of day of the send.
    pub fn wall(self) -> SystemTime {
        self.1
    }
    pub fn elapsed(self, arrival: Option<SystemTime>) -> Duration {
        let elapsed = self.0.elapsed();
        arrival
            .and_then(|t| t.duration_since(self.1).ok())
            .filter(|t| *t <= elapsed)
            .unwrap_or(elapsed)
    }
}

pub struct Answer {
    pub from: Ipv4Addr,
    pub seq: u16,
    pub ttl: Option<u8>,
    pub time: Option<SystemTime>,
    pub error: Option<(u8, u8)>,
}

pub struct Probe {
    target: SocketAddrV4,
    receiver: UdpSocket,
    udp: Option<UdpSocket>,
    id: u16,
    kernel_id: bool,
    sequence: u16,
    size: usize,
    buffer: Vec<u8>,
}

impl Probe {
    /// Port 0 selects echo. UDP probes use a distinct socket for each
    /// destination port. The receive buffer fits one maximum IPv4 packet.
    pub fn new(target: SocketAddrV4, size: usize) -> io::Result<Self> {
        if size > 65507 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let udp = if target.port() != 0 {
            Some(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?)
        } else {
            None
        };
        #[cfg(any(target_os = "linux", target_os = "breenix"))]
        let (receiver, kernel_id) = {
            let (s, kernel_id) = match &udp {
                Some(u) => (u.try_clone()?, false),
                None => {
                    let (s, raw) = bu_sys::icmp::open()?;
                    (s, !raw)
                }
            };
            bu_sys::icmp::queue::enable(&s)?;
            (s, kernel_id)
        };
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let (receiver, kernel_id) = {
            let (s, _) = bu_sys::icmp::open()?;
            s.set_nonblocking(true)?;
            (s, false)
        };
        Ok(Self {
            target,
            receiver,
            udp,
            kernel_id,
            id: std::process::id() as u16,
            sequence: 0,
            size,
            buffer: vec![0; 65535],
        })
    }

    pub fn send(&mut self, seq: u16, ttl: Option<u8>) -> io::Result<Sent> {
        self.sequence = seq;
        let socket = self.udp.as_ref().unwrap_or(&self.receiver);
        if let Some(n) = ttl {
            socket.set_ttl(n.into())?
        }
        let bytes = if self.udp.is_some() {
            let mut payload = seq.to_be_bytes().to_vec();
            payload.resize(self.size.max(2), 0);
            payload
        } else {
            request(self.id, seq, self.size)
        };
        let sent = Sent::now();
        if socket.send_to(&bytes, self.target)? != bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        if self.kernel_id || self.udp.is_some() {
            self.id = socket.local_addr()?.port()
        }
        Ok(sent)
    }

    fn decode(
        &self,
        from: Ipv4Addr,
        n: usize,
        time: Option<SystemTime>,
        mut ttl: Option<u8>,
    ) -> Option<Answer> {
        let packet = &self.buffer[..n];
        let icmp = if packet.first().is_some_and(|v| v >> 4 == 4) {
            let body = ipv4_body(packet, 1)?;
            ttl = Some(packet[8]);
            body
        } else {
            packet
        };
        if icmp.len() < 8 {
            return None;
        }
        if matches!(icmp[0], 3 | 11 | 12)
            && valid_error(icmp)
            && quoted(&icmp[8..], self.target, self.id, self.sequence)
        {
            return Some(Answer {
                from,
                seq: self.sequence,
                ttl,
                time,
                error: Some((icmp[0], icmp[1])),
            });
        }
        if self.udp.is_some() || from != *self.target.ip() {
            return None;
        }
        Some(Answer {
            from,
            seq: reply(icmp, self.id, self.size)?,
            ttl,
            time,
            error: None,
        })
    }

    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    fn read(&mut self) -> io::Result<Option<Answer>> {
        let (n, source) = self.receiver.recv_from(&mut self.buffer)?;
        let SocketAddr::V4(addr) = source else {
            return Ok(None);
        };
        Ok(self.decode(*addr.ip(), n, None, None))
    }

    /// Discard unrelated traffic without extending the caller's deadline.
    pub fn receive(&mut self, until: Instant) -> io::Result<Option<Answer>> {
        loop {
            let Some(left) = until.checked_duration_since(Instant::now()) else {
                return Ok(None);
            };
            if !bu_sys::screen::poll_input(Some(self.receiver.as_fd()), left)? {
                return Ok(None);
            }
            match self.read() {
                Ok(None) => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}
