//! Bounded boot connectivity query, from RFC 1035 sections 4.1.1-4.1.4.
//! Uses DHCP's nameserver; this is independent of userspace resolver sockets.
//! Each port asks for itself, a turn of its thread at a time, so that neither
//! another port nor the rest of its thread's work waits for an answer.
use super::interface::{Link, MAX_PORTS};
use super::{dhcp::Lease, ipv4::Ipv4Packet, udp};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};

const PORT: u16 = 49151;
const QUESTION: &[u8] = b"\x07example\x03com\0\0\x01\0\x01";
/// The turns before the network does not work, and how many of them a question has
/// for its answer. A turn is a second.
const TURNS: u32 = 10;
const TURNS_A_QUESTION: u32 = 2;

/// What one port waits for: an answer of its name server, 0 while it does not ask,
/// and one of its gateway to an echo request.
struct Awaited {
    server: AtomicU32,
    id: AtomicU16,
    answer: AtomicBool,
    gateway: AtomicU32,
    echo: AtomicBool,
}

static AWAITED: [Awaited; MAX_PORTS] = [const {
    Awaited {
        server: AtomicU32::new(0),
        id: AtomicU16::new(0),
        answer: AtomicBool::new(false),
        gateway: AtomicU32::new(0),
        echo: AtomicBool::new(false),
    }
}; MAX_PORTS];

fn awaited(link: Link) -> Option<&'static Awaited> {
    AWAITED.get(link.port()?).filter(|awaited| awaited.server.load(Ordering::Acquire) != 0)
}

/// The questions of one port, which got `lease`.
pub struct Probe {
    link: Link,
    lease: Lease,
    server: [u8; 4],
    awaited: &'static Awaited,
    turns: u32,
}

impl Probe {
    /// None without a name server to ask.
    pub fn new(link: Link, lease: Lease) -> Option<Self> {
        let server = lease.nameservers.into_iter().flatten().next()?;
        let awaited = AWAITED.get(link.port()?)?;
        awaited.id.store(crate::arch_impl::x86_64::timer::rdtsc() as u16, Ordering::Relaxed);
        awaited.answer.store(false, Ordering::Relaxed);
        awaited.gateway.store(u32::from_be_bytes(lease.gateway), Ordering::Relaxed);
        awaited.echo.store(false, Ordering::Relaxed);
        awaited.server.store(u32::from_be_bytes(server), Ordering::Release);
        Some(Self { link, lease, server, awaited, turns: 0 })
    }

    /// Ask, or see what came. Whether the network works, once that is known.
    pub fn turn(&mut self) -> Option<bool> {
        let awaited = self.awaited;
        let answered = awaited.answer.load(Ordering::Acquire);
        let success = answered && awaited.echo.load(Ordering::Acquire);
        if success || self.turns == TURNS {
            if answered {
                log::info!("[dns] answer received");
            }
            return Some(success);
        }
        if self.turns % TURNS_A_QUESTION == 0 {
            self.ask();
        }
        self.turns += 1;
        None
    }

    fn ask(&self) {
        let Lease { ip_addr, gateway, .. } = self.lease;
        let mut query = [0u8; 29];
        query[..2].copy_from_slice(&self.awaited.id.load(Ordering::Relaxed).to_be_bytes());
        query[2] = 1; // recursion desired
        query[5] = 1; // one question
        query[12..].copy_from_slice(QUESTION);
        // Retry gateway discovery too: a newly forwarding link may lose ARP.
        let _ = super::arp::request(self.link, &gateway);
        let _ = super::ping_from(ip_addr, gateway);
        if let Ok(datagram) = udp::try_build_udp_packet(ip_addr, self.server, PORT, 53, &query) {
            let (protocol, ttl) = (super::ipv4::PROTOCOL_UDP, super::ipv4::DEFAULT_TTL);
            let _ = super::send_ipv4_from(ip_addr, self.server, protocol, ttl, &datagram);
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.awaited.server.store(0, Ordering::Release);
    }
}

/// An answer to an echo request came by `link` from `from`.
pub fn echoed(link: Link, from: [u8; 4]) {
    let from = u32::from_be_bytes(from);
    if let Some(awaited) = awaited(link).filter(|awaited| awaited.gateway.load(Ordering::Relaxed) == from) {
        awaited.echo.store(true, Ordering::Release);
    }
}

fn word(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

// Validate compressed names with a hop bound, without recursive traversal.
fn name_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    let mut end = None;
    let mut expanded = 0;
    for _ in 0..128 {
        let n = *bytes.get(at)? as usize;
        if n == 0 {
            return Some(end.unwrap_or(at + 1));
        }
        if n & 0xc0 == 0xc0 {
            let target = (word(bytes, at)? & 0x3fff) as usize;
            if target >= at {
                return None;
            }
            end.get_or_insert(at + 2);
            at = target;
        } else {
            if n > 63 {
                return None;
            }
            expanded += n + 1;
            if expanded > 254 {
                return None;
            }
            at += n + 1;
            bytes.get(..at)?;
        }
    }
    None
}

fn valid_answer(bytes: &[u8], id: u16) -> Option<()> {
    if word(bytes, 0)? != id
        || word(bytes, 2)? & 0xfa0f != 0x8000 // response, standard query, no truncation/error
        || word(bytes, 4)? != 1 || bytes.get(12..29)? != QUESTION
    {
        return None;
    }
    let mut at = 29;
    for _ in 0..word(bytes, 6)? {
        at = name_end(bytes, at)?;
        let kind = word(bytes, at)?;
        let class = word(bytes, at + 2)?;
        let len = word(bytes, at + 8)? as usize;
        at += 10;
        let data = bytes.get(at..at + len)?;
        if kind == 1 && class == 1 && data.len() == 4 && data[0] != 0 && data[0] < 224 {
            return Some(());
        }
        at += len;
    }
    None
}

/// Whether the port `link` waits for an answer.
pub fn asks(link: Link) -> bool {
    awaited(link).is_some()
}

pub fn receive(ip: &Ipv4Packet, header: &udp::UdpHeader, bytes: &[u8]) -> bool {
    let from = u32::from_be_bytes(ip.src_ip);
    let awaited = awaited(ip.link).filter(|awaited| awaited.server.load(Ordering::Relaxed) == from);
    let Some(awaited) = awaited.filter(|_| header.src_port == 53 && header.dst_port == PORT) else {
        return false;
    };
    if valid_answer(bytes, awaited.id.load(Ordering::Relaxed)).is_some() {
        awaited.answer.store(true, Ordering::Release);
    }
    true
}
