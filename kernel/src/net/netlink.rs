//! netlink(7)'s messages, and what rtnetlink(7) has in them: links, addresses,
//! routes, and neighbors. The numbers and layouts are the published ABI, as the
//! libc crate and the kernel's netlink specifications list them.
//!
//! This file reads and writes them and changes nothing; `rtnetlink.rs` carries
//! the requests out. A request with something this host does not do is refused
//! in words, not carried out in part.

use alloc::vec::Vec;

use super::bonding::{Change, Shown};
use super::interface::{self, Kind, Link, Name, Rule, Tunnel, WhichRule, IFNAMSIZ};
use super::ip::Ip;
use super::ipv6;
use super::link_layer::{ARPHRD_ETHER, ARPHRD_LOOPBACK, ARPHRD_NONE};
use super::router6::BY_ROUTER;
use crate::syscall::errno::{EINVAL, ENOBUFS, EOPNOTSUPP};

pub const AF_INET: u8 = 2;
pub const AF_INET6: u8 = 10;

// Kinds of messages.
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
/// The first kind that is not netlink(7)'s own.
const NLMSG_MIN_TYPE: u16 = 16;
pub const NEW_LINK: u16 = 16;
pub const DELETE_LINK: u16 = 17;
pub const GET_LINK: u16 = 18;
pub const SET_LINK: u16 = 19;
pub const NEW_ADDRESS: u16 = 20;
pub const DELETE_ADDRESS: u16 = 21;
pub const GET_ADDRESS: u16 = 22;
pub const NEW_ROUTE: u16 = 24;
pub const DELETE_ROUTE: u16 = 25;
pub const GET_ROUTE: u16 = 26;
pub const NEW_NEIGHBOR: u16 = 28;
pub const DELETE_NEIGHBOR: u16 = 29;
pub const GET_NEIGHBOR: u16 = 30;
pub const NEW_RULE: u16 = 32;
pub const DELETE_RULE: u16 = 33;
pub const GET_RULE: u16 = 34;
const NEW_STATISTICS: u16 = 92;
pub const GET_STATISTICS: u16 = 94;

// Flags of a request, and of an answer.
const REQUEST: u16 = 0x1;
const MULTI: u16 = 0x2;
const ACK: u16 = 0x4;
const DUMP: u16 = 0x300;
pub const REPLACE: u16 = 0x100;
pub const EXCLUSIVE: u16 = 0x200;
pub const CREATE: u16 = 0x400;
const CAPPED: u16 = 0x100;
const ACK_TLVS: u16 = 0x200;

/// `struct nlmsghdr`.
const HEADER: usize = 16;
/// An attribute's length and kind.
const ATTRIBUTE: usize = 4;
/// The attribute of a refusal that has its words.
const REFUSAL_TEXT: u16 = 1;
/// The datagrams of an answer have no more than this, unless one message does,
/// so that a reader with a page to read into loses none.
const DATAGRAM: usize = 4096;

/// rtnetlink(7)'s groups (`enum rtnetlink_groups`), by their numbers. A socket
/// may join the others up to `GROUPS`, which are of things this host does not
/// have, or does not tell of.
const GROUP_LINK: u32 = 1;
const GROUP_NEIGHBOR: u32 = 3;
const GROUP_IPV4_ADDRESS: u32 = 5;
const GROUP_IPV4_ROUTE: u32 = 7;
const GROUP_IPV4_RULE: u32 = 8;
const GROUP_IPV6_ADDRESS: u32 = 9;
const GROUP_IPV6_ROUTE: u32 = 11;
pub const GROUPS: u32 = 39;

fn aligned(len: usize) -> usize {
    len.next_multiple_of(4)
}

fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([bytes[at], bytes[at + 1]])
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Why a request is refused: an errno, and words when there are any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub errno: i32,
    pub why: &'static str,
}

impl From<i32> for Refusal {
    fn from(errno: i32) -> Self {
        Self { errno, why: "" }
    }
}

/// The refusal of something this host does not do.
pub fn unsupported(why: &'static str) -> Refusal {
    Refusal { errno: EOPNOTSUPP, why }
}

pub(super) fn malformed(why: &'static str) -> Refusal {
    Refusal { errno: EINVAL, why }
}

/// One message to the kernel.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub kind: u16,
    pub flags: u16,
    sequence: u32,
    whole: &'a [u8],
    /// It asks for something, and changes nothing.
    lists: bool,
}

impl<'a> Request<'a> {
    pub fn body(&self) -> &'a [u8] {
        &self.whole[HEADER..]
    }

    /// Whether it asks for all there is of its kind. A change has flags of its
    /// own with the same numbers.
    pub fn dumps(&self) -> bool {
        self.lists() && self.flags & DUMP != 0
    }

    /// Whether it asks for something, and changes nothing.
    pub fn lists(&self) -> bool {
        self.lists
    }
}

/// The requests in `data`, a datagram to the kernel. One with a length that
/// cannot be ends them, and what is no request is passed over.
pub fn requests(data: &[u8]) -> impl Iterator<Item = Request<'_>> {
    let mut rest = data;
    let next = move || {
        let len = word(rest.get(..HEADER)?, 0) as usize;
        let whole = rest.get(..len).filter(|whole| whole.len() >= HEADER)?;
        let kind = half(rest, 4);
        let lists = kind & 3 == GET_LINK & 3;
        let request = Request { kind, flags: half(rest, 6), sequence: word(rest, 8), whole, lists };
        rest = rest.get(aligned(len)..).unwrap_or(&[]);
        Some(request)
    };
    core::iter::from_fn(next).filter(|request| request.flags & REQUEST != 0 && request.kind >= NLMSG_MIN_TYPE)
}

/// The requests of a socket whose protocol has nothing to change.
pub fn queries(data: &[u8]) -> impl Iterator<Item = Request<'_>> {
    requests(data).map(|request| Request { lists: true, ..request })
}

/// The requests of a socket whose protocol tells by `reads` which of them only ask.
pub fn requests_by(data: &[u8], reads: impl Fn(&Request) -> bool) -> impl Iterator<Item = Request<'_>> {
    requests(data).map(move |request| Request { lists: reads(&request), ..request })
}

/// What a message from here is about: a request, or a change.
#[derive(Clone, Copy)]
pub struct To {
    sequence: u32,
    flags: u16,
    /// Of something that is gone.
    deleted: bool,
}

impl To {
    /// Who hears of a change that nobody here asked for.
    pub(super) const EVERYONE: Self = Self { sequence: 0, flags: 0, deleted: false };
}

impl From<&Request<'_>> for To {
    fn from(request: &Request) -> Self {
        Self { sequence: request.sequence, flags: if request.dumps() { MULTI } else { 0 }, deleted: false }
    }
}

/// The attributes after a message's own header.
#[derive(Clone, Copy, Debug)]
pub(super) struct Attributes<'a>(&'a [u8]);

impl<'a> Attributes<'a> {
    /// A message's first `header` bytes, and its attributes. EINVAL if one is
    /// cut.
    pub(super) fn after(body: &'a [u8], header: usize) -> Result<(&'a [u8], Self), Refusal> {
        let (fixed, rest) = body.split_at_checked(header).ok_or(malformed("The message is cut short"))?;
        let attributes = Self(rest);
        let read: usize = attributes.iter().map(|(_, data)| aligned(ATTRIBUTE + data.len())).sum();
        // Fewer bytes than an attribute's header are padding.
        if rest.len() >= read + ATTRIBUTE {
            return Err(malformed("An attribute has an invalid length"));
        }
        Ok((fixed, attributes))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (u16, &'a [u8])> {
        let mut rest = self.0;
        core::iter::from_fn(move || {
            let len = usize::from(half(rest.get(..ATTRIBUTE)?, 0));
            // The top bits say that it holds others, or is in network order.
            let kind = half(rest, 2) & 0x3fff;
            let data = rest.get(ATTRIBUTE..len)?;
            rest = rest.get(aligned(len)..).unwrap_or(&[]);
            Some((kind, data))
        })
    }

    pub(super) fn get(&self, wanted: u16) -> Option<&'a [u8]> {
        self.iter().find(|(kind, _)| *kind == wanted).map(|(_, data)| data)
    }

    /// The attributes in one that may be left out.
    pub(super) fn nest(&self, kind: u16) -> Result<Option<Self>, Refusal> {
        self.get(kind).map(|data| Self::after(data, 0).map(|(_, inner)| inner)).transpose()
    }

    /// The byte of an attribute that may be left out.
    pub(super) fn byte(&self, kind: u16) -> Result<Option<u8>, Refusal> {
        let Some(data) = self.get(kind) else { return Ok(None) };
        data.first().copied().map(Some).ok_or(malformed("A number is cut short"))
    }

    /// The 32-bit number of an attribute that may be left out.
    pub(super) fn number(&self, kind: u16) -> Result<Option<u32>, Refusal> {
        let Some(data) = self.get(kind) else { return Ok(None) };
        let bytes = data.first_chunk::<4>().ok_or(malformed("A number is cut short"))?;
        Ok(Some(u32::from_ne_bytes(*bytes)))
    }

    /// The address of `family` in an attribute that may be left out.
    fn address(&self, kind: u16, family: u8) -> Result<Option<Ip>, Refusal> {
        self.get(kind).map(|data| address(data, family)).transpose()
    }

    /// The interface name in an attribute that may be left out.
    pub(super) fn name(&self, kind: u16) -> Result<Option<Name>, Refusal> {
        let Some(data) = self.get(kind) else { return Ok(None) };
        let text = data.split(|&byte| byte == 0).next().unwrap_or(&[]);
        let mut name = [0; IFNAMSIZ];
        // Its last byte is the NUL that ends it.
        name[..IFNAMSIZ - 1]
            .get_mut(..text.len())
            .ok_or(malformed("An interface name is too long"))?
            .copy_from_slice(text);
        Ok(Some(name))
    }

    /// Refuse an attribute outside `known`, as one this host does not act on.
    pub(super) fn only(&self, known: &[u16], why: &'static str) -> Result<(), Refusal> {
        if self.iter().all(|(kind, _)| known.contains(&kind)) { Ok(()) } else { Err(unsupported(why)) }
    }
}

fn address(data: &[u8], family: u8) -> Result<Ip, Refusal> {
    let wrong = malformed("An address does not have its family's length");
    match family {
        AF_INET => <[u8; 4]>::try_from(data).map(Ip::from).map_err(|_| wrong),
        AF_INET6 => {
            let addr = ipv6::Addr::try_from(data).map_err(|_| wrong)?;
            // `Ip` has IPv4's addresses there.
            if ipv6::is_v4_mapped(&addr) {
                return Err(malformed("An IPv4-mapped address is no address of a link's"));
            }
            Ok(addr.into())
        }
        _ => Err(unsupported("The address family has no addresses here")),
    }
}

fn hardware(data: &[u8]) -> Result<[u8; 6], Refusal> {
    data.try_into().map_err(|_| malformed("A hardware address has 6 bytes"))
}

/// An address's bytes, and its family.
fn octets(ip: &Ip) -> ([u8; 16], usize, u8) {
    let mut bytes = ip.as_v6();
    match ip.as_v4() {
        Some(four) => {
            bytes[..4].copy_from_slice(&four);
            (bytes, 4, AF_INET)
        }
        None => (bytes, 16, AF_INET6),
    }
}

/// How many bits an address of the same family has.
pub fn bits(ip: &Ip) -> u8 {
    if ip.is_v4() { 32 } else { 128 }
}

// ---------------------------------------------------------------------------
// Answers

/// The datagrams that answer requests. Without memory or room for one, there is
/// none.
pub struct Answer {
    port: u32,
    ready: Vec<Vec<u8>>,
    open: Vec<u8>,
    /// What each of them may have.
    datagram: usize,
    /// How many bytes more they may have.
    room: usize,
    failed: bool,
}

/// One message, or a part of it.
pub(super) struct Writer {
    bytes: Vec<u8>,
    failed: bool,
}

impl Writer {
    pub(super) fn put(&mut self, bytes: &[u8]) {
        if self.failed || self.bytes.try_reserve(bytes.len()).is_err() {
            self.failed = true;
        } else {
            self.bytes.extend_from_slice(bytes);
        }
    }

    pub(super) fn attribute(&mut self, kind: u16, data: &[u8]) {
        self.put(&((ATTRIBUTE + data.len()) as u16).to_ne_bytes());
        self.put(&kind.to_ne_bytes());
        self.put(data);
        self.put(&[0; 3][..aligned(data.len()) - data.len()]);
    }

    pub(super) fn number(&mut self, kind: u16, value: u32) {
        self.attribute(kind, &value.to_ne_bytes());
    }

    /// An attribute of those that `write` puts.
    pub(super) fn nested(&mut self, kind: u16, write: impl FnOnce(&mut Self)) {
        let start = self.bytes.len();
        self.attribute(kind, &[]);
        write(self);
        if !self.failed {
            let len = (self.bytes.len() - start) as u16;
            self.bytes[start..start + 2].copy_from_slice(&len.to_ne_bytes());
        }
    }

    fn ip(&mut self, kind: u16, ip: &Ip) {
        let (bytes, len, _) = octets(ip);
        self.attribute(kind, &bytes[..len]);
    }

    /// Text, with the NUL that ends it.
    pub(super) fn text(&mut self, kind: u16, text: &[u8]) {
        self.put(&((ATTRIBUTE + text.len() + 1) as u16).to_ne_bytes());
        self.put(&kind.to_ne_bytes());
        self.put(text);
        self.put(&[0; 4][..aligned(text.len() + 1) - text.len()]);
    }
}

/// What a socket asked for with SOL_NETLINK's options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// A refusal has the request's header alone, and not all of it.
    pub cap_ack: bool,
    /// A refusal has words.
    pub ext_ack: bool,
}

impl Answer {
    /// To the socket with this port.
    pub fn new(port: u32, room: usize) -> Self {
        Self { port, ready: Vec::new(), open: Vec::new(), datagram: DATAGRAM, room, failed: false }
    }

    /// For the next part of a list (`full`), in a datagram of `datagram` bytes or less.
    pub(super) fn part(port: u32, datagram: usize) -> Self {
        Self { datagram, ..Self::new(port, usize::MAX) }
    }

    /// The datagram of a part, once a message did not fit, which is not in it then.
    pub(super) fn full(&mut self) -> Result<Option<Vec<u8>>, i32> {
        if self.failed {
            return Err(ENOBUFS);
        }
        Ok((!self.ready.is_empty()).then(|| self.ready.swap_remove(0)))
    }

    /// Whether a datagram of the usual size still fits.
    pub(super) fn has_room(&self) -> bool {
        !self.failed && self.room >= DATAGRAM
    }

    /// Put a whole datagram after the others.
    pub(super) fn push(&mut self, datagram: Vec<u8>) {
        self.close();
        self.room = self.room.saturating_sub(datagram.len());
        self.failed |= self.ready.try_reserve(1).is_err();
        if !self.failed {
            self.ready.push(datagram);
        }
    }

    /// The end of a list.
    pub(super) fn done(&mut self, to: impl Into<To>) {
        self.message(to, NLMSG_DONE, 0, |m| m.put(&[0; 4]));
    }

    /// Whether the answers are lost, and no more are worth making.
    pub fn failed(&self) -> bool {
        self.failed
    }

    pub(super) fn message(&mut self, to: impl Into<To>, kind: u16, flags: u16, write: impl FnOnce(&mut Writer)) {
        let mut message = Writer { bytes: Vec::new(), failed: self.failed };
        let to = to.into();
        // The kinds that remove follow the ones that add.
        let (kind, flags) = (kind + u16::from(to.deleted), flags | to.flags);
        for part in [&[0; 4][..], &kind.to_ne_bytes(), &flags.to_ne_bytes(), &to.sequence.to_ne_bytes()] {
            message.put(part);
        }
        message.put(&self.port.to_ne_bytes());
        write(&mut message);
        let Writer { mut bytes, failed } = message;
        self.failed = failed || bytes.len() > self.room;
        if self.failed {
            return;
        }
        self.room -= bytes.len();
        let len = bytes.len() as u32;
        bytes[..4].copy_from_slice(&len.to_ne_bytes());
        if !self.open.is_empty() && self.open.len() + bytes.len() > self.datagram {
            self.close();
        }
        if self.open.is_empty() {
            self.open = bytes;
        } else if self.open.try_reserve(bytes.len()).is_ok() {
            self.open.extend_from_slice(&bytes);
        } else {
            self.failed = true;
        }
    }

    fn close(&mut self) {
        if !self.open.is_empty() {
            if self.ready.try_reserve(1).is_ok() {
                self.ready.push(core::mem::take(&mut self.open));
            } else {
                self.failed = true;
            }
        }
    }

    /// End the answer to `request`: a list with its end, and anything else with
    /// what became of it, when it failed or asked for that.
    pub fn end(&mut self, request: &Request, result: Result<(), Refusal>, options: Options) {
        let refusal = match result {
            Ok(()) if request.dumps() => return self.done(request),
            Ok(()) if request.flags & ACK == 0 => return,
            Ok(()) => Refusal::from(0),
            Err(refusal) => refusal,
        };
        let capped = refusal.errno == 0 || options.cap_ack;
        let why = Some(refusal.why).filter(|why| options.ext_ack && !why.is_empty());
        let flags = if capped { CAPPED } else { 0 } | if why.is_some() { ACK_TLVS } else { 0 };
        self.message(request, NLMSG_ERROR, flags, |m| {
            m.put(&(-refusal.errno).to_ne_bytes());
            let quoted = if capped { &request.whole[..HEADER] } else { request.whole };
            m.put(quoted);
            m.put(&[0; 3][..aligned(quoted.len()) - quoted.len()]);
            if let Some(why) = why {
                m.text(REFUSAL_TEXT, why.as_bytes());
            }
        });
    }

    /// The datagrams, in order.
    pub fn finish(mut self) -> Result<Vec<Vec<u8>>, i32> {
        self.close();
        if self.failed { Err(ENOBUFS) } else { Ok(self.ready) }
    }
}

// ---------------------------------------------------------------------------
// Links

/// `struct ifinfomsg`.
const LINK_HEADER: usize = 16;
const IFLA_ADDRESS: u16 = 1;
const IFLA_BROADCAST: u16 = 2;
const IFLA_IFNAME: u16 = 3;
const IFLA_MTU: u16 = 4;
const IFLA_QDISC: u16 = 6;
const IFLA_MASTER: u16 = 10;
const IFLA_TXQLEN: u16 = 13;
const IFLA_OPERSTATE: u16 = 16;
const IFLA_LINKMODE: u16 = 17;
const IFLA_LINKINFO: u16 = 18;
const IFLA_PERM_ADDRESS: u16 = 54;
const IFLA_STATS64: u16 = 23;
const IFLA_GROUP: u16 = 27;
const IFLA_EXT_MASK: u16 = 29;
const IFLA_CARRIER: u16 = 33;
const IFLA_MIN_MTU: u16 = 50;
const IFLA_MAX_MTU: u16 = 51;
const IFLA_ALT_IFNAME: u16 = 53;
/// The bit of IFLA_EXT_MASK that leaves the counters out.
const SKIP_STATISTICS: u32 = 8;

// What IFLA_LINKINFO holds, and what is in its data for a tunnel device
// (`IFLA_TUN_*`).
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const IFLA_INFO_SLAVE_KIND: u16 = 4;
const IFLA_INFO_SLAVE_DATA: u16 = 5;
const IFLA_TUN_OWNER: u16 = 1;
const IFLA_TUN_GROUP: u16 = 2;
const IFLA_TUN_TYPE: u16 = 3;
const IFLA_TUN_PI: u16 = 4;
const IFLA_TUN_VNET_HDR: u16 = 5;
const IFLA_TUN_PERSIST: u16 = 6;
const IFLA_TUN_MULTI_QUEUE: u16 = 7;
/// The kind of link that tunnel devices are, TAPs too.
const TUNNELS: &[u8] = b"tun";
// What is in the data for a bond (`IFLA_BOND_*`), in IFLA_BOND_AD_INFO there, and for a port
// of one (`IFLA_BOND_SLAVE_*`).
const IFLA_BOND_MODE: u16 = 1;
const IFLA_BOND_ACTIVE_SLAVE: u16 = 2;
const IFLA_BOND_MIIMON: u16 = 3;
const IFLA_BOND_UPDELAY: u16 = 4;
const IFLA_BOND_DOWNDELAY: u16 = 5;
const IFLA_BOND_USE_CARRIER: u16 = 6;
const IFLA_BOND_PRIMARY: u16 = 11;
const IFLA_BOND_XMIT_HASH_POLICY: u16 = 14;
const IFLA_BOND_MIN_LINKS: u16 = 18;
const IFLA_BOND_AD_LACP_RATE: u16 = 21;
const IFLA_BOND_AD_SELECT: u16 = 22;
const IFLA_BOND_AD_INFO: u16 = 23;
const IFLA_BOND_AD_LACP_ACTIVE: u16 = 29;
const IFLA_BOND_AD_INFO_AGGREGATOR: u16 = 1;
const IFLA_BOND_AD_INFO_NUM_PORTS: u16 = 2;
const IFLA_BOND_AD_INFO_ACTOR_KEY: u16 = 3;
const IFLA_BOND_AD_INFO_PARTNER_KEY: u16 = 4;
const IFLA_BOND_AD_INFO_PARTNER_MAC: u16 = 5;
const IFLA_BOND_SLAVE_STATE: u16 = 1;
const IFLA_BOND_SLAVE_MII_STATUS: u16 = 2;
const IFLA_BOND_SLAVE_LINK_FAILURE_COUNT: u16 = 3;
const IFLA_BOND_SLAVE_PERM_HWADDR: u16 = 4;
const IFLA_BOND_SLAVE_AD_AGGREGATOR_ID: u16 = 6;
const IFLA_BOND_SLAVE_AD_ACTOR_OPER_PORT_STATE: u16 = 7;
const IFLA_BOND_SLAVE_AD_PARTNER_OPER_PORT_STATE: u16 = 8;
const BONDS: &[u8] = b"bond";

/// What kind of link a request is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    /// It names none.
    Any,
    Tunnel,
    Bond,
    BondPort,
    /// One that this host has not.
    Other,
}

/// As many options of a bond as one request changes.
pub type BondOptions = [Option<Change>; 10];

/// The options in IFLA_INFO_DATA.
fn bond_options(data: &[u8]) -> Result<BondOptions, Refusal> {
    let mut options = [None; 10];
    let mut free = options.iter_mut();
    for (kind, value) in Attributes(data).iter() {
        let number = match *value {
            [byte] => byte.into(),
            [a, b, c, d] => u32::from_ne_bytes([a, b, c, d]),
            _ => return Err(malformed("An option of a bond has a length of its own")),
        };
        // An index is that of a card's port; another's is no port of the bond.
        let port = || match number as i32 {
            0 => Ok(None),
            index => (0..interface::MAX_PORTS as u8)
                .find(|port| Link::Ethernet(*port).index() == index)
                .map(Some)
                .ok_or(malformed("That link is no port of the bond")),
        };
        let option = match kind {
            IFLA_BOND_MODE => Change::Mode(number),
            IFLA_BOND_ACTIVE_SLAVE => Change::Active(port()?),
            IFLA_BOND_MIIMON => Change::Monitor(number),
            IFLA_BOND_UPDELAY => Change::UpDelay(number),
            IFLA_BOND_DOWNDELAY => Change::DownDelay(number),
            IFLA_BOND_PRIMARY => Change::Primary(port()?),
            IFLA_BOND_XMIT_HASH_POLICY => Change::Hash(number),
            IFLA_BOND_MIN_LINKS => Change::LeastLinks(number),
            IFLA_BOND_AD_LACP_RATE => Change::Fast(number),
            IFLA_BOND_AD_SELECT => Change::Select(number),
            // The card's word is all there is, and this end always speaks first.
            IFLA_BOND_USE_CARRIER | IFLA_BOND_AD_LACP_ACTIVE if number == 1 => continue,
            _ => {
                return Err(unsupported(
                    "Only a bond's mode, active_slave, miimon, updelay, downdelay, primary, \
                     xmit_hash_policy, min_links, lacp_rate, and ad_select can be set here",
                ))
            }
        };
        *free.next().ok_or(malformed("An option of a bond is there twice"))? = Some(option);
    }
    Ok(options)
}

/// RFC 2863's states of a link.
pub const OPERATIONAL_UNKNOWN: u8 = 0;
pub const OPERATIONAL_DOWN: u8 = 2;
pub const OPERATIONAL_UP: u8 = 6;

/// A request about a link.
#[derive(Clone, Copy, Debug)]
pub struct LinkRequest {
    /// 0 when it names the link instead.
    pub index: i32,
    /// The name of the link, or its new one.
    pub name: Option<Name>,
    /// The flags of `change` get these values.
    pub flags: u32,
    pub change: u32,
    pub mtu: Option<u32>,
    pub statistics: bool,
    /// Its new hardware address.
    pub mac: Option<[u8; 6]>,
    /// It is about links of this kind, to be made, changed, or listed.
    pub sort: Sort,
    pub options: BondOptions,
    /// The index of the bond that the link is to be a port of, or whose ports are asked for,
    /// and 0 for none.
    pub master: Option<u32>,
}

impl LinkRequest {
    pub fn read(request: &Request) -> Result<Self, Refusal> {
        // Who wants them all may send the family alone, as nft does.
        let body = match request.body() {
            [_, rest @ ..] if request.dumps() && rest.len() < LINK_HEADER - 1 => &[0; LINK_HEADER],
            body => body,
        };
        let (fixed, attributes) = Attributes::after(body, LINK_HEADER)?;
        if matches!(request.kind, NEW_LINK | SET_LINK) {
            attributes.only(
                &[IFLA_IFNAME, IFLA_MTU, IFLA_ADDRESS, IFLA_EXT_MASK, IFLA_MASTER, IFLA_LINKINFO],
                "Only a link's name, its MTU, its address, its bond, and whether it is up can be set here",
            )?;
        }
        let name = match attributes.name(IFLA_IFNAME)? {
            Some(name) => Some(name),
            None => attributes.name(IFLA_ALT_IFNAME)?,
        };
        let shown = attributes.number(IFLA_EXT_MASK)?.unwrap_or(0) & SKIP_STATISTICS == 0;
        let mut options = [None; 10];
        let sort = match attributes.get(IFLA_LINKINFO).map(Attributes) {
            None => Sort::Any,
            Some(info) => {
                let is = |kind, name| info.get(kind).and_then(|kind| kind.split(|&byte| byte == 0).next()) == Some(name);
                if is(IFLA_INFO_KIND, BONDS) {
                    options = bond_options(info.get(IFLA_INFO_DATA).unwrap_or(&[]))?;
                    Sort::Bond
                } else if is(IFLA_INFO_KIND, TUNNELS) {
                    Sort::Tunnel
                } else if is(IFLA_INFO_SLAVE_KIND, BONDS) {
                    Sort::BondPort
                } else {
                    Sort::Other
                }
            }
        };
        let master = attributes.number(IFLA_MASTER)?;
        let mac = attributes.get(IFLA_ADDRESS).map(hardware).transpose()?;
        let (flags, change) = (word(fixed, 8), word(fixed, 12));
        // As Linux did, 0 changes all that `flags` has.
        let change = if change == 0 { flags } else { change };
        let index = word(fixed, 4) as i32;
        let mtu = attributes.number(IFLA_MTU)?;
        Ok(Self { index, name, flags, change, mtu, statistics: shown, mac, sort, options, master })
    }

    /// Whether it asks for `row`, when it asks for more than one.
    pub fn wants(&self, row: &LinkRow) -> bool {
        self.master.is_none_or(|master| master == 0 || row.master as u32 == master)
            && match self.sort {
                Sort::Any => true,
                Sort::Tunnel => row.tunnel.is_some(),
                Sort::Bond => matches!(row.bond, Some(Shown::Bond { .. })),
                Sort::BondPort => matches!(row.bond, Some(Shown::Port { .. })),
                Sort::Other => false,
            }
    }
}

/// A link as it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkRow {
    pub index: i32,
    pub name: Name,
    pub loopback: bool,
    /// It is a tunnel device, with these settings.
    pub tunnel: Option<Tunnel>,
    /// It is a bond, or a port of the one with the index `master`.
    pub bond: Option<Shown>,
    pub master: i32,
    pub flags: u32,
    pub mtu: u32,
    /// The least and the most it can be.
    pub mtu_range: (u32, u32),
    pub mac: [u8; 6],
    /// That of a card itself.
    pub permanent: Option<[u8; 6]>,
    pub carrier: bool,
    pub state: u8,
    /// The first of `struct rtnl_link_stats64`.
    pub statistics: Option<[u64; 18]>,
}

impl LinkRow {
    /// It has no link layer.
    fn bare(&self) -> bool {
        self.tunnel.is_some_and(|tunnel| tunnel.kind == Kind::Tun)
    }

    /// Its ARPHRD_* type.
    pub fn hardware(&self) -> u16 {
        match self.loopback {
            true => ARPHRD_LOOPBACK,
            false if self.bare() => ARPHRD_NONE,
            false => ARPHRD_ETHER,
        }
    }

    /// Its own address in the link layer, and the one of all there.
    pub fn addresses(&self) -> Option<([u8; 6], [u8; 6])> {
        (!self.bare()).then_some((self.mac, [if self.loopback { 0 } else { 0xff }; 6]))
    }

    /// The packets that wait to go. Output goes straight to a card's own ring.
    pub fn queue(&self) -> u32 {
        self.tunnel.map_or(0, |tunnel| tunnel.kind.queue())
    }

    /// `state`, by the name that sysfs has for it.
    pub fn state_name(&self) -> &'static str {
        match self.state {
            OPERATIONAL_UP => "up",
            OPERATIONAL_DOWN => "down",
            _ => "unknown",
        }
    }

    pub fn write(&self, answer: &mut Answer, to: impl Into<To>) {
        answer.message(to, NEW_LINK, 0, |m| {
            m.put(&[0; 2]);
            m.put(&self.hardware().to_ne_bytes());
            for part in [self.index as u32, self.flags, 0] {
                m.put(&part.to_ne_bytes());
            }
            m.text(IFLA_IFNAME, interface::text(&self.name));
            m.number(IFLA_TXQLEN, self.queue());
            m.attribute(IFLA_OPERSTATE, &[self.state]);
            m.attribute(IFLA_LINKMODE, &[0]);
            m.number(IFLA_MTU, self.mtu);
            m.number(IFLA_MIN_MTU, self.mtu_range.0);
            m.number(IFLA_MAX_MTU, self.mtu_range.1);
            m.number(IFLA_GROUP, 0);
            m.attribute(IFLA_CARRIER, &[self.carrier.into()]);
            m.text(IFLA_QDISC, b"noqueue");
            if let Some((own, all)) = self.addresses() {
                m.attribute(IFLA_ADDRESS, &own);
                m.attribute(IFLA_BROADCAST, &all);
            }
            if let Some(mac) = self.permanent {
                m.attribute(IFLA_PERM_ADDRESS, &mac);
            }
            if let Some(tunnel) = &self.tunnel {
                m.nested(IFLA_LINKINFO, |m| tunnel_info(m, tunnel));
            }
            if self.master != 0 {
                m.number(IFLA_MASTER, self.master as u32);
            }
            if let Some(bond) = &self.bond {
                m.nested(IFLA_LINKINFO, |m| bond_info(m, bond));
            }
            if let Some(counts) = &self.statistics {
                m.attribute(IFLA_STATS64, &link_stats(counts));
            }
        });
    }

    /// The same counters, by a request for them alone.
    pub fn write_statistics(&self, answer: &mut Answer, to: impl Into<To>, mask: u32) {
        answer.message(to, NEW_STATISTICS, 0, |m| {
            for part in [0, self.index as u32, mask] {
                m.put(&part.to_ne_bytes());
            }
            if let Some(counts) = self.statistics.as_ref().filter(|_| mask & STATISTICS_OF_LINK != 0) {
                m.attribute(IFLA_STATS_LINK_64, &link_stats(counts));
            }
        });
    }
}

/// `struct if_stats_msg`, the first of what it can ask for, and the attribute that has
/// that.
const STATISTICS_HEADER: usize = 12;
const STATISTICS_OF_LINK: u32 = 1;
const IFLA_STATS_LINK_64: u16 = 1;

/// `struct rtnl_link_stats64`.
fn link_stats(counts: &[u64; 18]) -> [u8; 25 * 8] {
    let mut bytes = [0; 25 * 8];
    for (to, count) in bytes.chunks_mut(8).zip(counts) {
        to.copy_from_slice(&count.to_ne_bytes());
    }
    bytes
}

/// Whose counters a request is for, and which.
pub fn statistics(request: &Request) -> Result<(i32, u32), Refusal> {
    let (fixed, _) = Attributes::after(request.body(), STATISTICS_HEADER)?;
    match (word(fixed, 4) as i32, word(fixed, 8)) {
        (_, 0) => Err(malformed("The request names no counters")),
        asked => Ok(asked),
    }
}

/// What IFLA_LINKINFO tells of a tunnel device.
fn tunnel_info(m: &mut Writer, tunnel: &Tunnel) {
    m.text(IFLA_INFO_KIND, TUNNELS);
    m.nested(IFLA_INFO_DATA, |m| {
        for (kind, id) in [(IFLA_TUN_OWNER, tunnel.owner), (IFLA_TUN_GROUP, tunnel.group)] {
            if let Some(id) = id {
                m.number(kind, id);
            }
        }
        m.attribute(IFLA_TUN_TYPE, &[tunnel.kind.flag() as u8]);
        for (kind, set) in [
            (IFLA_TUN_PI, tunnel.informs),
            (IFLA_TUN_VNET_HDR, false),
            (IFLA_TUN_PERSIST, tunnel.persists),
            (IFLA_TUN_MULTI_QUEUE, false),
        ] {
            m.attribute(kind, &[set.into()]);
        }
    });
}

/// What it tells of a bond, or of a port of one.
fn bond_info(m: &mut Writer, bond: &Shown) {
    let index = |port| Link::Ethernet(port).index() as u32;
    match *bond {
        Shown::Bond { settings, active, group, .. } => {
            m.text(IFLA_INFO_KIND, BONDS);
            m.nested(IFLA_INFO_DATA, |m| {
                for (kind, value) in [
                    (IFLA_BOND_MODE, settings.mode as u8),
                    (IFLA_BOND_USE_CARRIER, 1),
                    (IFLA_BOND_XMIT_HASH_POLICY, settings.hash as u8),
                    (IFLA_BOND_AD_LACP_ACTIVE, 1),
                    (IFLA_BOND_AD_LACP_RATE, settings.fast.into()),
                    (IFLA_BOND_AD_SELECT, settings.select as u8),
                ] {
                    m.attribute(kind, &[value]);
                }
                for (kind, value) in [
                    (IFLA_BOND_ACTIVE_SLAVE, active.map(index)),
                    (IFLA_BOND_MIIMON, Some(settings.monitor)),
                    (IFLA_BOND_UPDELAY, Some(settings.up_delay)),
                    (IFLA_BOND_DOWNDELAY, Some(settings.down_delay)),
                    (IFLA_BOND_PRIMARY, settings.primary.map(index)),
                    (IFLA_BOND_MIN_LINKS, Some(settings.least_links)),
                ] {
                    if let Some(value) = value {
                        m.number(kind, value);
                    }
                }
                let Some((number, ports, group)) = group else { return };
                m.nested(IFLA_BOND_AD_INFO, |m| {
                    for (kind, value) in [
                        (IFLA_BOND_AD_INFO_AGGREGATOR, number),
                        (IFLA_BOND_AD_INFO_NUM_PORTS, ports),
                        (IFLA_BOND_AD_INFO_ACTOR_KEY, group.key),
                        (IFLA_BOND_AD_INFO_PARTNER_KEY, group.partner_key),
                    ] {
                        m.attribute(kind, &value.to_ne_bytes());
                    }
                    m.attribute(IFLA_BOND_AD_INFO_PARTNER_MAC, &group.partner);
                });
            });
        }
        Shown::Port { carries, mii, failures, mac, group } => {
            m.text(IFLA_INFO_SLAVE_KIND, BONDS);
            m.nested(IFLA_INFO_SLAVE_DATA, |m| {
                // BOND_STATE_ACTIVE, or BOND_STATE_BACKUP.
                m.attribute(IFLA_BOND_SLAVE_STATE, &[(!carries).into()]);
                m.attribute(IFLA_BOND_SLAVE_MII_STATUS, &[mii]);
                m.number(IFLA_BOND_SLAVE_LINK_FAILURE_COUNT, failures);
                m.attribute(IFLA_BOND_SLAVE_PERM_HWADDR, &mac);
                let Some((number, actor, partner)) = group else { return };
                m.attribute(IFLA_BOND_SLAVE_AD_AGGREGATOR_ID, &number.to_ne_bytes());
                m.attribute(IFLA_BOND_SLAVE_AD_ACTOR_OPER_PORT_STATE, &[actor]);
                m.attribute(IFLA_BOND_SLAVE_AD_PARTNER_OPER_PORT_STATE, &u16::from(partner).to_ne_bytes());
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Addresses

/// `struct ifaddrmsg`.
const ADDRESS_HEADER: usize = 8;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_LABEL: u16 = 3;
const IFA_BROADCAST: u16 = 4;
const IFA_CACHEINFO: u16 = 6;
const IFA_FLAGS: u16 = 8;
/// Skip the check for a duplicate, and do not make neighbors of the prefix.
pub const IFA_F_NODAD: u32 = 0x02;
pub const IFA_F_NOPREFIXROUTE: u32 = 0x200;
/// The rest that a request asks for: a home address, one used before its check
/// ends, a model of temporary ones, and one that joins a group.
const IFA_F_REFUSED: u32 = 0x04 | 0x10 | 0x100 | 0x400;
/// A time without an end, in seconds.
pub const FOREVER: u32 = u32::MAX;

// rtnetlink(7)'s scopes.
pub const SCOPE_GLOBAL: u8 = 0;
pub const SCOPE_SITE: u8 = 200;
pub const SCOPE_LINK: u8 = 253;
pub const SCOPE_HOST: u8 = 254;

/// The family of a request for a list, 0 for each.
pub fn family(request: &Request) -> u8 {
    request.body().first().copied().unwrap_or(0)
}

/// The interface whose addresses a list is to have, 0 for each.
pub fn address_index(request: &Request) -> i32 {
    request.body().get(4..ADDRESS_HEADER).map_or(0, |bytes| word(bytes, 0) as i32)
}

/// An address to set or to take away.
#[derive(Clone, Copy, Debug)]
pub struct AddressRequest {
    pub index: i32,
    pub ip: Ip,
    /// The other end's address, `ip` itself where there is none. Absent to take away
    /// an IPv4 address whatever that is.
    pub peer: Option<Ip>,
    /// Absent to take away an IPv4 address whatever its prefix is.
    pub prefix: Option<u8>,
    pub scope: u8,
    pub flags: u32,
    pub label: Option<Name>,
    pub broadcast: Option<Ip>,
    /// In seconds.
    pub preferred: u32,
    pub valid: u32,
}

impl AddressRequest {
    pub fn read(request: &Request) -> Result<Self, Refusal> {
        let (fixed, attributes) = Attributes::after(request.body(), ADDRESS_HEADER)?;
        let [family, prefix, flags, scope, ..] = *fixed else { return Err(EINVAL.into()) };
        attributes.only(
            &[IFA_ADDRESS, IFA_LOCAL, IFA_LABEL, IFA_BROADCAST, IFA_CACHEINFO, IFA_FLAGS],
            "An address has no metric, protocol, or anycast address here",
        )?;
        let far = attributes.address(IFA_ADDRESS, family)?;
        let ip = attributes.address(IFA_LOCAL, family)?.or(far).ok_or(malformed("An address is missing"))?;
        if prefix > bits(&ip) {
            return Err(malformed("The prefix is longer than the address"));
        }
        let flags = attributes.number(IFA_FLAGS)?.unwrap_or(flags.into());
        if flags & IFA_F_REFUSED != 0 {
            return Err(unsupported("home, optimistic, mngtmpaddr, and autojoin are not supported"));
        }
        let (preferred, valid) = match attributes.get(IFA_CACHEINFO) {
            None => (FOREVER, FOREVER),
            Some(times) if times.len() >= 8 => (word(times, 0), word(times, 4)),
            Some(_) => return Err(malformed("The lifetimes are cut short")),
        };
        Ok(Self {
            index: word(fixed, 4) as i32,
            ip,
            peer: far,
            prefix: (request.kind == NEW_ADDRESS || far.is_some() || !ip.is_v4()).then_some(prefix),
            scope,
            flags,
            label: attributes.name(IFA_LABEL)?,
            broadcast: attributes.address(IFA_BROADCAST, family)?,
            preferred,
            valid,
        })
    }
}

/// An address as it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressRow {
    pub index: i32,
    pub ip: Ip,
    /// The other end's address, `ip` itself where there is none.
    pub peer: Ip,
    pub prefix: u8,
    pub scope: u8,
    pub flags: u32,
    pub label: Option<Name>,
    pub broadcast: Option<Ip>,
    /// The seconds left.
    pub preferred: u32,
    pub valid: u32,
}

impl AddressRow {
    pub fn write(&self, answer: &mut Answer, to: impl Into<To>) {
        answer.message(to, NEW_ADDRESS, 0, |m| {
            let (_, _, family) = octets(&self.ip);
            m.put(&[family, self.prefix, self.flags as u8, self.scope]);
            m.put(&self.index.to_ne_bytes());
            m.ip(IFA_ADDRESS, &self.peer);
            if self.ip.is_v4() || self.peer != self.ip {
                m.ip(IFA_LOCAL, &self.ip);
            }
            if let Some(broadcast) = &self.broadcast {
                m.ip(IFA_BROADCAST, broadcast);
            }
            if let Some(label) = &self.label {
                m.text(IFA_LABEL, interface::text(label));
            }
            m.number(IFA_FLAGS, self.flags);
            let mut times = [0; 16];
            times[..4].copy_from_slice(&self.preferred.to_ne_bytes());
            times[4..8].copy_from_slice(&self.valid.to_ne_bytes());
            m.attribute(IFA_CACHEINFO, &times);
        });
    }
}

// ---------------------------------------------------------------------------
// Routes

/// `struct rtmsg`.
const ROUTE_HEADER: usize = 12;
const RTA_DST: u16 = 1;
const RTA_SRC: u16 = 2;
const RTA_IIF: u16 = 3;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RTA_PRIORITY: u16 = 6;
const RTA_PREFSRC: u16 = 7;
const RTA_METRICS: u16 = 8;
const RTA_CACHEINFO: u16 = 12;
const RTA_TABLE: u16 = 15;
const RTA_MARK: u16 = 16;
const RTA_PREF: u16 = 20;
const RTA_EXPIRES: u16 = 23;
const RTA_UID: u16 = 25;
const RTA_IP_PROTO: u16 = 27;
const RTA_SPORT: u16 = 28;
const RTA_DPORT: u16 = 29;

// What is in RTA_METRICS: what the path's own MTU does not change, and the MTU.
const RTAX_LOCK: u16 = 1;
const RTAX_MTU: u16 = 2;

/// rtnetlink(7)'s routing tables: the one of routes, and the one of this host's
/// own addresses.
pub const TABLE_MAIN: u32 = interface::MAIN;
pub const TABLE_LOCAL: u32 = interface::LOCAL;

/// The byte for a table whose number may not fit one (`RT_TABLE_COMPAT`).
fn short_table(table: u32) -> u8 {
    u8::try_from(table).unwrap_or(252)
}

// Kinds of routes.
const RTN_UNSPEC: u8 = 0;
pub const RTN_UNICAST: u8 = 1;
pub const RTN_LOCAL: u8 = 2;
pub const RTN_BROADCAST: u8 = 3;
pub const RTN_MULTICAST: u8 = 5;
pub const RTN_UNREACHABLE: u8 = 7;
/// The answer for one destination, not a route of the table.
const RTM_F_CLONED: u32 = 0x200;
/// A gateway to take for a neighbor though no route says so.
const RTNH_F_ONLINK: u32 = 4;

/// A route to set, to take away, or to look up.
#[derive(Clone, Copy, Debug)]
pub struct RouteRequest {
    pub to: Ip,
    pub len: u8,
    /// 0 when it leaves the table out.
    pub table: u32,
    pub protocol: u8,
    /// Whether it is one that refuses its destination. Absent, it may be
    /// either.
    pub refuses: Option<bool>,
    pub gateway: Option<Ip>,
    pub index: Option<i32>,
    pub metric: Option<u32>,
    /// The address to send from.
    pub source: Option<Ip>,
    /// The longest packet, 0 for the link's.
    pub mtu: Option<u32>,
    /// The mark of a packet whose way is looked up.
    pub mark: u32,
    /// In seconds.
    pub expires: Option<u32>,
    /// Whether the gateway counts as a neighbor though no route says so.
    pub on_link: bool,
}

/// The MTU in a route's metrics.
fn route_mtu(metrics: Attributes, least: u32) -> Result<Option<u32>, Refusal> {
    for (kind, data) in metrics.iter() {
        let value = data.first_chunk::<4>().ok_or(malformed("A number is cut short"))?;
        match (kind, u32::from_ne_bytes(*value)) {
            (0 | RTAX_MTU, _) | (RTAX_LOCK, 0) => {}
            (RTAX_LOCK, _) => return Err(unsupported("A route's MTU takes what a router says of the path here")),
            _ => return Err(unsupported("A route has an MTU here, and no other metrics")),
        }
    }
    match metrics.number(RTAX_MTU)? {
        Some(mtu) if mtu != 0 && mtu < least => Err(unsupported("The MTU is less than each link has to take")),
        mtu => Ok(mtu),
    }
}

impl RouteRequest {
    pub fn read(request: &Request) -> Result<Self, Refusal> {
        let (fixed, attributes) = Attributes::after(request.body(), ROUTE_HEADER)?;
        let [family, len, source_len, tos, table, protocol, scope, kind, ..] = *fixed else {
            return Err(EINVAL.into());
        };
        let set = request.kind == NEW_ROUTE;
        let known: &[u16] = match request.kind {
            NEW_ROUTE | DELETE_ROUTE => &[
                RTA_DST, RTA_OIF, RTA_GATEWAY, RTA_PRIORITY, RTA_TABLE, RTA_PREF, RTA_EXPIRES, RTA_CACHEINFO, RTA_PREFSRC,
                RTA_METRICS,
            ],
            // No rule here looks at a packet's user or ports.
            _ => &[RTA_DST, RTA_SRC, RTA_OIF, RTA_TABLE, RTA_MARK, RTA_UID, RTA_IP_PROTO, RTA_SPORT, RTA_DPORT],
        };
        if attributes.get(RTA_IIF).is_some() {
            return Err(unsupported("The way of a packet that another host sent is not told here"));
        }
        attributes.only(
            known,
            "A route has a destination, a gateway, a device, a source, a metric, an MTU, and an end here, and no more",
        )?;
        let any = if family == AF_INET6 { Ip::ANY_V6 } else { Ip::ANY_V4 };
        if !matches!(family, AF_INET | AF_INET6) {
            return Err(unsupported("The address family has no routes here"));
        }
        let to = attributes.address(RTA_DST, family)?.unwrap_or(any);
        if len > bits(&to) {
            return Err(malformed("The prefix is longer than the address"));
        }
        let gateway = attributes.address(RTA_GATEWAY, family)?;
        let source = match request.kind {
            GET_ROUTE => attributes.address(RTA_SRC, family)?,
            _ => attributes.address(RTA_PREFSRC, family)?,
        };
        let refuses = match kind {
            RTN_UNSPEC => None,
            RTN_UNREACHABLE => Some(true),
            RTN_UNICAST => Some(false),
            // `ip route flush` names those too.
            RTN_LOCAL | RTN_BROADCAST | RTN_MULTICAST => return Err(unsupported("This route comes with an address")),
            _ => return Err(unsupported("A route is unicast or unreachable here")),
        };
        if request.kind != GET_ROUTE && (tos != 0 || source_len != 0) {
            return Err(unsupported("A route has no type of service or source here"));
        }
        if set {
            let direct = refuses != Some(true) && gateway.is_none() && family == AF_INET;
            if scope != if direct { SCOPE_LINK } else { SCOPE_GLOBAL } {
                return Err(unsupported("A route's scope follows from its gateway here"));
            }
        }
        Ok(Self {
            to,
            len,
            table: attributes.number(RTA_TABLE)?.unwrap_or(table.into()),
            protocol,
            refuses,
            gateway: gateway.filter(|gateway| !gateway.is_any()),
            index: attributes.number(RTA_OIF)?.map(|index| index as i32),
            metric: attributes.number(RTA_PRIORITY)?,
            source: source.filter(|source| request.kind == GET_ROUTE || !source.is_any()),
            mtu: match attributes.nest(RTA_METRICS)? {
                Some(metrics) => route_mtu(metrics, if family == AF_INET6 { ipv6::MIN_MTU as u32 } else { interface::MIN_MTU })?,
                None => None,
            },
            mark: attributes.number(RTA_MARK)?.unwrap_or(0),
            expires: attributes.number(RTA_EXPIRES)?.filter(|seconds| *seconds != 0),
            on_link: word(fixed, 8) & RTNH_F_ONLINK != 0,
        })
    }
}

/// The table a list is to have the routes of, 0 for each.
pub fn route_table(request: &Request) -> Result<u32, Refusal> {
    let (fixed, attributes) = match Attributes::after(request.body(), ROUTE_HEADER) {
        // A list was asked for with a family alone once.
        Err(_) if request.body().len() < ROUTE_HEADER => return Ok(0),
        parsed => parsed?,
    };
    Ok(attributes.number(RTA_TABLE)?.unwrap_or(fixed[4].into()))
}

/// Whether a list is to have the answers for destinations looked up before,
/// which this host does not keep.
pub fn wants_cached(request: &Request) -> bool {
    request.body().get(8..ROUTE_HEADER).is_some_and(|flags| word(flags, 0) & RTM_F_CLONED != 0)
}

/// A route as it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteRow {
    pub to: Ip,
    pub len: u8,
    pub kind: u8,
    pub table: u32,
    pub protocol: u8,
    pub scope: u8,
    pub gateway: Option<Ip>,
    pub index: Option<i32>,
    pub metric: Option<u32>,
    pub source: Option<Ip>,
    /// The longest packet, 0 for the link's.
    pub mtu: u32,
    /// The seconds left.
    pub expires: Option<u32>,
    /// RFC 4191's: 1 is high, 0 medium, and -1 low.
    pub preference: Option<i8>,
    /// Its gateway counts as a neighbor though no route says so.
    pub on_link: bool,
    /// It answers for one destination.
    pub looked_up: bool,
}

impl RouteRow {
    pub fn write(&self, answer: &mut Answer, to: impl Into<To>) {
        answer.message(to, NEW_ROUTE, 0, |m| {
            let (_, _, family) = octets(&self.to);
            m.put(&[family, self.len, 0, 0, short_table(self.table), self.protocol, self.scope, self.kind]);
            let flags = [(self.looked_up, RTM_F_CLONED), (self.on_link, RTNH_F_ONLINK)];
            m.put(&flags.iter().filter(|(on, _)| *on).fold(0, |all, (_, flag)| all | flag).to_ne_bytes());
            m.number(RTA_TABLE, self.table);
            if self.len != 0 {
                m.ip(RTA_DST, &self.to);
            }
            if let Some(metric) = self.metric {
                m.number(RTA_PRIORITY, metric);
            }
            if self.mtu != 0 {
                m.nested(RTA_METRICS, |m| m.number(RTAX_MTU, self.mtu));
            }
            for (kind, ip) in [(RTA_GATEWAY, &self.gateway), (RTA_PREFSRC, &self.source)] {
                if let Some(ip) = ip {
                    m.ip(kind, ip);
                }
            }
            if let Some(index) = self.index {
                m.number(RTA_OIF, index as u32);
            }
            if let Some(seconds) = self.expires {
                // `struct rta_cacheinfo` counts in hundredths of a second.
                let mut cache = [0; 32];
                let left = seconds.saturating_mul(100).min(i32::MAX as u32);
                cache[8..12].copy_from_slice(&left.to_ne_bytes());
                m.attribute(RTA_CACHEINFO, &cache);
            }
            if let Some(preference) = self.preference {
                m.attribute(RTA_PREF, &[preference as u8 & 3]);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Rules

/// `struct fib_rule_hdr`.
const RULE_HEADER: usize = 12;
const FRA_DST: u16 = 1;
const FRA_SRC: u16 = 2;
const FRA_IIFNAME: u16 = 3;
const FRA_PRIORITY: u16 = 6;
const FRA_FWMARK: u16 = 10;
const FRA_SUPPRESS_PREFIXLEN: u16 = 14;
const FRA_TABLE: u16 = 15;
const FRA_FWMASK: u16 = 16;
const FRA_OIFNAME: u16 = 17;
const FRA_PROTOCOL: u16 = 21;
// What a rule does: look in its table, or refuse the packet.
const FR_ACT_UNSPEC: u8 = 0;
const FR_ACT_TO_TBL: u8 = 1;
const FR_ACT_UNREACHABLE: u8 = 7;
// Its flags: it takes what the rest of it does not name, and its interface is not there.
const FIB_RULE_INVERT: u32 = 2;
const FIB_RULE_IIF_DETACHED: u32 = 8;
const FIB_RULE_OIF_DETACHED: u32 = 0x10;
/// The value of an attribute that says nothing.
const NOTHING: u32 = u32::MAX;

/// A rule to set or to take away, as the request has it: what is left out is absent.
pub fn rule(request: &Request) -> Result<WhichRule, Refusal> {
    let (fixed, attributes) = Attributes::after(request.body(), RULE_HEADER)?;
    let [family, to_len, from_len, tos, table, _, _, action, ..] = *fixed else { return Err(EINVAL.into()) };
    if family != AF_INET {
        return Err(unsupported("IPv4 alone has rules here"));
    }
    attributes.only(
        &[
            FRA_DST, FRA_SRC, FRA_IIFNAME, FRA_PRIORITY, FRA_FWMARK, FRA_SUPPRESS_PREFIXLEN, FRA_TABLE, FRA_FWMASK,
            FRA_OIFNAME, FRA_PROTOCOL,
        ],
        "A rule looks at addresses, interfaces, and marks here, and names a table, and no more",
    )?;
    if tos != 0 {
        return Err(unsupported("A rule does not look at the type of service here"));
    }
    let net = |kind: u16, bits: u8| match attributes.address(kind, family)?.and_then(|ip| ip.as_v4()) {
        _ if bits > 32 => Err(malformed("The prefix is longer than the address")),
        None if bits != 0 => Err(malformed("An address is missing")),
        ip => Ok(ip.map(|ip| (ip, bits))),
    };
    let named = |name: Option<Name>| name.filter(|name| !interface::text(name).is_empty());
    let mark = attributes.number(FRA_FWMARK)?;
    let number = attributes.number(FRA_TABLE)?.unwrap_or(table.into());
    Ok(WhichRule {
        priority: attributes.number(FRA_PRIORITY)?,
        not: word(fixed, 8) & FIB_RULE_INVERT != 0,
        from: net(FRA_SRC, from_len)?,
        to: net(FRA_DST, to_len)?,
        came: named(attributes.name(FRA_IIFNAME)?),
        leaves: named(attributes.name(FRA_OIFNAME)?),
        mark,
        // A mark without a mask is the whole one.
        mask: attributes.number(FRA_FWMASK)?.or(mark.filter(|mark| *mark != 0).map(|_| u32::MAX)),
        table: match action {
            FR_ACT_TO_TBL | FR_ACT_UNSPEC if number != 0 => Some(Some(number)),
            FR_ACT_UNSPEC => None,
            FR_ACT_TO_TBL if request.kind == DELETE_RULE => None,
            FR_ACT_TO_TBL => return Err(malformed("A rule has to name a table")),
            FR_ACT_UNREACHABLE => Some(None),
            _ => return Err(unsupported("A rule names a table or is unreachable here")),
        },
        suppress: attributes.number(FRA_SUPPRESS_PREFIXLEN)?.filter(|most| *most != NOTHING),
        protocol: attributes.byte(FRA_PROTOCOL)?.unwrap_or(0),
    })
}

/// A rule as it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleRow {
    pub v6: bool,
    pub rule: Rule,
    /// Whether the interfaces that it names are there.
    pub comes: bool,
    pub leaves: bool,
}

impl RuleRow {
    pub fn write(&self, answer: &mut Answer, to: impl Into<To>) {
        let rule = &self.rule;
        answer.message(to, NEW_RULE, 0, |m| {
            let family = if self.v6 { AF_INET6 } else { AF_INET };
            let action = if rule.table.is_some() { FR_ACT_TO_TBL } else { FR_ACT_UNREACHABLE };
            m.put(&[family, rule.to.1, rule.from.1, 0, short_table(rule.table.unwrap_or(0)), 0, 0, action]);
            let flags = [
                (rule.not, FIB_RULE_INVERT),
                (!self.comes, FIB_RULE_IIF_DETACHED),
                (!self.leaves, FIB_RULE_OIF_DETACHED),
            ];
            m.put(&flags.iter().filter(|(on, _)| *on).fold(0, |all, (_, flag)| all | flag).to_ne_bytes());
            m.number(FRA_TABLE, rule.table.unwrap_or(0));
            m.number(FRA_SUPPRESS_PREFIXLEN, rule.suppress.unwrap_or(NOTHING));
            m.attribute(FRA_PROTOCOL, &[rule.protocol]);
            for (kind, name) in [(FRA_IIFNAME, &rule.came), (FRA_OIFNAME, &rule.leaves)] {
                if let Some(name) = name {
                    m.text(kind, interface::text(name));
                }
            }
            if rule.priority != 0 {
                m.number(FRA_PRIORITY, rule.priority);
            }
            if (rule.mark, rule.mask) != (0, 0) {
                m.number(FRA_FWMARK, rule.mark);
                m.number(FRA_FWMASK, rule.mask);
            }
            for (kind, (ip, bits)) in [(FRA_DST, rule.to), (FRA_SRC, rule.from)] {
                if bits != 0 {
                    m.ip(kind, &ip.into());
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Neighbors

/// `struct ndmsg`.
const NEIGHBOR_HEADER: usize = 12;
const NDA_DST: u16 = 1;
const NDA_LLADDR: u16 = 2;
/// A neighbor for which this host answers.
const NTF_PROXY: u8 = 0x08;
const NTF_ROUTER: u8 = 0x80;

/// A neighbor to set, to take away, or to look up.
#[derive(Clone, Copy, Debug)]
pub struct NeighborRequest {
    pub index: i32,
    pub ip: Ip,
    /// One of `ndisc`'s NUD_* states.
    pub state: u16,
    pub mac: Option<[u8; 6]>,
    /// It is one that this host answers for.
    pub proxy: bool,
}

impl NeighborRequest {
    pub fn read(request: &Request) -> Result<Self, Refusal> {
        let (fixed, attributes) = Attributes::after(request.body(), NEIGHBOR_HEADER)?;
        // One to take away has what a list said of it.
        if request.kind == NEW_NEIGHBOR && fixed[10] & !NTF_PROXY != 0 {
            return Err(unsupported("A neighbor has no flags to set here"));
        }
        attributes.only(&[NDA_DST, NDA_LLADDR], "A neighbor has an address and a hardware address here, and no more")?;
        let ip = attributes.address(NDA_DST, fixed[0])?.ok_or(malformed("An address is missing"))?;
        let mac = attributes.get(NDA_LLADDR).map(hardware).transpose()?;
        Ok(Self { index: word(fixed, 4) as i32, ip, state: half(fixed, 8), mac, proxy: fixed[10] & NTF_PROXY != 0 })
    }
}

/// Whether a list is to have the neighbors this host answers for, and no others.
pub fn wants_proxies(request: &Request) -> bool {
    request.body().get(10).is_some_and(|flags| flags & NTF_PROXY != 0)
}

/// A neighbor as it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeighborRow {
    pub index: i32,
    pub ip: Ip,
    pub mac: Option<[u8; 6]>,
    pub state: u16,
    pub router: bool,
    /// This host answers for it: on each link for the index 0.
    pub proxy: bool,
}

impl NeighborRow {
    pub fn write(&self, answer: &mut Answer, to: impl Into<To>) {
        answer.message(to, NEW_NEIGHBOR, 0, |m| {
            let (_, _, family) = octets(&self.ip);
            m.put(&[family, 0, 0, 0]);
            m.put(&self.index.to_ne_bytes());
            m.put(&self.state.to_ne_bytes());
            let flags = if self.router { NTF_ROUTER } else { 0 } | if self.proxy { NTF_PROXY } else { 0 };
            m.put(&[flags, RTN_UNICAST]);
            m.ip(NDA_DST, &self.ip);
            if let Some(mac) = &self.mac {
                m.attribute(NDA_LLADDR, mac);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Notices

/// Anything that is listed, with its times in seconds from the same moment as
/// the others'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Link(LinkRow),
    Address(AddressRow),
    Route(RouteRow),
    Neighbor(NeighborRow),
    Rule(RuleRow),
}

impl Row {
    /// The group that is told of its changes.
    fn group(&self) -> u32 {
        let of = |ip: &Ip, four, six| if ip.is_v4() { four } else { six };
        match self {
            Self::Link(_) => GROUP_LINK,
            Self::Address(row) => of(&row.ip, GROUP_IPV4_ADDRESS, GROUP_IPV6_ADDRESS),
            Self::Route(row) => of(&row.to, GROUP_IPV4_ROUTE, GROUP_IPV6_ROUTE),
            Self::Neighbor(_) => GROUP_NEIGHBOR,
            Self::Rule(_) => GROUP_IPV4_RULE,
        }
    }

    /// Whether `other` is the same thing, at another time.
    fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Link(a), Self::Link(b)) => a.index == b.index,
            (Self::Address(a), Self::Address(b)) => (a.index, a.ip, a.peer, a.prefix) == (b.index, b.ip, b.peer, b.prefix),
            (Self::Route(a), Self::Route(b)) => {
                (a.table, a.to, a.len, a.metric) == (b.table, b.to, b.len, b.metric)
                    // A router and an address by hand can both have a prefix.
                    && (a.kind, a.gateway, a.index, a.protocol) == (b.kind, b.gateway, b.index, b.protocol)
            }
            (Self::Neighbor(a), Self::Neighbor(b)) => (a.index, a.ip) == (b.index, b.ip),
            (Self::Rule(a), Self::Rule(b)) => a.rule == b.rule,
            _ => false,
        }
    }

    /// Whether nothing worth telling became of it. A router that renews its
    /// route says nothing new.
    fn stays(&self, after: &Self) -> bool {
        let told = |row: &Self| match *row {
            Self::Route(row) if row.protocol == BY_ROUTER => Self::Route(RouteRow { expires: None, ..row }),
            row => row,
        };
        told(self) == told(after)
    }

    /// The row whose times count from `now`, in seconds.
    fn from(self, now: u32) -> Self {
        let left = |time: u32| if time == FOREVER { FOREVER } else { time.saturating_sub(now) };
        match self {
            Self::Address(row) => Self::Address(AddressRow { preferred: left(row.preferred), valid: left(row.valid), ..row }),
            Self::Route(row) => Self::Route(RouteRow { expires: row.expires.map(left), ..row }),
            row => row,
        }
    }

    /// The message that tells of it at `now`.
    fn notice(self, now: u32, deleted: bool) -> Result<Vec<u8>, i32> {
        let (mut answer, to) = (Answer::new(0, usize::MAX), To { deleted, ..To::EVERYONE });
        match self.from(now) {
            Self::Link(row) => row.write(&mut answer, to),
            Self::Address(row) => row.write(&mut answer, to),
            Self::Route(row) => row.write(&mut answer, to),
            Self::Neighbor(row) => row.write(&mut answer, to),
            Self::Rule(row) => row.write(&mut answer, to),
        }
        answer.finish()?.pop().ok_or(ENOBUFS)
    }
}

/// Tell with `tell` what became of `before` until `after`, two lists whose
/// times count from 0, at `now`: a group, and the message for it. The kinds
/// come in the order of `Row`, and what is gone before what is new.
pub fn differences(before: &[Row], after: &[Row], now: u32, mut tell: impl FnMut(u32, Result<Vec<u8>, i32>)) {
    for kind in 0..5 {
        let of = |row: &&Row| {
            kind == match row {
                Row::Link(_) => 0,
                Row::Address(_) => 1,
                Row::Route(_) => 2,
                Row::Neighbor(_) => 3,
                Row::Rule(_) => 4,
            }
        };
        for old in before.iter().filter(of).filter(|old| !after.iter().any(|new| new.is(old))) {
            tell(old.group(), old.notice(now, true));
        }
        for new in after.iter().filter(of) {
            if !before.iter().any(|old| old.is(new) && old.stays(new)) {
                tell(new.group(), new.notice(now, false));
            }
        }
    }
}
