//! The messages of generic netlink's families `nlctrl`, which lists the families, and
//! `ethtool`, which tells what the driver of an interface knows of its device and
//! changes some of it. The numbers and layouts are those of the kernel's netlink
//! specifications (`genetlink`, `ethtool-netlink`). The older calls of SIOCETHTOOL
//! have what programs still ask by them.
//!
//! This file reads and writes them and changes nothing; `genetlink.rs` carries the
//! requests out. Of what no driver here knows there is no request in the family, and
//! what the driver of the interface does not know is EOPNOTSUPP.

use alloc::vec::Vec;

use super::interface::{self, Name};
use super::mii::{self, Change, Modes, Phy, SPEEDS};
use super::netlink::{malformed, unsupported, Answer, Attributes, Refusal, Request, To, Writer};
use super::taskstats;
use crate::syscall::errno::{EFAULT, EINVAL, ENOENT, ENOMEM, EOPNOTSUPP};

/// The number of the family of families, and of the one here.
pub const CONTROLLER: u16 = 16;
pub const FAMILY: u16 = 17;
/// The group that is told of changes.
pub const MONITOR: u32 = 2;
const FAMILY_NAME: &[u8] = b"ethtool";
const GROUP_NAME: &[u8] = b"monitor";

/// `struct genlmsghdr`: the command, the version, and two bytes of nothing.
pub(super) const GENERIC_HEADER: usize = 4;
pub const GET_FAMILY: u8 = 3;
const NEW_FAMILY: u8 = 1;
const FAMILY_ID: u16 = 1;
const FAMILY_NAMED: u16 = 2;

// The requests of the family.
pub const GET_STRINGS: u8 = 1;
pub const GET_LINK_INFO: u8 = 2;
pub const GET_LINK_MODES: u8 = 4;
pub const SET_LINK_MODES: u8 = 5;
pub const GET_LINK_STATE: u8 = 6;
pub const GET_FEATURES: u8 = 11;
pub const SET_FEATURES: u8 = 12;
pub const GET_RINGS: u8 = 15;
pub const GET_STATISTICS: u8 = 32;
/// Those, and how each is flagged in the list of families: for who administers the
/// network, about one interface, and about all.
const REQUESTS: [(u8, u32); 9] = [
    (GET_STRINGS, ONE | ALL),
    (GET_LINK_INFO, ONE | ALL),
    (GET_LINK_MODES, ONE | ALL),
    (SET_LINK_MODES, ADMINISTRATOR | ONE),
    (GET_LINK_STATE, ONE | ALL),
    (GET_FEATURES, ONE | ALL),
    (SET_FEATURES, ADMINISTRATOR | ONE),
    (GET_RINGS, ONE | ALL),
    (GET_STATISTICS, ONE | ALL),
];
const ADMINISTRATOR: u32 = 1;
const ONE: u32 = 2;
const ALL: u32 = 4;

// Its answers and notices, which have numbers of their own.
const LINK_MODES_CHANGED: u8 = 5;
const FEATURES_SET: u8 = 12;
const FEATURES_CHANGED: u8 = 13;
const RINGS: u8 = 16;
const STATISTICS: u8 = 33;

/// The header that each request and answer of the family has: the interface by its
/// index or its name, and flags.
const TO: u16 = 1;
/// The statistics have it second.
const STATISTICS_TO: u16 = 2;
const TO_INDEX: u16 = 1;
const TO_NAME: u16 = 2;
const TO_FLAGS: u16 = 3;
/// Sets of bits come as words, and not as a list of names.
const COMPACT: u32 = 1;
const NO_REPLY: u32 = 2;

// Sets of names.
const DRIVER_COUNTERS: u32 = 1;
const FEATURES: u32 = 4;
const LINK_MODES: u32 = 9;
const GROUPS: u32 = 16;
const MAC_COUNTERS: u32 = 18;

/// The features that the stack and the drivers have or could have, by their names.
const FEATURE_NAMES: [&str; 15] = [
    "tx-scatter-gather",
    "tx-checksum-ipv4",
    "tx-checksum-ip-generic",
    "tx-checksum-ipv6",
    "tx-tcp-segmentation",
    "tx-tcp6-segmentation",
    "tx-generic-segmentation",
    "rx-gro",
    "rx-lro",
    "rx-checksum",
    "rx-vlan-hw-parse",
    "tx-vlan-hw-insert",
    "rx-ntuple-filter",
    "rx-hashing",
    "loopback",
];
/// The driver sends a frame from several pieces of memory.
pub const GATHERS: u32 = 1 << 0;
/// The device makes the checksums of the segments that it cuts, and cuts them.
pub const CHECKSUMS: u32 = 1 << 2;
pub const SEGMENTS: u32 = 1 << 4;
/// What is sent comes back.
pub const LOOPS: u32 = 1 << 14;

const MODE_NAMES: [&str; 15] = [
    "10baseT/Half",
    "10baseT/Full",
    "100baseT/Half",
    "100baseT/Full",
    "1000baseT/Half",
    "1000baseT/Full",
    "Autoneg",
    "TP",
    "AUI",
    "MII",
    "FIBRE",
    "BNC",
    "10000baseT/Full",
    "Pause",
    "Asym_Pause",
];
/// Groups of standard counters. Only the MAC's are counted here.
const GROUP_NAMES: [&str; 4] = ["eth-phy", "eth-mac", "eth-ctrl", "rmon"];
const MAC: u32 = 1;
/// IEEE 802.3's counters of a MAC (30.3.1.1).
const MAC_NAMES: [&str; 22] = [
    "FramesTransmittedOK",
    "SingleCollisionFrames",
    "MultipleCollisionFrames",
    "FramesReceivedOK",
    "FrameCheckSequenceErrors",
    "AlignmentErrors",
    "OctetsTransmittedOK",
    "FramesWithDeferredXmissions",
    "LateCollisions",
    "FramesAbortedDueToXSColls",
    "FramesLostDueToIntMACXmitError",
    "CarrierSenseErrors",
    "OctetsReceivedOK",
    "FramesLostDueToIntMACRcvError",
    "MulticastFramesXmittedOK",
    "BroadcastFramesXmittedOK",
    "FramesWithExcessiveDeferral",
    "MulticastFramesReceivedOK",
    "BroadcastFramesReceivedOK",
    "InRangeLengthErrors",
    "OutOfRangeLengthField",
    "FrameTooLongErrors",
];
/// What the driver's own counters are called.
const COUNTER_NAMES: [&str; 7] =
    ["rx_packets", "rx_bytes", "rx_multicast", "rx_dropped", "tx_packets", "tx_bytes", "tx_dropped"];

/// What an interface carried, in the order of those names.
pub type Counts = [u64; COUNTER_NAMES.len()];
/// An Ethernet header, which IEEE 802.3's octets leave out.
const FRAME_HEADER: u64 = 14;

/// The settings of a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settings {
    /// Of a card with a PHY.
    Copper(Phy),
    /// Of a device that has none: it has no modes, and maybe a speed.
    Plain(Option<(u32, bool)>),
}

/// What is known of an interface.
#[derive(Clone, Copy, Debug)]
pub struct Port {
    pub index: i32,
    pub name: Name,
    /// It is up and has a link.
    pub linked: bool,
    /// None where nothing is known of it.
    pub settings: Option<Settings>,
    pub features: Features,
    /// How many frames the rings for receiving and for sending hold.
    pub rings: Option<(u32, u32)>,
    pub counts: Option<Counts>,
}

/// Features by their bits: those that can change, those asked for, and those in use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub can: u32,
    pub wanted: u32,
    pub active: u32,
}

impl Features {
    /// What is wanted of a port once `asked` is, where it was `stored`. What cannot
    /// change now stays as it was wanted: a bond's ports may be back tomorrow.
    pub fn want(&self, stored: u32, asked: u32) -> u32 {
        stored & !self.can | asked & self.can
    }
}

// ---------------------------------------------------------------------------
// Requests

/// A request of generic netlink.
#[derive(Clone, Copy, Debug)]
pub struct Ask<'a> {
    pub request: Request<'a>,
    pub command: u8,
    attributes: Attributes<'a>,
    /// The interface, by its index and its name.
    pub index: Option<i32>,
    pub name: Option<Name>,
    flags: u32,
}

impl<'a> Ask<'a> {
    /// Whether what `request` is about is only read.
    pub fn reads(request: &Request) -> bool {
        request.kind == CONTROLLER || !matches!(request.body().first(), Some(&(SET_LINK_MODES | SET_FEATURES)))
    }

    pub fn read(request: &Request<'a>) -> Result<Self, Refusal> {
        let (fixed, attributes) = Attributes::after(request.body(), GENERIC_HEADER)?;
        let mut ask = Self { request: *request, command: fixed[0], attributes, index: None, name: None, flags: 0 };
        if request.kind == CONTROLLER {
            return Ok(ask);
        }
        let to = if ask.command == GET_STATISTICS { STATISTICS_TO } else { TO };
        if let Some(header) = attributes.nest(to)? {
            ask.index = header.number(TO_INDEX)?.map(|index| index as i32);
            ask.name = header.name(TO_NAME)?;
            ask.flags = header.number(TO_FLAGS)?.unwrap_or(0);
        }
        Ok(ask)
    }

    fn compact(&self) -> bool {
        self.flags & COMPACT != 0
    }

    pub fn wants_reply(&self) -> bool {
        self.flags & NO_REPLY == 0
    }
}

/// A set of bits in a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bits {
    value: u32,
    /// The bits that it is about.
    mask: u32,
}

impl Bits {
    const EXACT: u16 = 1;
    const SIZE: u16 = 2;
    const LIST: u16 = 3;
    const VALUE: u16 = 4;
    const MASK: u16 = 5;
    const BIT: u16 = 1;
    const BIT_INDEX: u16 = 1;
    const BIT_NAME: u16 = 2;
    const BIT_ON: u16 = 3;

    /// Those that `names` has a name for.
    fn read(set: Attributes, names: &[&str]) -> Result<Self, Refusal> {
        let exact = set.get(Self::EXACT).is_some();
        let all = (1u32 << names.len()) - 1;
        let mut bits = Self { value: 0, mask: 0 };
        if let Some(value) = set.get(Self::VALUE) {
            let size = set.number(Self::SIZE)?.ok_or(malformed("A set of bits has no size"))?;
            let bytes = size.div_ceil(32) as usize * 4;
            let words = |data: &[u8]| {
                let (words, []) = data.as_chunks::<4>() else { return Err(malformed("A set of bits is cut short")) };
                if data.len() != bytes || data.is_empty() {
                    return Err(malformed("A set of bits does not have its size"));
                }
                if words[1..].iter().any(|word| *word != [0; 4]) {
                    return Err(unsupported("A bit is not known here"));
                }
                Ok(u32::from_ne_bytes(words[0]))
            };
            bits.value = words(value)?;
            bits.mask = match set.get(Self::MASK) {
                Some(_) if exact => return Err(malformed("A whole set of bits has a mask")),
                Some(mask) => words(mask)?,
                None if exact => all,
                None => return Err(malformed("A set of bits has no mask")),
            };
            if (bits.value | bits.mask) & !all != 0 {
                return Err(unsupported("A bit is not known here"));
            }
            if bits.value & !bits.mask != 0 {
                return Err(malformed("A bit is on and is not in the mask"));
            }
            return Ok(bits);
        }
        let list = set.nest(Self::LIST)?.ok_or(malformed("A set of bits is missing"))?;
        for (kind, data) in list.iter() {
            if kind != Self::BIT {
                return Err(malformed("A set of bits has something else"));
            }
            let (_, one) = Attributes::after(data, 0)?;
            let named = one.get(Self::BIT_NAME).map(|name| name.split(|byte| *byte == 0).next().unwrap_or(&[]));
            let at = match (one.number(Self::BIT_INDEX)?, named) {
                (Some(index), None) => usize::try_from(index).ok().filter(|index| *index < names.len()),
                (index, Some(name)) => names
                    .iter()
                    .position(|known| known.as_bytes() == name)
                    .filter(|at| index.is_none_or(|index| index as usize == *at)),
                (None, None) => return Err(malformed("A bit has neither a number nor a name")),
            };
            let bit = 1 << at.ok_or(unsupported("A bit is not known here"))?;
            bits.mask |= bit;
            if exact || one.get(Self::BIT_ON).is_some() {
                bits.value |= bit;
            }
        }
        if exact {
            bits.mask = all;
        }
        Ok(bits)
    }

    /// `old`, changed by them.
    fn change(self, old: u32) -> u32 {
        old & !self.mask | self.value
    }

    /// Write `value`, and `mask` when the set is about some bits alone.
    fn write(m: &mut Writer, kind: u16, compact: bool, names: &[&str], value: u32, mask: Option<u32>) {
        m.nested(kind, |m| {
            if mask.is_none() {
                m.attribute(Self::EXACT, &[]);
            }
            m.number(Self::SIZE, names.len() as u32);
            if compact {
                m.number(Self::VALUE, value);
                if let Some(mask) = mask {
                    m.number(Self::MASK, mask);
                }
                return;
            }
            m.nested(Self::LIST, |m| {
                for (at, name) in names.iter().enumerate().filter(|(at, _)| mask.unwrap_or(value) >> at & 1 != 0) {
                    m.nested(Self::BIT, |m| {
                        m.number(Self::BIT_INDEX, at as u32);
                        m.text(Self::BIT_NAME, name.as_bytes());
                        if mask.is_some() && value >> at & 1 != 0 {
                            m.attribute(Self::BIT_ON, &[]);
                        }
                    });
                }
            });
        });
    }
}

const NEGOTIATE: u16 = 2;
const OURS: u16 = 3;
const PARTNER: u16 = 4;
const SPEED: u16 = 5;
const DUPLEX: u16 = 6;

/// What SET_LINK_MODES asks of `phy`, and None for what it does already. A speed or a
/// duplex that is negotiated has the port advertise the modes with that alone.
pub fn order(ask: &Ask, phy: &Phy) -> Result<Option<Change>, Refusal> {
    const TIMED: Modes = mii::T1000_FULL * 2 - 1;
    let set = ask.attributes;
    set.only(&[TO, NEGOTIATE, OURS, SPEED, DUPLEX], "The lanes and the clock of a link are not set here")?;
    let negotiates = set.byte(NEGOTIATE)?.map_or(phy.negotiates, |on| on != 0);
    let ours = set.nest(OURS)?.map(|set| Bits::read(set, &MODE_NAMES)).transpose()?;
    let (speed, duplex) = (set.number(SPEED)?, set.byte(DUPLEX)?);
    if duplex.is_some_and(|duplex| duplex > 1) {
        return Err(malformed("A link is half duplex or full"));
    }
    let picked = |mbps: Option<u32>, full: Option<bool>| -> Modes {
        let fits = |(_, of, how): &&(Modes, u32, bool)| {
            mbps.is_none_or(|mbps| mbps == *of) && full.is_none_or(|full| full == *how)
        };
        SPEEDS.iter().filter(fits).map(|(mode, ..)| mode & phy.can).sum()
    };
    let full = duplex.map(|duplex| duplex == 1);
    if negotiates {
        if phy.can & mii::NEGOTIATES == 0 {
            return Err(unsupported("The port does not negotiate"));
        }
        let modes = match ours {
            Some(ours) if ours.value & !phy.can != 0 => return Err(malformed("The port does not have the mode")),
            Some(ours) => ours.change(phy.advertised),
            None if speed.is_some() || full.is_some() => phy.advertised & !TIMED | picked(speed, full),
            // One that did not negotiate advertised nothing.
            None if !phy.negotiates => phy.can,
            None => phy.advertised,
        };
        if modes & TIMED == 0 {
            return Err(malformed("The port has no such mode"));
        }
        let modes = modes | mii::TWISTED_PAIR | mii::NEGOTIATES;
        let same = phy.negotiates && modes == phy.advertised;
        return Ok((!same).then_some(Change::Advertise(modes)));
    }
    if ours.is_some() {
        return Err(malformed("Only a port that negotiates advertises modes"));
    }
    // What is left out stays as it is, and is the slowest where there is no link.
    let (now, was_full) = phy.speed.unwrap_or((10, false));
    let (mbps, full) = (speed.unwrap_or(now), full.unwrap_or(was_full));
    if mbps == 1000 {
        return Err(malformed("1000BASE-T needs negotiation"));
    }
    if picked(Some(mbps), Some(full)) == 0 {
        return Err(malformed("The port has no such mode"));
    }
    let same = !phy.negotiates && phy.speed == Some((mbps, full));
    Ok((!same).then_some(Change::Force { fast: mbps == 100, full }))
}

/// The features that SET_FEATURES asks for beside those that `now` has, and all that it
/// is about.
pub fn features(ask: &Ask, now: &Features) -> Result<(u32, u32), Refusal> {
    const WANTED: u16 = 3;
    let set = ask.attributes.nest(WANTED)?.ok_or(malformed("The features are missing"))?;
    let bits = Bits::read(set, &FEATURE_NAMES)?;
    Ok((bits.change(now.wanted), bits.mask))
}

// ---------------------------------------------------------------------------
// Answers

/// The controller's answer: a family, by its number or its name, or the list of all, the
/// controller itself among them. ENOENT for another.
pub fn families(ask: &Ask, answer: &mut Answer) -> Result<(), Refusal> {
    if ask.command != GET_FAMILY {
        return Err(EOPNOTSUPP.into());
    }
    let controller = |answer: &mut Answer| family(answer, ask, CONTROLLER, b"nlctrl", 2, &[(GET_FAMILY, ONE | ALL)], None);
    let own = |answer: &mut Answer| family(answer, ask, FAMILY, FAMILY_NAME, 1, &REQUESTS, Some((GROUP_NAME, MONITOR)));
    let figures = |answer: &mut Answer| {
        family(answer, ask, taskstats::FAMILY, taskstats::NAME, 1, &[(taskstats::GET, ADMINISTRATOR | ONE)], None)
    };
    if ask.request.dumps() {
        controller(answer);
        own(answer);
        figures(answer);
        return Ok(());
    }
    let number = match ask.attributes.get(FAMILY_ID) {
        Some(id) => Some(u16::from_ne_bytes(*id.first_chunk().ok_or(malformed("A number is cut short"))?)),
        None => None,
    };
    let name = ask.attributes.get(FAMILY_NAMED).map(|name| name.split(|byte| *byte == 0).next().unwrap_or(&[]));
    match (number, name) {
        (Some(CONTROLLER), _) | (None, Some(b"nlctrl")) => controller(answer),
        (Some(FAMILY), _) | (None, Some(FAMILY_NAME)) => own(answer),
        (Some(taskstats::FAMILY), _) | (None, Some(taskstats::NAME)) => figures(answer),
        (None, None) => return Err(EINVAL.into()),
        _ => return Err(ENOENT.into()),
    }
    Ok(())
}

fn family(
    answer: &mut Answer,
    ask: &Ask,
    number: u16,
    name: &[u8],
    version: u32,
    requests: &[(u8, u32)],
    group: Option<(&[u8], u32)>,
) {
    message(answer, &ask.request, CONTROLLER, NEW_FAMILY, |m| {
        m.attribute(FAMILY_ID, &number.to_ne_bytes());
        m.text(FAMILY_NAMED, name);
        for (kind, value) in [(3, version), (4, 0), (5, 0)] {
            m.number(kind, value);
        }
        m.nested(6, |m| {
            for (at, (command, flags)) in requests.iter().enumerate() {
                m.nested(at as u16 + 1, |m| {
                    m.number(1, u32::from(*command));
                    m.number(2, *flags);
                });
            }
        });
        if let Some((name, number)) = group {
            m.nested(7, |m| {
                m.nested(1, |m| {
                    m.number(2, number);
                    m.text(1, name);
                });
            });
        }
    });
}

pub(super) fn message(answer: &mut Answer, to: impl Into<To>, kind: u16, command: u8, write: impl FnOnce(&mut Writer)) {
    answer.message(to, kind, 0, |m| {
        m.put(&[command, 1, 0, 0]);
        write(m);
    });
}

/// A message of the family about `port`.
fn about(answer: &mut Answer, to: impl Into<To>, command: u8, port: &Port, write: impl FnOnce(&mut Writer)) {
    message(answer, to, FAMILY, command, |m| {
        let header = if command == STATISTICS { STATISTICS_TO } else { TO };
        m.nested(header, |m| {
            m.number(TO_INDEX, port.index as u32);
            m.text(TO_NAME, interface::text(&port.name));
        });
        write(m);
    });
}

/// Answer a request that only asks, about `port`. EOPNOTSUPP for what its driver does
/// not know.
pub fn tell(ask: &Ask, port: &Port, answer: &mut Answer) -> Result<(), Refusal> {
    let request = &ask.request;
    match ask.command {
        GET_LINK_INFO => {
            const TWISTED_PAIR: u8 = 0;
            const OTHER: u8 = 0xff;
            let kind = match port.settings.ok_or(EOPNOTSUPP)? {
                Settings::Copper(_) => TWISTED_PAIR,
                Settings::Plain(_) => OTHER,
            };
            // The PHY's address and the pairs are not told here, and the transceiver is
            // the card's own.
            about(answer, request, ask.command, port, |m| {
                for (kind, value) in [(2, kind), (3, 0), (4, 0), (5, 0), (6, 0)] {
                    m.attribute(kind, &[value]);
                }
            });
        }
        GET_LINK_MODES => {
            let settings = port.settings.ok_or(EOPNOTSUPP)?;
            link_modes(answer, request, ask.command, ask.compact(), port, &settings);
        }
        GET_LINK_STATE => about(answer, request, ask.command, port, |m| m.attribute(2, &[port.linked.into()])),
        GET_FEATURES => all_features(answer, request, ask.command, ask.compact(), port),
        GET_RINGS => {
            let (receive, send) = port.rings.ok_or(EOPNOTSUPP)?;
            // None can be longer than it is.
            about(answer, request, RINGS, port, |m| {
                for (kind, value) in [(2, receive), (5, send), (6, receive), (9, send)] {
                    m.number(kind, value);
                }
            });
        }
        GET_STATISTICS => {
            const WANTED: u16 = 3;
            const SOURCE: u16 = 5;
            let set = ask.attributes.nest(WANTED)?.ok_or(malformed("The groups are missing"))?;
            let groups = Bits::read(set, &GROUP_NAMES)?.value;
            if ask.attributes.number(SOURCE)?.is_some_and(|source| source != 0) {
                return Err(unsupported("A port has one MAC here"));
            }
            about(answer, request, STATISTICS, port, |m| {
                if let Some(counts) = port.counts.filter(|_| groups >> MAC & 1 != 0) {
                    mac_counters(m, &counts);
                }
                m.number(SOURCE, 0);
            });
        }
        _ => return Err(EOPNOTSUPP.into()),
    }
    Ok(())
}

fn link_modes(answer: &mut Answer, to: impl Into<To>, command: u8, compact: bool, port: &Port, settings: &Settings) {
    const UNKNOWN: u32 = u32::MAX;
    const UNKNOWN_DUPLEX: u8 = 0xff;
    let (can, advertised, partner, negotiates, speed) = match settings {
        Settings::Copper(phy) => {
            // One that is set has its speed without a link too.
            (phy.can, phy.advertised, phy.partner, phy.negotiates, phy.speed.filter(|_| port.linked || !phy.negotiates))
        }
        Settings::Plain(speed) => (0, 0, None, false, *speed),
    };
    about(answer, to, command, port, |m| {
        m.attribute(NEGOTIATE, &[negotiates.into()]);
        Bits::write(m, OURS, compact, &MODE_NAMES, advertised, Some(can | advertised));
        if let Some(partner) = partner {
            Bits::write(m, PARTNER, compact, &MODE_NAMES, partner, None);
        }
        m.number(SPEED, speed.map_or(UNKNOWN, |(mbps, _)| mbps));
        m.attribute(DUPLEX, &[speed.map_or(UNKNOWN_DUPLEX, |(_, full)| full.into())]);
    });
}

fn all_features(answer: &mut Answer, to: impl Into<To>, command: u8, compact: bool, port: &Port) {
    let Features { can, wanted, active } = port.features;
    about(answer, to, command, port, |m| {
        for (kind, bits) in [(2, can), (3, wanted), (4, active), (5, 0)] {
            Bits::write(m, kind, compact, &FEATURE_NAMES, bits, None);
        }
    });
}

/// The standard's octets are those behind the Ethernet header.
fn mac_counters(m: &mut Writer, counts: &Counts) {
    let [received, bytes_in, many, _, sent, bytes_out, _] = *counts;
    let octets = |bytes: u64, frames: u64| bytes.saturating_sub(frames.saturating_mul(FRAME_HEADER));
    m.nested(4, |m| {
        m.number(2, MAC);
        m.number(3, MAC_COUNTERS);
        for (at, count) in
            [(0, sent), (3, received), (6, octets(bytes_out, sent)), (12, octets(bytes_in, received)), (17, many)]
        {
            m.nested(4, |m| m.attribute(at, &count.to_ne_bytes()));
        }
    });
}

/// The answer to SET_FEATURES, which asked for `wanted` about the bits of `mask`: what
/// it did not get, and what is in use now and was not before, or the other way around.
pub fn features_set(ask: &Ask, port: &Port, (wanted, mask): (u32, u32), before: &Features, answer: &mut Answer) {
    let now = port.features.active;
    let missed = (wanted ^ now) & mask;
    about(answer, &ask.request, FEATURES_SET, port, |m| {
        Bits::write(m, 3, ask.compact(), &FEATURE_NAMES, wanted & missed, Some(missed));
        let changed = now ^ before.active;
        Bits::write(m, 4, ask.compact(), &FEATURE_NAMES, now & changed, Some(changed));
    });
}

/// What the group hears once `command` changed something of `port`.
pub fn notice(command: u8, port: &Port) -> Result<Vec<u8>, i32> {
    let mut answer = Answer::new(0, usize::MAX);
    match port.settings {
        Some(settings) if command == SET_LINK_MODES => {
            link_modes(&mut answer, To::EVERYONE, LINK_MODES_CHANGED, false, port, &settings);
        }
        _ => all_features(&mut answer, To::EVERYONE, FEATURES_CHANGED, false, port),
    }
    answer.finish()?.pop().ok_or(ENOMEM)
}

/// The names of a set. The driver's counters are those of an interface.
fn names(set: u32, port: Option<&Port>) -> Result<&'static [&'static str], Refusal> {
    match set {
        DRIVER_COUNTERS => match port.ok_or(malformed("The set is an interface's own"))?.counts {
            Some(_) => Ok(&COUNTER_NAMES),
            None => Err(EOPNOTSUPP.into()),
        },
        FEATURES => Ok(&FEATURE_NAMES),
        LINK_MODES => Ok(&MODE_NAMES),
        GROUPS => Ok(&GROUP_NAMES),
        MAC_COUNTERS => Ok(&MAC_NAMES),
        _ => Err(EOPNOTSUPP.into()),
    }
}

/// Answer GET_STRINGS, about `port` when it names one.
pub fn strings(ask: &Ask, port: Option<&Port>, answer: &mut Answer) -> Result<(), Refusal> {
    const SETS: u16 = 2;
    const COUNTS_ALONE: u16 = 3;
    let sets = ask.attributes.nest(SETS)?.ok_or(malformed("The sets are missing"))?;
    let counts = ask.attributes.get(COUNTS_ALONE).is_some();
    let read = |data| Attributes::after(data, 0)?.1.number(1)?.ok_or(malformed("A set has no number"));
    // One that is refused ends it all. Each is told once.
    let mut asked = 0u32;
    for (_, set) in sets.iter() {
        let set = read(set)?;
        names(set, port)?;
        asked |= 1 << set;
    }
    let write = |m: &mut Writer| {
        m.nested(SETS, |m| {
            for set in (0..32).filter(|set| asked >> set & 1 != 0) {
                let Ok(names) = names(set, port) else { continue };
                m.nested(1, |m| {
                    m.number(1, set);
                    m.number(2, names.len() as u32);
                    if counts {
                        return;
                    }
                    m.nested(3, |m| {
                        for (at, name) in names.iter().enumerate() {
                            m.nested(1, |m| {
                                m.number(1, at as u32);
                                m.text(2, name.as_bytes());
                            });
                        }
                    });
                });
            }
        });
    };
    match port {
        Some(port) => about(answer, &ask.request, ask.command, port, write),
        None => message(answer, &ask.request, FAMILY, ask.command, write),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The older calls

/// The driver and its device, as text.
pub struct Driver {
    pub name: &'static str,
    /// Where the device is.
    pub at: [u8; TEXT],
}

/// How long a text of the older calls is, with its NUL.
pub const TEXT: usize = 32;
const DRIVER: u32 = 3;
const RESTART: u32 = 9;
const LINK: u32 = 10;
const STRINGS: u32 = 27;
const COUNTERS: u32 = 29;
const PERMANENT_ADDRESS: u32 = 32;
const SET_SIZES: u32 = 55;
/// `struct ethtool_drvinfo`, and where it has the number of the counters.
const DRIVER_LENGTH: usize = 196;
const DRIVER_COUNTS: usize = 180;

/// What SIOCETHTOOL is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Driver,
    /// Negotiate again.
    Restart,
    Link,
    Strings { set: u32 },
    Counters { room: u32 },
    PermanentAddress { room: u32 },
    SetSizes { sets: u64 },
}

impl Call {
    /// How many bytes at most `read` looks at.
    pub const HEAD: usize = 16;

    /// How many bytes the call with this number has before its answer. EOPNOTSUPP for one
    /// that nothing here answers.
    pub fn head(number: u32) -> Result<usize, i32> {
        match number {
            DRIVER | RESTART | LINK => Ok(4),
            COUNTERS | PERMANENT_ADDRESS => Ok(8),
            STRINGS => Ok(12),
            SET_SIZES => Ok(16),
            _ => Err(EOPNOTSUPP),
        }
    }

    pub fn read(head: &[u8; Self::HEAD]) -> Result<Self, i32> {
        let word = |at: usize| u32::from_ne_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        Ok(match word(0) {
            DRIVER => Self::Driver,
            RESTART => Self::Restart,
            LINK => Self::Link,
            STRINGS => Self::Strings { set: word(4) },
            COUNTERS => Self::Counters { room: word(4) },
            PERMANENT_ADDRESS => Self::PermanentAddress { room: word(4) },
            SET_SIZES => Self::SetSizes { sets: u64::from(word(8)) | u64::from(word(12)) << 32 },
            _ => return Err(EOPNOTSUPP),
        })
    }
}

/// An answer to one of them, and where in the caller's record it goes.
pub struct Record {
    pub at: usize,
    pub bytes: Vec<u8>,
}

impl Record {
    fn new(at: usize, parts: &[&[u8]]) -> Result<Self, i32> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(parts.iter().map(|part| part.len()).sum()).map_err(|_| ENOMEM)?;
        parts.iter().for_each(|part| bytes.extend_from_slice(part));
        Ok(Self { at, bytes })
    }
}

fn field(text: &str) -> [u8; TEXT] {
    let mut field = [0; TEXT];
    let len = text.len().min(TEXT - 1);
    field[..len].copy_from_slice(&text.as_bytes()[..len]);
    field
}

/// Answer `call` about `port`, whose driver and permanent address are `driver` and
/// `mac`, in the kernel `release`.
pub fn record(call: Call, port: &Port, driver: Option<&Driver>, mac: Option<[u8; 6]>, release: &str) -> Result<Record, i32> {
    match call {
        Call::Driver => {
            let driver = driver.ok_or(EOPNOTSUPP)?;
            let mut rest = [0; DRIVER_LENGTH - 4 - 5 * TEXT];
            if port.counts.is_some() {
                let at = DRIVER_COUNTS - 4 - 5 * TEXT;
                rest[at..at + 4].copy_from_slice(&(COUNTER_NAMES.len() as u32).to_ne_bytes());
            }
            // The driver has the kernel's version, and the firmware's and the expansion
            // ROM's are not known.
            let none = [0; TEXT];
            Record::new(4, &[&field(driver.name), &field(release), &none, &driver.at, &none, &rest])
        }
        Call::Link => Record::new(4, &[&u32::from(port.linked).to_ne_bytes()]),
        Call::SetSizes { sets } => {
            // A word for each set there is, and the sets that have one.
            let mut known = 0u64;
            let mut sizes = [0u8; 4 * 64];
            let mut len = 0;
            for set in (0..64).filter(|set| sets >> set & 1 != 0) {
                if let Ok(names) = names(set, Some(port)) {
                    known |= 1 << set;
                    sizes[len..len + 4].copy_from_slice(&(names.len() as u32).to_ne_bytes());
                    len += 4;
                }
            }
            Record::new(8, &[&known.to_ne_bytes(), &sizes[..len]])
        }
        Call::Strings { set } => {
            let names = names(set, Some(port)).map_err(|refusal| refusal.errno)?;
            let mut record = Record::new(8, &[&(names.len() as u32).to_ne_bytes()])?;
            record.bytes.try_reserve_exact(names.len() * TEXT).map_err(|_| ENOMEM)?;
            names.iter().for_each(|name| record.bytes.extend_from_slice(&field(name)));
            Ok(record)
        }
        Call::Counters { room } => {
            let counts = port.counts.ok_or(EOPNOTSUPP)?;
            // Who has room for fewer asked for something else.
            if (room as usize) < counts.len() {
                return Err(EFAULT);
            }
            let mut record = Record::new(4, &[&(counts.len() as u32).to_ne_bytes()])?;
            record.bytes.try_reserve_exact(counts.len() * 8).map_err(|_| ENOMEM)?;
            counts.iter().for_each(|count| record.bytes.extend_from_slice(&count.to_ne_bytes()));
            Ok(record)
        }
        // One of zeros says that there is none.
        Call::PermanentAddress { room } => {
            let mac = mac.unwrap_or([0; 6]);
            if (room as usize) < mac.len() {
                return Err(EINVAL);
            }
            Record::new(4, &[&(mac.len() as u32).to_ne_bytes(), &mac])
        }
        Call::Restart => Record::new(4, &[]),
    }
}
