//! sock_diag(7)'s messages: which sockets a request asks for, and what one tells of
//! itself. The layouts are those of the published headers for UNIX, IP, and packet
//! sockets. What no document says (which of a filter's programs are refused, the
//! order of the attributes, and which are for a privileged reader) is as a Linux
//! machine answered.
//!
//! This file reads and writes them; `sock_diag.rs` finds the sockets.

use alloc::vec::Vec;

use super::ip::Ip;
use super::netlink::{malformed, unsupported, Answer, Attributes, Refusal, Request, Writer, AF_INET, AF_INET6};
use super::socket_rows::{Inet, LISTEN};
use crate::syscall::errno::{ENOENT, ENOMEM, EPERM};

/// The kinds of request. rtnetlink(7) has other meanings for the numbers.
pub const BY_FAMILY: u16 = 20;
pub const DESTROY: u16 = 21;

const AF_UNIX: u8 = 1;
const AF_PACKET: u8 = 17;
const IPPROTO_TCP: u32 = 6;
const IPPROTO_UDP: u32 = 17;
const IPPROTO_RAW: u32 = 255;

/// Both words of a request's cookie when it names a socket by all else.
const NO_COOKIE: u64 = u64::MAX;

fn word(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..).and_then(|rest| rest.first_chunk()).map_or(0, |four| u32::from_ne_bytes(*four))
}

fn cookie(bytes: &[u8], at: usize) -> Option<u64> {
    let number = bytes.get(at..).and_then(|rest| rest.first_chunk()).map_or(NO_COOKIE, |all| u64::from_ne_bytes(*all));
    Some(number).filter(|&number| number != NO_COOKIE)
}

/// What a request asks for.
#[derive(Debug)]
pub enum Wanted {
    Inet(InetWanted),
    Unix(UnixWanted),
    Packet(PacketWanted),
}

impl Wanted {
    /// ENOENT for sockets this host does not tell of, as a kernel without their
    /// module answers. A program reads the tables of proc_pid_net(5) then. EPERM for
    /// a filter that only the privileged may have.
    pub fn parse(request: &Request, privileged: bool) -> Result<Self, Refusal> {
        let body = request.body();
        let &[family, protocol, ..] = body else {
            return Err(malformed("The message is cut short"));
        };
        match family {
            AF_INET | AF_INET6 => InetWanted::parse(body, family == AF_INET6, privileged).map(Self::Inet),
            AF_UNIX => {
                let (fixed, _) = Attributes::after(body, UnixWanted::LEN)?;
                let (states, ino, show) = (word(fixed, 4), word(fixed, 8), word(fixed, 12));
                Ok(Self::Unix(UnixWanted { states, ino: ino.into(), show, cookie: cookie(fixed, 16) }))
            }
            AF_PACKET => {
                let (fixed, _) = Attributes::after(body, PacketWanted::LEN)?;
                if protocol != 0 {
                    return Err(malformed("Packet sockets are listed for all protocols at once"));
                }
                if !request.dumps() {
                    return Err(unsupported("Packet sockets can only be listed"));
                }
                Ok(Self::Packet(PacketWanted { show: word(fixed, 8) }))
            }
            _ => Err(ENOENT.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// IP sockets

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
    /// Of one protocol, or of each with IPPROTO_RAW: a request that names one
    /// socket says which.
    Raw(u8),
}

/// `struct inet_diag_req_v2` and the attributes after it.
#[derive(Debug)]
pub struct InetWanted {
    pub v6: bool,
    pub protocol: Protocol,
    /// The attributes wanted: number `n` for bit `n - 1`.
    extensions: u8,
    /// The states wanted, a bit for each.
    pub states: u32,
    /// One socket's ends. In a list only the ports say something: 0 is any.
    pub local: (Ip, u16),
    pub peer: (Ip, u16),
    /// The number of one socket, when it has to be that one.
    pub cookie: Option<u64>,
    pub filter: Option<Filter>,
}

impl InetWanted {
    const LEN: usize = 56;
    const FILTER: u16 = 1;
    const STORAGE: u16 = 2;
    const PROTOCOL: u16 = 3;

    fn parse(body: &[u8], v6: bool, privileged: bool) -> Result<Self, Refusal> {
        let (fixed, attributes) = Attributes::after(body, Self::LEN)?;
        let mut protocol = u32::from(fixed[1]);
        let mut filter = None;
        for (kind, data) in attributes.iter() {
            match kind {
                // The last one counts, and each is checked.
                Self::FILTER => filter = Some(Filter::check(data, privileged)?),
                Self::STORAGE => return Err(unsupported("Sockets have no storage for programs here")),
                Self::PROTOCOL => {
                    let number = data.try_into().map_err(|_| malformed("A protocol is a 32-bit number"))?;
                    protocol = u32::from_ne_bytes(number);
                }
                _ => {}
            }
        }
        let protocol = match protocol {
            IPPROTO_TCP => Protocol::Tcp,
            IPPROTO_UDP => Protocol::Udp,
            IPPROTO_RAW => Protocol::Raw(fixed[3]),
            _ => return Err(ENOENT.into()),
        };
        let port = |at: usize| u16::from_be_bytes([fixed[at], fixed[at + 1]]);
        let address = |at: usize| {
            let mut bytes = [0; 16];
            bytes.copy_from_slice(&fixed[at..at + 16]);
            if v6 { Ip::from(bytes) } else { Ip::v4([bytes[0], bytes[1], bytes[2], bytes[3]]) }
        };
        Ok(Self {
            v6,
            protocol,
            extensions: fixed[2],
            states: word(fixed, 4),
            local: (address(12), port(8)),
            peer: (address(28), port(10)),
            cookie: cookie(fixed, 48),
            filter,
        })
    }

    /// Whether the answer has attribute `kind`, which is asked for.
    fn asks(&self, kind: u16) -> bool {
        self.extensions >> (kind - 1) & 1 != 0
    }

    /// Whether it has what a TCP socket tells of its connection, which takes time.
    pub fn asks_info(&self) -> bool {
        self.asks(INFO) || self.asks(CONGESTION_CONTROL)
    }

    /// Whether a list of sockets has this one, as far as its row says.
    pub fn lists(&self, row: &Inet) -> bool {
        let of = |port: u16, wanted: u16| wanted == 0 || port == wanted;
        // `states` has 32 bits, and no state's number is as high.
        self.states >> row.state & 1 != 0 && of(row.local.1, self.local.1) && of(row.peer.1, self.peer.1)
    }
}

// Attributes of an answer (`INET_DIAG_*`).
const MEMORY: u16 = 1;
const INFO: u16 = 2;
const CONGESTION_CONTROL: u16 = 4;
const TOS: u16 = 5;
const TRAFFIC_CLASS: u16 = 6;
const SOCKET_MEMORY: u16 = 7;
const SHUTDOWN: u16 = 8;
const RAW_PROTOCOL: u16 = 10;
const V6_ONLY: u16 = 11;
const MARK: u16 = 15;
/// Asked for as `TRAFFIC_CLASS`.
const CLASS_ID: u16 = 17;
const OPTIONS: u16 = 22;

/// The name of TCP's congestion control (`tcp/congestion.rs`).
const CUBIC: &[u8] = b"cubic";

/// What an IP socket says of itself beside its row.
#[derive(Clone, Copy, Debug, Default)]
pub struct Traits {
    pub uid: u32,
    pub ino: u64,
    /// Its port is one that the kernel chose.
    pub automatic: bool,
    /// The interface that it is bound to, or 0.
    pub device: u32,
    pub mark: u32,
    pub priority: u32,
    pub tos: u8,
    pub traffic_class: u8,
    pub v6only: bool,
    /// `struct inet_diag_sockopt`'s first byte (`traits`).
    pub options: u8,
    pub rcvbuf: u32,
    pub sndbuf: u32,
    /// What came and found no room.
    pub drops: u32,
    /// A raw socket's protocol.
    pub protocol: u8,
}

// The bits of `Traits::options`.
pub const RECVERR: u8 = 1;
pub const CONNECTION: u8 = 2;
pub const WHOLE_PACKETS: u8 = 8;
pub const MULTICAST_LOOP: u8 = 16;
pub const TRANSPARENT: u8 = 32;
pub const MULTICAST_ALL: u8 = 64;

/// sock_diag(7) has 32 bits for an inode, and 0 is none.
fn inode(ino: u64) -> u32 {
    u32::try_from(ino).unwrap_or(0)
}

fn bytes(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// `SK_MEMINFO_*`: what a socket's queues hold, and what they may.
fn memory(m: &mut Writer, kind: u16, rx: usize, rcvbuf: u32, tx: usize, sndbuf: u32, drops: u32) {
    let (rx, tx) = (bytes(rx), bytes(tx));
    m.attribute(kind, [rx, rcvbuf, tx, sndbuf, 0, tx, 0, 0, drops].map(u32::to_ne_bytes).as_flattened());
}

impl Answer {
    /// One IP socket as `struct inet_diag_msg`, with what `wanted` asks for. `own` is
    /// what its socket tells, or None where a program has none any more or not yet, and
    /// `info` what its connection tells.
    pub fn inet(
        &mut self,
        request: &Request,
        wanted: &InetWanted,
        row: &Inet,
        own: Option<&Traits>,
        info: Option<&[u8]>,
        privileged: bool,
    ) {
        const TIME_WAIT: u8 = 6;
        const CLOSED: u8 = 7;
        const PROBE_TIMER: u8 = 4;
        let blank = Traits::default();
        let (known, own) = (own.is_some(), own.unwrap_or(&blank));
        let retries = if row.timer == PROBE_TIMER { row.probes } else { row.retries };
        let address = |(ip, _): (Ip, u16)| if wanted.v6 {
            ip.as_v6()
        } else {
            let mut bytes = [0; 16];
            bytes[..4].copy_from_slice(&ip.v4_part());
            bytes
        };
        self.message(request, BY_FAMILY, 0, |m| {
            m.put(&[if wanted.v6 { AF_INET6 } else { AF_INET }, row.state, row.timer, retries.min(255) as u8]);
            m.put(&row.local.1.to_be_bytes());
            m.put(&row.peer.1.to_be_bytes());
            m.put(&address(row.local));
            m.put(&address(row.peer));
            m.put(&own.device.to_ne_bytes());
            // The inode is the number that names the socket, too.
            m.put(&own.ino.to_ne_bytes());
            // The table's clock has 100 ticks a second.
            let waits = row.ticks.saturating_mul(10) as u32;
            for number in [waits, bytes(row.rx), bytes(row.tx), own.uid, inode(own.ino)] {
                m.put(&number.to_ne_bytes());
            }
            if row.state == TIME_WAIT && !known {
                return;
            }
            m.attribute(SHUTDOWN, &[row.shut]);
            if known {
                if wanted.asks(TOS) {
                    m.attribute(TOS, &[own.tos]);
                }
                if wanted.v6 {
                    if wanted.asks(TRAFFIC_CLASS) {
                        m.attribute(TRAFFIC_CLASS, &[own.traffic_class]);
                    }
                    // It says nothing of one that has a peer.
                    if matches!(row.state, CLOSED | LISTEN) {
                        m.attribute(V6_ONLY, &[own.v6only.into()]);
                    }
                }
                if privileged {
                    m.number(MARK, own.mark);
                }
                if wanted.asks(TRAFFIC_CLASS) {
                    m.number(CLASS_ID, own.priority);
                }
                m.attribute(OPTIONS, &[own.options, 0]);
                // A listener's row counts connections.
                let (rx, tx) = if row.state == LISTEN { (0, 0) } else { (row.rx, row.tx) };
                if wanted.asks(MEMORY) {
                    m.attribute(MEMORY, [bytes(rx), bytes(tx), 0, bytes(tx)].map(u32::to_ne_bytes).as_flattened());
                }
                if wanted.asks(SOCKET_MEMORY) {
                    memory(m, SOCKET_MEMORY, rx, own.rcvbuf, tx, own.sndbuf, own.drops);
                }
            }
            if let Some(info) = info {
                if wanted.asks(INFO) {
                    m.attribute(INFO, info);
                }
                if wanted.asks(CONGESTION_CONTROL) {
                    m.text(CONGESTION_CONTROL, CUBIC);
                }
            }
            if matches!(wanted.protocol, Protocol::Raw(_)) {
                m.attribute(RAW_PROTOCOL, &[own.protocol]);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// The filter of a request

/// The codes of a filter's steps (`INET_DIAG_BC_*`).
mod code {
    pub const NOP: u8 = 0;
    pub const JUMP: u8 = 1;
    pub const LOCAL_PORT_FROM: u8 = 2;
    pub const LOCAL_PORT_TO: u8 = 3;
    pub const PEER_PORT_FROM: u8 = 4;
    pub const PEER_PORT_TO: u8 = 5;
    pub const AUTOMATIC: u8 = 6;
    pub const LOCAL_HOST: u8 = 7;
    pub const PEER_HOST: u8 = 8;
    pub const DEVICE: u8 = 9;
    pub const MARK: u8 = 10;
    pub const LOCAL_PORT: u8 = 11;
    pub const PEER_PORT: u8 = 12;
    pub const GROUP: u8 = 13;
}

/// A program that says of each socket whether it is wanted (INET_DIAG_REQ_BYTECODE):
/// steps of a code, its own length, and how far on to go when its test fails, with
/// what it compares after that. A socket that gets to the end is wanted, and one that
/// goes four bytes past it is not.
///
/// It was checked, so each step is whole and leads to another one further on, or to
/// an end. A run takes no more steps than the program has.
#[derive(Debug)]
pub struct Filter(Vec<u8>);

/// One step: its code, its length, and how far on it is to where a test that fails
/// leads.
type Step = (u8, usize, usize);

const STEP: usize = 4;

fn step(program: &[u8], at: usize) -> Option<Step> {
    let &[code, yes, a, b] = program.get(at..)?.first_chunk()?;
    Some((code, yes.into(), u16::from_ne_bytes([a, b]).into()))
}

impl Filter {
    pub fn check(program: &[u8], privileged: bool) -> Result<Self, Refusal> {
        let wrong = malformed("The filter is no program of whole steps that lead on");
        if program.is_empty() {
            return Err(wrong);
        }
        // A bit for each four bytes that a step starts at.
        let mut starts: Vec<u64> = Vec::new();
        let words = program.len() / (STEP * 64) + 1;
        starts.try_reserve_exact(words).map_err(|_| ENOMEM)?;
        starts.resize(words, 0);
        let mut at = 0;
        while at < program.len() {
            let (code, len, _) = step(program, at).ok_or(wrong)?;
            let whole = program.get(at..at + len).filter(|_| len >= STEP && len % STEP == 0).ok_or(wrong)?;
            Self::check_step(code, whole).ok_or(wrong)?;
            if code == code::MARK && !privileged {
                return Err(EPERM.into());
            }
            starts[at / (STEP * 64)] |= 1 << (at / STEP % 64);
            at += len;
        }
        let mut at = 0;
        while let Some((code, len, no)) = step(program, at) {
            let to = at + no;
            let is_end = to == program.len() || to == program.len() + STEP;
            let is_start = || to < program.len() && starts[to / (STEP * 64)] >> (to / STEP % 64) & 1 != 0;
            if code != code::NOP && (no < STEP || no % STEP != 0 || !is_end && !is_start()) {
                return Err(wrong);
            }
            at += len;
        }
        let mut kept = Vec::new();
        kept.try_reserve_exact(program.len()).map_err(|_| ENOMEM)?;
        kept.extend_from_slice(program);
        Ok(Self(kept))
    }

    /// Whether a step with this code has all that it compares.
    fn check_step(code: u8, whole: &[u8]) -> Option<()> {
        let more = match code {
            code::NOP | code::JUMP | code::AUTOMATIC => 0,
            code::LOCAL_PORT_FROM..=code::PEER_PORT_TO | code::LOCAL_PORT | code::PEER_PORT | code::DEVICE => 4,
            code::MARK | code::GROUP => 8,
            code::LOCAL_HOST | code::PEER_HOST => {
                let (bits, address) = match *whole.get(STEP)? {
                    0 => (0, 0),
                    AF_INET => (32, 4),
                    AF_INET6 => (128, 16),
                    _ => return None,
                };
                if whole[STEP + 1..].first()? > &bits {
                    return None;
                }
                8 + address
            }
            _ => return None,
        };
        (whole.len() >= STEP + more).then_some(())
    }

    pub fn takes(&self, v6: bool, row: &Inet, own: Option<&Traits>) -> bool {
        let program = &self.0[..];
        let (device, mark) = own.map_or((0, 0), |own| (own.device, own.mark));
        let mut at = 0;
        while let Some((code, yes, no)) = step(program, at) {
            let given = &program[at + STEP..at + yes];
            // A port to compare with is where another step has how far on it leads.
            let port = || given.get(2..4).map_or(0, |two| u16::from_ne_bytes([two[0], two[1]]));
            let passes = match code {
                code::NOP => true,
                code::JUMP => false,
                code::LOCAL_PORT_FROM => row.local.1 >= port(),
                code::LOCAL_PORT_TO => row.local.1 <= port(),
                code::PEER_PORT_FROM => row.peer.1 >= port(),
                code::PEER_PORT_TO => row.peer.1 <= port(),
                code::LOCAL_PORT => row.local.1 == port(),
                code::PEER_PORT => row.peer.1 == port(),
                // One that no program has any more, or not yet, did not choose its port.
                code::AUTOMATIC => own.is_none_or(|own| own.automatic),
                code::LOCAL_HOST => is_of(given, v6, row.local),
                code::PEER_HOST => is_of(given, v6, row.peer),
                code::DEVICE => word(given, 0) == device,
                code::MARK => mark & word(given, 4) == word(given, 0),
                // No socket is in a control group.
                _ => false,
            };
            at += if passes { yes } else { no };
        }
        at == program.len()
    }
}

/// Whether `end`, of a socket of IPv6 if `v6`, is of the network and at the port in
/// `given` (`struct inet_diag_hostcond`).
fn is_of(given: &[u8], v6: bool, (ip, port): (Ip, u16)) -> bool {
    let (family, bits, wanted) = (given[0], given[1], word(given, 4) as i32);
    if wanted != -1 && wanted != i32::from(port) {
        return false;
    }
    let begins = |address: &[u8]| {
        let (whole, rest) = (usize::from(bits / 8), bits % 8);
        let network = &given[8..];
        address[..whole] == network[..whole] && (rest == 0 || (address[whole] ^ network[whole]) >> (8 - rest) == 0)
    };
    match family {
        AF_INET => ip.as_v4().or((!v6).then(|| ip.v4_part())).is_some_and(|address| begins(&address)),
        AF_INET6 => v6 && begins(&ip.as_v6()),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// UNIX sockets

/// `struct unix_diag_req`.
#[derive(Clone, Copy, Debug)]
pub struct UnixWanted {
    pub states: u32,
    /// The inode of one socket, in a request that is for one.
    pub ino: u64,
    show: u32,
    pub cookie: Option<u64>,
}

impl UnixWanted {
    const LEN: usize = 24;
    const NAME: u32 = 1;
    const PLACE: u32 = 2;
    const PEER: u32 = 4;
    const WAITING: u32 = 8;
    const QUEUES: u32 = 16;
    const MEMORY: u32 = 32;
    const USER: u32 = 64;

    fn shows(&self, what: u32) -> bool {
        self.show & what != 0
    }

    pub fn shows_waiting(&self) -> bool {
        self.shows(Self::WAITING)
    }
}

/// A UNIX socket, as a list has it.
#[derive(Debug, Default)]
pub struct UnixRow {
    pub kind: u8,
    /// 10 for one that listens, 1 for one that has a peer, and 7 for another.
    pub state: u8,
    /// None for the end that waits to be accepted, which no program has yet.
    pub ino: Option<u64>,
    /// Its name as unix(7) writes it in an address: a path with its NUL, or a NUL with
    /// an abstract one.
    pub name: Vec<u8>,
    /// The device, as stat(2) has it, and the inode of its path.
    pub place: Option<(u64, u64)>,
    /// The inode of its peer: 0 for one that is gone or not accepted yet.
    pub peer: Option<u64>,
    /// The sockets that wait to be accepted, by their peers' inodes.
    pub waiting: Option<Vec<u32>>,
    /// Bytes to receive and bytes sent that wait, or how many connections wait and how
    /// many may.
    pub queues: (usize, usize),
    /// What the queues hold in all.
    pub held: (usize, usize),
    pub buffers: (u32, u32),
    pub shut: u8,
    pub uid: u32,
}

/// The device number of a path's socket, as the kernel has it: 12 bits for the major
/// and 20 for the minor number, where stat(2) has the minor number in two parts.
fn device(stat: u64) -> u32 {
    let (major, minor) = (stat >> 8 & 0xfff, stat & 0xff | stat >> 12 & 0xf_ff00);
    (major << 20 | minor) as u32
}

impl Answer {
    /// One UNIX socket as `struct unix_diag_msg`, with what `wanted` shows.
    pub fn unix(&mut self, request: &Request, wanted: &UnixWanted, row: &UnixRow) {
        self.message(request, BY_FAMILY, 0, |m| {
            m.put(&[AF_UNIX, row.kind, row.state, 0]);
            m.put(&inode(row.ino.unwrap_or(0)).to_ne_bytes());
            m.put(&row.ino.unwrap_or(0).to_ne_bytes());
            if wanted.shows(UnixWanted::NAME) && !row.name.is_empty() {
                m.attribute(0, &row.name);
            }
            if let Some((on, ino)) = row.place.filter(|_| wanted.shows(UnixWanted::PLACE)) {
                m.attribute(1, [inode(ino), device(on)].map(u32::to_ne_bytes).as_flattened());
            }
            if let Some(peer) = row.peer.filter(|_| wanted.shows(UnixWanted::PEER)) {
                m.number(2, inode(peer));
            }
            if let Some(waiting) = &row.waiting {
                m.nested(3, |m| waiting.iter().for_each(|ino| m.put(&ino.to_ne_bytes())));
            }
            if wanted.shows(UnixWanted::QUEUES) {
                m.attribute(4, [bytes(row.queues.0), bytes(row.queues.1)].map(u32::to_ne_bytes).as_flattened());
            }
            if wanted.shows(UnixWanted::MEMORY) {
                memory(m, 5, row.held.0, row.buffers.0, row.held.1, row.buffers.1, 0);
            }
            m.attribute(6, &[row.shut]);
            if wanted.shows(UnixWanted::USER) {
                m.number(7, row.uid);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Packet sockets

/// `struct packet_diag_req`.
#[derive(Clone, Copy, Debug)]
pub struct PacketWanted {
    show: u32,
}

impl PacketWanted {
    const LEN: usize = 20;
    const INFO: u32 = 1;
    const MEMBERSHIPS: u32 = 2;
    const MEMORY: u32 = 16;
    const FILTER: u32 = 32;
}

/// What a packet socket asks of an interface (`struct packet_mreq`).
#[derive(Clone, Copy, Debug)]
pub struct Membership {
    pub index: u32,
    /// How often it asked.
    pub count: u32,
    pub kind: u16,
    pub len: u16,
    pub address: [u8; 8],
}

#[derive(Debug, Default)]
pub struct PacketRow {
    pub kind: u8,
    pub protocol: u16,
    pub ino: u64,
    pub index: u32,
    /// Whether frames come to it now.
    pub running: bool,
    pub uid: u32,
    pub rx: usize,
    pub buffers: (u32, u32),
    pub memberships: Vec<Membership>,
    /// The program of its filter, as `struct sock_filter`s.
    pub filter: Option<Vec<u8>>,
}

impl Answer {
    /// One packet socket as `struct packet_diag_msg`, with what `wanted` shows. What
    /// its filter is is for the privileged: the others have an empty one in its place.
    pub fn packet(&mut self, request: &Request, wanted: &PacketWanted, row: &PacketRow, privileged: bool) {
        let shows = |what: u32| wanted.show & what != 0;
        self.message(request, BY_FAMILY, 0, |m| {
            m.put(&[AF_PACKET, row.kind]);
            m.put(&row.protocol.to_ne_bytes());
            m.put(&inode(row.ino).to_ne_bytes());
            m.put(&row.ino.to_ne_bytes());
            if shows(PacketWanted::INFO) {
                // The version of the rings is the first one, and no option is set.
                m.attribute(0, [row.index, 0, 0, 0, 0, row.running.into()].map(u32::to_ne_bytes).as_flattened());
                m.number(5, row.uid);
            }
            if shows(PacketWanted::MEMBERSHIPS) {
                m.nested(1, |m| {
                    for one in &row.memberships {
                        m.put(&one.index.to_ne_bytes());
                        m.put(&one.count.to_ne_bytes());
                        m.put(&one.kind.to_ne_bytes());
                        m.put(&one.len.to_ne_bytes());
                        let mut address = [0; 32];
                        address[..8].copy_from_slice(&one.address);
                        m.put(&address);
                    }
                });
            }
            if shows(PacketWanted::MEMORY) {
                memory(m, 6, row.rx, row.buffers.0, 0, row.buffers.1, 0);
            }
            if shows(PacketWanted::FILTER) {
                if !privileged {
                    m.attribute(7, &[]);
                } else if let Some(program) = &row.filter {
                    m.attribute(7, program);
                }
            }
        });
    }
}
