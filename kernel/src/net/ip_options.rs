//! IPv4's options (RFC 791 section 3.1): what IP_OPTIONS takes, what a packet
//! leaves with and arrives with, and what an echo's reply returns (RFC 1122
//! section 3.2.2.6). The record of the route and the time stamps have an entry
//! of each host that handles the packet, this one included.
//!
//! Which options Linux refuses, and with what, are its answers in a container.
//!
//! Pure: the caller has the addresses and the time.

use crate::syscall::errno::{EINVAL, EPERM};

/// The most a header has room for.
pub const MAX: usize = 40;

const END: u8 = 0;
const NOP: u8 = 1;
const RECORD_ROUTE: u8 = 7;
const TIME_STAMP: u8 = 68;
const LOOSE_ROUTE: u8 = 131;
const STRICT_ROUTE: u8 = 137;
const ROUTER_ALERT: u8 = 148;
/// Each fragment has the option, not the first alone.
const COPIED: u8 = 0x80;

// What an entry of the time stamps is: a time, an address and a time, and a
// time behind an address that the sender chose.
const TIMES: u8 = 0;
const WITH_ADDRESS: u8 = 1;
const PRESPECIFIED: u8 = 3;

type Address = [u8; 4];

/// The options of one packet, padded with zeros to a multiple of 4 bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Options {
    len: u8,
    bytes: [u8; MAX],
}

impl core::fmt::Debug for Options {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.bytes().fmt(f)
    }
}

/// Where an option that has a length starts, its kind, and that length.
type Found = (usize, u8, usize);

/// Each option of `bytes` that has a length, up to the end or to one whose
/// length is wrong, which is None.
fn each(bytes: &[u8]) -> impl Iterator<Item = Option<Found>> + '_ {
    let mut at = 0;
    core::iter::from_fn(move || {
        while bytes.get(at) == Some(&NOP) {
            at += 1;
        }
        let kind = *bytes.get(at).filter(|&&kind| kind != END)?;
        let start = at;
        let len = bytes.get(at + 1).map_or(0, |&len| usize::from(len));
        if len < 2 || start + len > bytes.len() {
            at = bytes.len();
            return Some(None);
        }
        at += len;
        Some(Some((start, kind, len)))
    })
}

fn is_route(kind: u8) -> bool {
    matches!(kind, LOOSE_ROUTE | STRICT_ROUTE)
}

impl Options {
    pub const NONE: Self = Self { len: 0, bytes: [0; MAX] };
    /// Each router is to look at the packet (RFC 2113).
    pub const ROUTER_ALERT: Self = {
        let mut bytes = [0; MAX];
        (bytes[0], bytes[1]) = (ROUTER_ALERT, 4);
        Self { len: 4, bytes }
    };

    /// What a program sets. EINVAL for options that no packet may have, and
    /// without `privileged` for ones this does not know, and EPERM without it
    /// for a source route.
    pub fn parse(data: &[u8], privileged: bool) -> Result<Self, i32> {
        let mut options = Self::copy(data).ok_or(EINVAL)?;
        let mut routed = false;
        let mut end = 0;
        for found in each(data) {
            let (at, kind, len) = found.ok_or(EINVAL)?;
            let option = &data[at..at + len];
            end = at + len;
            if !Self::sound(option) {
                return Err(EINVAL);
            }
            if is_route(kind) {
                // Each address is still to be gone to.
                if routed || option[2] != 4 {
                    return Err(EINVAL);
                }
                if !privileged {
                    return Err(EPERM);
                }
                routed = true;
            } else if !matches!(kind, RECORD_ROUTE | TIME_STAMP | ROUTER_ALERT) && !privileged {
                return Err(EINVAL);
            }
        }
        // Nothing counts behind the end.
        if let Some(stop) = data[end..].iter().position(|&byte| byte == END) {
            options.bytes[end + stop..].fill(END);
        }
        Ok(options)
    }

    /// The options of a packet that arrived. None for ones it may not have.
    pub fn received(data: &[u8]) -> Option<Self> {
        let sound = each(data).all(|found| found.is_some_and(|(at, _, len)| Self::sound(&data[at..at + len])));
        if sound { Self::copy(data) } else { None }
    }

    fn copy(data: &[u8]) -> Option<Self> {
        let mut options = Self::NONE;
        options.bytes.get_mut(..data.len())?.copy_from_slice(data);
        options.len = data.len().next_multiple_of(4) as u8;
        Some(options)
    }

    /// Whether `option`, whose length is right, has room for the entry its
    /// pointer is at, or is full.
    fn sound(option: &[u8]) -> bool {
        let len = option.len();
        let Some(pointer) = option.get(2).map(|&pointer| usize::from(pointer)) else {
            // Those that have a pointer are longer.
            return !is_route(option[0]) && !matches!(option[0], RECORD_ROUTE | TIME_STAMP);
        };
        match option[0] {
            kind if is_route(kind) => len >= 7 && len % 4 == 3 && pointer >= 4,
            RECORD_ROUTE => pointer >= 4 && (pointer > len || pointer + 3 <= len),
            TIME_STAMP => {
                let Some(flags) = option.get(3) else { return false };
                let entry = match flags & 15 {
                    TIMES => 4,
                    WITH_ADDRESS | PRESPECIFIED => 8,
                    _ => return false,
                };
                pointer >= 5 && (pointer > len || pointer + entry - 1 <= len)
            }
            ROUTER_ALERT => len >= 4,
            _ => true,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn find(&self, wanted: impl Fn(u8) -> bool) -> Option<Found> {
        each(self.bytes()).flatten().find(|(_, kind, _)| wanted(*kind))
    }

    /// Whether the packet is to go by a way its sender chose.
    pub fn is_routed(&self) -> bool {
        self.find(is_route).is_some()
    }

    /// Where a packet to `dst` goes first: the first address of the source
    /// route, if there is one.
    pub fn first_hop(&self, dst: Address) -> Address {
        self.find(is_route).map_or(dst, |(at, ..)| self.address(at + 3))
    }

    fn address(&self, at: usize) -> Address {
        core::array::from_fn(|n| self.bytes[at + n])
    }

    /// The options with which a packet from `src` to `dst` leaves for
    /// `first_hop`: the rest of the source route has the destination as its
    /// last address, and this host is in the records.
    pub fn leaving(&self, src: Address, dst: Address, own: impl Fn(Address) -> bool, now: u32) -> Self {
        let mut options = *self;
        if let Some((at, _, len)) = self.find(is_route) {
            options.bytes.copy_within(at + 7..at + len, at + 3);
            options.bytes[at + len - 4..at + len].copy_from_slice(&dst);
        }
        options.record(src, own, now);
        options
    }

    /// The options of a packet for this host, which came to `at`, with this host
    /// in the records.
    pub fn arrived(&self, at: Address, own: impl Fn(Address) -> bool, now: u32) -> Self {
        let mut options = *self;
        for (start, kind, len) in each(self.bytes()).flatten() {
            // One more host found no room, as far as four bits count.
            let option = &mut options.bytes[start..start + len];
            if kind == TIME_STAMP && usize::from(option[2]) > len && option[3] >> 4 != 15 {
                option[3] += 16;
            }
        }
        options.record(at, own, now);
        options
    }

    /// Put this host in the records of the route and of the times, where there
    /// is room: its address `at`, and `now`, the milliseconds since midnight
    /// UT. `own` tells which addresses are its own.
    fn record(&mut self, at: Address, own: impl Fn(Address) -> bool, now: u32) {
        let copy = *self;
        for (start, kind, len) in each(copy.bytes()).flatten() {
            let option = &mut self.bytes[start..start + len];
            let pointer = option.get(2).map_or(0, |&pointer| usize::from(pointer));
            let entry = pointer.wrapping_sub(1);
            match kind {
                RECORD_ROUTE if pointer <= len => {
                    option[entry..entry + 4].copy_from_slice(&at);
                    option[2] += 4;
                }
                TIME_STAMP if pointer <= len => {
                    let mut time = entry;
                    match option[3] & 15 {
                        TIMES => {}
                        WITH_ADDRESS => {
                            option[entry..entry + 4].copy_from_slice(&at);
                            time += 4;
                        }
                        _ if own(copy.address(start + entry)) => time += 4,
                        _ => continue,
                    }
                    option[time..time + 4].copy_from_slice(&now.to_be_bytes());
                    option[2] = (time + 5) as u8;
                }
                _ => {}
            }
        }
    }

    /// What a reply to a packet with these returns: the records.
    pub fn returned(&self) -> Self {
        let mut options = Self::NONE;
        let mut end = 0;
        for (at, kind, len) in each(self.bytes()).flatten() {
            if matches!(kind, RECORD_ROUTE | TIME_STAMP) {
                options.bytes[end..end + len].copy_from_slice(&self.bytes[at..at + len]);
                end += len;
            }
        }
        options.len = end.next_multiple_of(4) as u8;
        options
    }

    /// The options of each fragment behind the first: the others are blank.
    pub fn later(&self) -> Self {
        let mut options = *self;
        for (at, kind, len) in each(self.bytes()).flatten() {
            if kind & COPIED == 0 {
                options.bytes[at..at + len].fill(NOP);
            }
        }
        options
    }
}
