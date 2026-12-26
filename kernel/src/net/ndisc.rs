//! Neighbor discovery (RFC 4861) for one Ethernet interface, and duplicate
//! address detection of its link-local address (RFC 4862 section 5.4, with
//! RFC 7527's nonce).
//!
//! Pure state, with the time passed in as monotonic milliseconds. The caller
//! holds the lock around each call and then does what `poll` returned: this file
//! does not send or wait. Solicitations and advertisements have a fixed size, so
//! only packets waiting for a neighbor are on the heap.

use alloc::vec::Vec;

use super::icmpv6;
use super::ipv6::{self, Addr, Ipv6Packet, HEADER_SIZE, ICMPV6, UNSPECIFIED};

pub const NEIGHBOR_SOLICITATION: u8 = 135;
pub const NEIGHBOR_ADVERTISEMENT: u8 = 136;
/// Both messages before their options: the ICMPv6 header and the target.
const FIXED: usize = icmpv6::MESSAGE_HEADER + 16;
/// A hop limit no router has lowered: the sender is on the link (sections
/// 7.1.1 and 7.1.2).
const HOP_LIMIT: u8 = 255;

// Options (RFC 4861 section 4.6.1, and RFC 3971 section 5.3.2). Each is 8
// bytes here.
const SOURCE_LINK_ADDRESS: u8 = 1;
const TARGET_LINK_ADDRESS: u8 = 2;
const NONCE: u8 = 14;
const OPTION: usize = 8;

// An advertisement's flags (section 4.4).
const SOLICITED: u8 = 0x40;
const OVERRIDE: u8 = 0x20;

// Section 10's constants, in milliseconds.
const RETRANS_MS: u64 = 1_000;
const MAX_SOLICITS: u8 = 3;
const DELAY_FIRST_PROBE_MS: u64 = 5_000;
const REACHABLE_MS: u64 = 30_000;
const MAX_SOLICITATION_DELAY_MS: u64 = 1_000;

/// Neighbors remembered. A full cache gives up the one least recently sent to.
const NEIGHBORS: usize = 32;
/// Packets one neighbor's resolution holds: section 7.2.2 asks for at least
/// one, and has a new packet replace the oldest.
const PENDING: usize = 3;

/// A solicitation or an advertisement, IPv6 header included.
#[derive(Clone, Copy, Debug)]
pub struct Message {
    bytes: [u8; HEADER_SIZE + FIXED + 2 * OPTION],
    len: usize,
}

impl Message {
    fn new(kind: u8, flags: u8, src: &Addr, dst: &Addr, target: &Addr, option: Option<(u8, [u8; 6])>) -> Self {
        let mut bytes = [0; HEADER_SIZE + FIXED + 2 * OPTION];
        let mut len = HEADER_SIZE + FIXED;
        bytes[HEADER_SIZE] = kind;
        bytes[HEADER_SIZE + 4] = flags;
        bytes[HEADER_SIZE + 8..len].copy_from_slice(target);
        if let Some((option, value)) = option {
            bytes[len..len + 2].copy_from_slice(&[option, 1]);
            bytes[len + 2..len + OPTION].copy_from_slice(&value);
            len += OPTION;
        }
        let (header, message) = bytes.split_at_mut(HEADER_SIZE);
        let message = &mut message[..len - HEADER_SIZE];
        icmpv6::seal(src, dst, message);
        if let Some(header) = header.first_chunk_mut() {
            ipv6::write_header(header, src, dst, ICMPV6, HOP_LIMIT.into(), message.len() as u16);
        }
        Self { bytes, len }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Something for the caller to do once it has let go of the lock.
#[derive(Debug)]
pub enum Action {
    /// Send `message` to the hardware address `to`. `probe` is a duplicate
    /// address probe's nonce: tell `probe_done` whether the device took it.
    Discover { to: [u8; 6], message: Message, probe: Option<[u8; 6]> },
    /// Send a packet that waited for `to`.
    Forward { to: [u8; 6], packet: Vec<u8> },
    /// Tell the packets' senders that the neighbor did not answer.
    Unreachable([Option<Vec<u8>>; PENDING]),
}

/// What became of a packet given to `send`.
#[derive(Debug)]
pub enum Sent {
    /// It goes to this hardware address now.
    Now([u8; 6], Vec<u8>),
    /// It waits for the neighbor's answer.
    Held,
    /// Its source is not the interface's address, or not usable any more.
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Being checked for a duplicate, and not to be used yet.
    Tentative,
    Valid,
    /// Another node has the address.
    Duplicate,
}

/// The interface's own address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Own {
    pub addr: Addr,
    pub status: Status,
}

#[derive(Clone, Copy)]
struct Interface {
    mac: [u8; 6],
    own: Own,
    nonce: [u8; 6],
    probe: Probe,
    /// This boot's reachable time (section 6.3.2 spreads it).
    reachable_ms: u64,
}

/// The duplicate address probe of a tentative address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    /// To be sent at this time.
    Due(u64),
    /// With the caller, which says when the device has it (`probe_done`).
    Sending,
    /// Sent: the address is ours if no other node has answered by this time.
    Sent(u64),
}

/// Section 7.3.2's states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Solicited `sent` times by multicast; no address yet.
    Incomplete { sent: u8, due: u64 },
    Reachable { until: u64 },
    Stale,
    Delay { due: u64 },
    Probe { sent: u8, due: u64 },
}

struct Neighbor {
    addr: Addr,
    /// Meaningful outside `Incomplete`.
    mac: [u8; 6],
    state: State,
    /// Whether a socket of this host sent to it, and not only this host's
    /// answers.
    asked: bool,
    /// `Ndisc::sends` when a packet last went to it, or 0 before the first.
    used: u64,
    pending: [Option<Vec<u8>>; PENDING],
}

impl Neighbor {
    /// The next waiting packet, oldest first.
    fn take_pending(&mut self) -> Option<Vec<u8>> {
        let packet = self.pending[0].take();
        self.pending.rotate_left(1);
        packet
    }

    fn hold(&mut self, packet: Vec<u8>) {
        if let Some(free) = self.pending.iter_mut().find(|slot| slot.is_none()) {
            *free = Some(packet);
        } else {
            self.take_pending();
            self.pending[PENDING - 1] = Some(packet);
        }
    }

    /// A packet goes to it, the interface's `sends`th: its hardware address,
    /// unless that is still asked for. One that was not confirmed for a while
    /// is to be confirmed (section 7.3.3).
    fn used_at(&mut self, now: u64, sends: u64) -> Option<[u8; 6]> {
        self.used = sends;
        match self.state {
            State::Incomplete { .. } => return None,
            State::Reachable { until } if now < until => {}
            State::Reachable { .. } | State::Stale => {
                self.state = State::Delay { due: now + DELAY_FIRST_PROBE_MS };
            }
            State::Delay { .. } | State::Probe { .. } => {}
        }
        Some(self.mac)
    }

    /// When `poll` next has something to do for it.
    fn due(&self) -> Option<u64> {
        match self.state {
            State::Incomplete { due, .. } | State::Delay { due } | State::Probe { due, .. } => Some(due),
            State::Reachable { .. } | State::Stale => None,
        }
    }
}

pub struct Ndisc {
    interface: Option<Interface>,
    neighbors: [Option<Neighbor>; NEIGHBORS],
    /// Packets sent so far, which orders the neighbors' uses: many can fall in
    /// one millisecond.
    sends: u64,
}

/// The options a message carried that matter here.
struct Options {
    link_address: Option<[u8; 6]>,
    nonce: Option<[u8; 6]>,
}

/// Read the options in `area`: the link address option of kind `wanted`, and a
/// nonce of our size. It refuses a malformed one (section 4.6: a length of 0,
/// or past the end), and a link address that is a group's or 0.
fn options(mut area: &[u8], wanted: u8) -> Option<Options> {
    let mut found = Options { link_address: None, nonce: None };
    while !area.is_empty() {
        let len = usize::from(*area.get(1)?) * OPTION;
        if len == 0 {
            return None;
        }
        let (option, rest) = area.split_at_checked(len)?;
        let value = [option[2], option[3], option[4], option[5], option[6], option[7]];
        if option[0] == wanted {
            // Ethernet's option is 8 bytes (RFC 2464 section 6).
            if len != OPTION || value[0] & 1 != 0 || value == [0; 6] {
                return None;
            }
            found.link_address = Some(value);
        } else if option[0] == NONCE && len == OPTION {
            found.nonce = Some(value);
        }
        area = rest;
    }
    Some(found)
}

/// The target and options of `message`, a neighbor discovery message in `ip`
/// whose checksum is right, after the checks both kinds share.
fn parse(ip: &Ipv6Packet, message: &[u8], wanted: u8) -> Option<(Addr, Options)> {
    let fixed = message.first_chunk::<FIXED>()?;
    let target: Addr = core::array::from_fn(|n| fixed[icmpv6::MESSAGE_HEADER + n]);
    if ip.marks.hop_limit != HOP_LIMIT || fixed[1] != 0 || ipv6::is_multicast(&target) {
        return None;
    }
    Some((target, options(&message[FIXED..], wanted)?))
}

impl Ndisc {
    pub const fn new() -> Self {
        Self { interface: None, neighbors: [const { None }; NEIGHBORS], sends: 0 }
    }

    /// Start with hardware address `mac`: its link-local address is tentative
    /// until a solicitation for it went unanswered.
    pub fn start(&mut self, mac: [u8; 6], now: u64, random: [u64; 2]) {
        let own = Own { addr: ipv6::link_local(mac), status: Status::Tentative };
        let [_, _, nonce @ ..] = random[0].to_ne_bytes();
        self.forget_neighbors();
        self.interface = Some(Interface {
            mac,
            own,
            nonce,
            // RFC 4862 section 5.4.2 delays the first message, so that nodes
            // started together do not send at the same time.
            probe: Probe::Due(now + random[1] % MAX_SOLICITATION_DELAY_MS),
            // Section 6.3.2: 0.5 to 1.5 times the base.
            reachable_ms: REACHABLE_MS / 2 + (random[1] >> 32) % REACHABLE_MS,
        });
    }

    /// The interface went down.
    pub fn stop(&mut self) {
        self.interface = None;
        self.forget_neighbors();
    }

    fn forget_neighbors(&mut self) {
        self.neighbors = [const { None }; NEIGHBORS];
    }

    pub fn mac(&self) -> Option<[u8; 6]> {
        self.interface.map(|interface| interface.mac)
    }

    pub fn own(&self) -> Option<Own> {
        self.interface.map(|interface| interface.own)
    }

    fn find(&mut self, addr: &Addr) -> Option<&mut Neighbor> {
        self.neighbors.iter_mut().flatten().find(|neighbor| neighbor.addr == *addr)
    }

    /// The entry for `addr`, made `Stale` with no use yet if it is new.
    fn entry(&mut self, addr: &Addr, mac: [u8; 6]) -> &mut Neighbor {
        let at = (0..NEIGHBORS)
            .find(|&at| self.neighbors[at].as_ref().is_some_and(|neighbor| neighbor.addr == *addr))
            .or_else(|| (0..NEIGHBORS).find(|&at| self.neighbors[at].is_none()))
            // One this host only answered goes first, so a flood of those does
            // not displace one a socket uses, and then the least recently
            // used.
            .or_else(|| {
                (0..NEIGHBORS).min_by_key(|&at| {
                    self.neighbors[at].as_ref().map(|neighbor| (neighbor.asked, neighbor.used))
                })
            })
            .unwrap_or(0);
        let slot = &mut self.neighbors[at];
        if slot.as_ref().is_some_and(|neighbor| neighbor.addr != *addr) {
            *slot = None;
        }
        slot.get_or_insert_with(|| Neighbor {
            addr: *addr,
            mac,
            state: State::Stale,
            asked: false,
            used: 0,
            pending: [const { None }; PENDING],
        })
    }

    /// Send `packet` from `src` to the on-link neighbor `dst`, for a socket
    /// (`asked`) or as this host's answer. It may set a deadline (`next_due`)
    /// even when the packet goes now.
    pub fn send(&mut self, src: &Addr, dst: &Addr, packet: Vec<u8>, asked: bool, now: u64) -> Sent {
        if self.own() != Some(Own { addr: *src, status: Status::Valid }) {
            return Sent::Refused;
        }
        self.sends += 1;
        let sends = self.sends;
        let known = self.find(dst).is_some();
        let neighbor = self.entry(dst, [0; 6]);
        if !known {
            neighbor.state = State::Incomplete { sent: 0, due: now };
        }
        neighbor.asked |= asked;
        if let Some(mac) = neighbor.used_at(now, sends) {
            return Sent::Now(mac, packet);
        }
        neighbor.hold(packet);
        Sent::Held
    }

    /// The hardware address to send a packet from `src` to `dst` now. None
    /// when it is not known, or `src` may not be used: `send` says which, and
    /// starts to find it out.
    pub fn known(&mut self, src: &Addr, dst: &Addr, now: u64) -> Option<[u8; 6]> {
        if self.own() != Some(Own { addr: *src, status: Status::Valid }) {
            return None;
        }
        self.sends += 1;
        let sends = self.sends;
        self.find(dst)?.used_at(now, sends)
    }

    /// Handle `message`, a solicitation in `ip`, and give the advertisement it
    /// asks for (sections 7.1.1, 7.2.3, and 7.2.4).
    pub fn solicited(&mut self, ip: &Ipv6Packet, message: &[u8]) -> Option<Action> {
        let (target, options) = parse(ip, message, SOURCE_LINK_ADDRESS)?;
        let interface = self.interface.as_mut().filter(|interface| interface.own.addr == target)?;
        let probing = ip.src == UNSPECIFIED;
        if probing && (ip.dst != ipv6::solicited_node(&target) || options.link_address.is_some()) {
            return None;
        }
        match interface.own.status {
            // RFC 4862 section 5.4.3: another node probing for the address
            // has it as much as we do. Our own solicitation can come back.
            Status::Tentative if probing && options.nonce != Some(interface.nonce) => {
                interface.own.status = Status::Duplicate;
                return None;
            }
            Status::Tentative | Status::Duplicate => return None,
            Status::Valid => {}
        }
        let (own, mac) = (interface.own.addr, interface.mac);
        let reply = |flags, dst: &Addr| {
            let option = Some((TARGET_LINK_ADDRESS, mac));
            Message::new(NEIGHBOR_ADVERTISEMENT, flags, &own, dst, &own, option)
        };
        if probing {
            let message = reply(OVERRIDE, &ipv6::ALL_NODES);
            let to = ipv6::group_mac(&ipv6::ALL_NODES);
            return Some(Action::Discover { to, message, probe: None });
        }
        // Only link-local neighbors have a route back.
        if !ipv6::is_link_local(&ip.src) || ip.src == own {
            return None;
        }
        if let Some(mac) = options.link_address {
            let neighbor = self.entry(&ip.src, mac);
            if neighbor.mac != mac || matches!(neighbor.state, State::Incomplete { .. }) {
                neighbor.mac = mac;
                neighbor.state = State::Stale;
            }
        }
        // A unicast solicitation may leave its sender's address out; without
        // one in the cache the answer has no destination, and the sender asks
        // again by multicast, which has to carry it (section 4.3).
        let to = options.link_address.or_else(|| {
            self.find(&ip.src)
                .filter(|neighbor| !matches!(neighbor.state, State::Incomplete { .. }))
                .map(|neighbor| neighbor.mac)
        });
        let message = reply(SOLICITED | OVERRIDE, &ip.src);
        to.map(|to| Action::Discover { to, message, probe: None })
    }

    /// Handle `message`, an advertisement in `ip` (sections 7.1.2 and 7.2.5).
    pub fn advertised(&mut self, ip: &Ipv6Packet, message: &[u8], now: u64) {
        let Some((target, options)) = parse(ip, message, TARGET_LINK_ADDRESS) else {
            return;
        };
        let flags = message[4];
        let solicited = flags & SOLICITED != 0;
        if solicited && ipv6::is_multicast(&ip.dst) {
            return;
        }
        let Some(interface) = self.interface.as_mut() else {
            return;
        };
        if interface.own.addr == target {
            if interface.own.status == Status::Tentative {
                interface.own.status = Status::Duplicate;
            }
            return;
        }
        // From another node with this host's address, which speaks for that
        // address alone.
        if ip.src == interface.own.addr {
            return;
        }
        let until = now + interface.reachable_ms;
        // An advertisement nobody asked for makes no entry.
        let Some(neighbor) = self.find(&target) else {
            return;
        };
        if matches!(neighbor.state, State::Incomplete { .. }) {
            if let Some(mac) = options.link_address {
                neighbor.mac = mac;
                neighbor.state = State::Stale;
                if solicited {
                    neighbor.state = State::Reachable { until };
                }
            }
            return;
        }
        let changed = options.link_address.filter(|mac| *mac != neighbor.mac);
        if changed.is_some() && flags & OVERRIDE == 0 {
            if matches!(neighbor.state, State::Reachable { .. }) {
                neighbor.state = State::Stale;
            }
            return;
        }
        if let Some(mac) = changed {
            neighbor.mac = mac;
        }
        if solicited {
            neighbor.state = State::Reachable { until };
        } else if changed.is_some() {
            neighbor.state = State::Stale;
        }
    }

    /// The next thing due at `now`. Call it until it has no more; each call
    /// moves a deadline on or gives a waiting packet away.
    pub fn poll(&mut self, now: u64) -> Option<Action> {
        let interface = self.interface.as_mut()?;
        let (own, mac) = (interface.own.addr, interface.mac);
        if interface.own.status == Status::Tentative {
            match interface.probe {
                Probe::Due(at) if now >= at => {
                    interface.probe = Probe::Sending;
                    let group = ipv6::solicited_node(&own);
                    let nonce = interface.nonce;
                    let option = Some((NONCE, nonce));
                    let message = Message::new(NEIGHBOR_SOLICITATION, 0, &UNSPECIFIED, &group, &own, option);
                    return Some(Action::Discover { to: ipv6::group_mac(&group), message, probe: Some(nonce) });
                }
                Probe::Sent(until) if now >= until => interface.own.status = Status::Valid,
                _ => {}
            }
        }
        for slot in &mut self.neighbors {
            let Some(neighbor) = slot else { continue };
            let solicit = |dst: &Addr, target: &Addr| {
                let option = Some((SOURCE_LINK_ADDRESS, mac));
                Message::new(NEIGHBOR_SOLICITATION, 0, &own, dst, target, option)
            };
            if !matches!(neighbor.state, State::Incomplete { .. }) {
                if let Some(packet) = neighbor.take_pending() {
                    if neighbor.state == State::Stale {
                        neighbor.state = State::Delay { due: now + DELAY_FIRST_PROBE_MS };
                    }
                    return Some(Action::Forward { to: neighbor.mac, packet });
                }
            }
            if neighbor.due().is_none_or(|due| now < due) {
                continue;
            }
            let due = now + RETRANS_MS;
            match neighbor.state {
                State::Incomplete { sent, .. } if sent < MAX_SOLICITS => {
                    neighbor.state = State::Incomplete { sent: sent + 1, due };
                    let group = ipv6::solicited_node(&neighbor.addr);
                    let message = solicit(&group, &neighbor.addr);
                    return Some(Action::Discover { to: ipv6::group_mac(&group), message, probe: None });
                }
                // The entry goes with its packets, so a later send starts over.
                State::Incomplete { .. } => {
                    let packets = core::mem::take(&mut neighbor.pending);
                    *slot = None;
                    return Some(Action::Unreachable(packets));
                }
                State::Probe { sent, .. } if sent >= MAX_SOLICITS => *slot = None,
                state => {
                    let sent = if let State::Probe { sent, .. } = state { sent } else { 0 };
                    neighbor.state = State::Probe { sent: sent + 1, due };
                    let message = solicit(&neighbor.addr, &neighbor.addr);
                    return Some(Action::Discover { to: neighbor.mac, message, probe: None });
                }
            }
        }
        None
    }

    /// Whether the device took the duplicate address probe with `nonce`, which
    /// may be from before a restart. Silence after one it did not take does
    /// not mean the address is free: that is sent again.
    pub fn probe_done(&mut self, nonce: [u8; 6], sent: bool, now: u64) {
        if let Some(interface) = self.interface.as_mut() {
            if interface.probe == Probe::Sending && interface.nonce == nonce {
                let next = now + RETRANS_MS;
                interface.probe = if sent { Probe::Sent(next) } else { Probe::Due(next) };
            }
        }
    }

    /// When `poll` next has something to do.
    pub fn next_due(&self) -> Option<u64> {
        let interface = self.interface.as_ref()?;
        let probe = match interface.probe {
            Probe::Due(at) | Probe::Sent(at) if interface.own.status == Status::Tentative => Some(at),
            _ => None,
        };
        self.neighbors.iter().flatten().filter_map(Neighbor::due).chain(probe).min()
    }
}
