//! The Link Aggregation Control Protocol for one port of a bond: IEEE 802.1AX-2008
//! section 5.4, which was clause 43 of IEEE 802.3. Pure state: `bonding.rs` holds a
//! `Port` for each member of a bond, tells it what came and what time it is, and sends
//! what `poll` gives. The boot manager for bare metal has a `Port` of this file too
//! (`scripts/metal/efi-stub/src/group.rs`).
//!
//! This end is always active: it speaks without being spoken to. Collecting and
//! distributing are separate (section 5.4.15, independent control), so nothing goes to a
//! partner that does not collect yet.
//!
//! A port whose partner says nothing for three seconds is on its own: it has the
//! default partner, which aggregates with nobody, and carries alone. That is how a bond
//! works with a switch that does not speak the protocol.
//!
//! The protocol has nothing for a partner that speaks and never agrees, but for telling
//! an administrator. Here such a port waits no longer than for a silent one: from then on
//! it may carry by itself (`waited`), which a bond falls back on while no group carries.

use super::ethernet::ETHERNET_HEADER_SIZE;

pub type Mac = [u8; 6];

/// The Slow Protocols' Ethernet type and group (IEEE 802.3 annex 57A), which no bridge
/// passes on.
pub const ETHERTYPE_SLOW: u16 = 0x8809;
pub const SLOW_GROUP: Mac = [0x01, 0x80, 0xc2, 0x00, 0x00, 0x02];
/// A whole frame with a message, without its check sequence.
pub const FRAME: usize = ETHERNET_HEADER_SIZE + MESSAGE;
const MESSAGE: usize = 110;
/// Behind both sides, what the collector says of itself.
const COLLECTOR: usize = 16;

const SUBTYPE_LACP: u8 = 1;
const SUBTYPE_MARKER: u8 = 2;
/// The Marker protocol's two kinds (section 5.3.3).
const MARKER: u8 = 1;
const MARKER_RESPONSE: u8 = 2;
const MARKER_INFORMATION: u8 = 16;

// A port's state as the messages carry it (section 5.4.2).
pub const ACTIVE: u8 = 0x01;
pub const SHORT_TIMEOUT: u8 = 0x02;
pub const AGGREGATES: u8 = 0x04;
pub const IN_SYNC: u8 = 0x08;
pub const COLLECTS: u8 = 0x10;
pub const DISTRIBUTES: u8 = 0x20;
pub const DEFAULTED: u8 = 0x40;
pub const EXPIRED: u8 = 0x80;

// Section 5.4.4, in milliseconds. A timeout is three periods.
const FAST_PERIOD: u64 = 1_000;
const SLOW_PERIOD: u64 = 30_000;
const SHORT_TIMEOUT_TIME: u64 = 3 * FAST_PERIOD;
const LONG_TIMEOUT_TIME: u64 = 3 * SLOW_PERIOD;
/// How long a port waits for others that could join its group with it.
const WAIT: u64 = 2_000;
/// At most this many messages leave in a second (section 5.4.16).
const BURST: usize = 3;

/// What one end of a link says of itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Side {
    pub system_priority: u16,
    pub system: Mac,
    pub key: u16,
    pub port_priority: u16,
    pub port: u16,
    pub state: u8,
}

const SIDE: usize = 20;

impl Side {
    fn read(bytes: &[u8]) -> Option<Self> {
        let half = |at: usize| Some(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]));
        Some(Self {
            system_priority: half(2)?,
            system: bytes.get(4..10)?.try_into().ok()?,
            key: half(10)?,
            port_priority: half(12)?,
            port: half(14)?,
            state: *bytes.get(16)?,
        })
    }

    fn write(&self, kind: u8) -> [u8; SIDE] {
        let mut bytes = [0; SIDE];
        bytes[..2].copy_from_slice(&[kind, SIDE as u8]);
        bytes[2..4].copy_from_slice(&self.system_priority.to_be_bytes());
        bytes[4..10].copy_from_slice(&self.system);
        bytes[10..12].copy_from_slice(&self.key.to_be_bytes());
        bytes[12..14].copy_from_slice(&self.port_priority.to_be_bytes());
        bytes[14..16].copy_from_slice(&self.port.to_be_bytes());
        bytes[16] = self.state;
        bytes
    }

    pub fn has(&self, state: u8) -> bool {
        self.state & state == state
    }

    /// Whether the two are the same port with the same mind about aggregation: all that
    /// a choice of a group rests on.
    fn is(&self, other: &Self) -> bool {
        let told = |side: &Self| Self { state: side.state & AGGREGATES, ..*side };
        told(self) == told(other)
    }
}

/// The group that a port can be in: those of one group have the same (section
/// 5.4.11's Link Aggregation Group Identifier). `port` is 0 but for a port that
/// aggregates with nobody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub key: u16,
    pub partner_priority: u16,
    pub partner: Mac,
    pub partner_key: u16,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Receive {
    /// It has no link, or its bond does not run.
    Disabled,
    /// Nothing came in time, or yet. It has until the time to come.
    Expired(u64),
    /// Nothing came after that either.
    Defaulted,
    /// The partner is known, until this time.
    Current(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mux {
    Detached,
    /// For others to join, until this time.
    Waiting(u64),
    Attached,
    Collecting,
    Distributing,
}

#[derive(Clone, Debug)]
pub struct Port {
    /// This end, as the next message says it.
    pub actor: Side,
    /// The other end, as it said, or as it is taken to be.
    pub partner: Side,
    receive: Receive,
    mux: Mux,
    /// Something is to be told now.
    need: bool,
    /// When the next message leaves without that.
    periodic: u64,
    /// When the last ones left.
    sent: [Option<u64>; BURST],
    /// A marker to answer.
    marker: Option<[u8; MESSAGE]>,
    /// Until when its partner has time to agree, since its link came.
    patience: Option<u64>,
}

/// The partner of a port that hears none: one that aggregates with nobody and takes all.
const NOBODY: Side = Side {
    system_priority: 0,
    system: [0; 6],
    key: 0,
    port_priority: 0,
    port: 0,
    state: IN_SYNC | COLLECTS | DISTRIBUTES,
};

impl Port {
    /// The port with this number, 1 or more, of the bond with the address `system`.
    pub fn new(system: Mac, port: u16, fast: bool) -> Self {
        let timeout = if fast { SHORT_TIMEOUT } else { 0 };
        let actor = Side {
            system_priority: 0xffff,
            system,
            key: 1,
            port_priority: 0xff,
            port,
            state: ACTIVE | AGGREGATES | timeout,
        };
        Self {
            actor,
            partner: Side::default(),
            receive: Receive::Disabled,
            mux: Mux::Detached,
            need: false,
            periodic: 0,
            sent: [None; BURST],
            marker: None,
            patience: None,
        }
    }

    /// Its link came or went, or its bond did.
    pub fn enable(&mut self, on: bool, now: u64) {
        if on == (self.receive != Receive::Disabled) {
            return;
        }
        self.detach();
        self.partner = Side::default();
        self.actor.state &= !(DEFAULTED | EXPIRED);
        self.marker = None;
        self.patience = on.then_some(now + SHORT_TIMEOUT_TIME);
        if on {
            self.expire(now);
            (self.need, self.periodic) = (true, now + FAST_PERIOD);
        } else {
            self.receive = Receive::Disabled;
        }
    }

    /// Say from now on that this end wants to hear every second, or every 30.
    pub fn set_fast(&mut self, fast: bool) {
        let state = self.actor.state & !SHORT_TIMEOUT | if fast { SHORT_TIMEOUT } else { 0 };
        self.need |= state != self.actor.state;
        self.actor.state = state;
    }

    /// The bond has another address.
    pub fn set_system(&mut self, system: Mac) {
        if self.actor.system != system {
            self.actor.system = system;
            self.detach();
        }
    }

    fn expire(&mut self, now: u64) {
        self.receive = Receive::Expired(now + SHORT_TIMEOUT_TIME);
        self.partner.state = self.partner.state & !IN_SYNC | SHORT_TIMEOUT;
        self.actor.state |= EXPIRED;
        // It is to be asked at once and often now.
        self.periodic = self.periodic.min(now + FAST_PERIOD);
    }

    fn detach(&mut self) {
        self.mux = Mux::Detached;
        self.tell(self.actor.state & !(IN_SYNC | COLLECTS | DISTRIBUTES));
    }

    fn tell(&mut self, state: u8) {
        self.need |= state != self.actor.state;
        self.actor.state = state;
    }

    /// Take `frame`, of `ETHERTYPE_SLOW`. One that was not sent to the protocols' group
    /// can come from beyond the link, and changes nothing. Nor does one whose parts do not
    /// have the lengths they should. The version, the parts' types, and what is reserved are
    /// not looked at, as the standard demands (section 6.4.12 in draft 4.54 of its revision):
    /// a later version has other ones.
    ///
    /// One from this bond itself comes through a switch that passes such frames on, or by
    /// a cable from port to port. It is no partner's word.
    pub fn received(&mut self, frame: &[u8], now: u64) {
        let Some(message) = frame.get(ETHERNET_HEADER_SIZE..FRAME) else { return };
        if self.receive == Receive::Disabled || !frame.starts_with(&SLOW_GROUP) {
            return;
        }
        match message[0] {
            SUBTYPE_LACP => {
                let lengths = [3, 3 + SIDE, 3 + 2 * SIDE].map(|at| usize::from(message[at]));
                let (actor, partner) = (Side::read(&message[2..]), Side::read(&message[2 + SIDE..]));
                if let (Some(actor), Some(partner), [SIDE, SIDE, COLLECTOR]) = (actor, partner, lengths) {
                    if actor.system != self.actor.system {
                        self.heard(actor, partner, now);
                    }
                }
            }
            SUBTYPE_MARKER if message[2..4] == [MARKER, MARKER_INFORMATION] => {
                self.marker = message.try_into().ok();
            }
            _ => {}
        }
    }

    /// The partner says that it is `them`, and that this end is `us` (section 5.4.9,
    /// CURRENT).
    fn heard(&mut self, them: Side, us: Side, now: u64) {
        if !them.is(&self.partner) {
            self.detach();
        }
        const SHARED: u8 = ACTIVE | SHORT_TIMEOUT | AGGREGATES | IN_SYNC;
        let knows = us.is(&self.actor);
        if !knows || (us.state ^ self.actor.state) & SHARED != 0 {
            self.need = true;
        }
        self.actor.state &= !(DEFAULTED | EXPIRED);
        self.partner = them;
        // It is in sync when it says so and means this port, or aggregates with nobody.
        if !(knows || !them.has(AGGREGATES)) {
            self.partner.state &= !IN_SYNC;
        }
        let timeout = if self.actor.has(SHORT_TIMEOUT) { SHORT_TIMEOUT_TIME } else { LONG_TIMEOUT_TIME };
        self.receive = Receive::Current(now + timeout);
        self.periodic = self.periodic.min(now + self.period());
    }

    fn period(&self) -> u64 {
        if self.partner.has(SHORT_TIMEOUT) { FAST_PERIOD } else { SLOW_PERIOD }
    }

    /// The group that it is in, once it is known whether there is a partner.
    pub fn group(&self) -> Option<Group> {
        if !matches!(self.receive, Receive::Current(_) | Receive::Defaulted) {
            return None;
        }
        let alone = !self.partner.has(AGGREGATES);
        Some(Group {
            key: self.actor.key,
            partner_priority: self.partner.system_priority,
            partner: self.partner.system,
            partner_key: self.partner.key,
            port: if alone { self.actor.port } else { 0 },
        })
    }

    /// Whether frames that come by it count, and whether frames may go by it.
    pub fn collects(&self) -> bool {
        matches!(self.mux, Mux::Collecting | Mux::Distributing)
    }

    pub fn distributes(&self) -> bool {
        self.mux == Mux::Distributing
    }

    /// Whether its partner had its time to agree, or to be silent: it may carry by itself
    /// if nothing else does.
    pub fn waited(&self) -> bool {
        self.receive != Receive::Disabled && self.patience.is_none()
    }

    /// Let the time pass to `now`.
    fn pass(&mut self, now: u64) {
        self.patience = self.patience.filter(|until| now < *until);
        match self.receive {
            Receive::Current(until) if until <= now => self.expire(now),
            Receive::Expired(until) if until <= now => {
                self.receive = Receive::Defaulted;
                if !self.partner.is(&NOBODY) {
                    self.detach();
                }
                self.partner = NOBODY;
                self.actor.state = self.actor.state & !EXPIRED | DEFAULTED;
            }
            _ => {}
        }
        // One step of the multiplexer can bring the next (section 5.4.15).
        loop {
            let group = self.group();
            let in_sync = self.partner.has(IN_SYNC);
            let state = self.actor.state;
            let next = match self.mux {
                Mux::Detached if group.is_none() => return,
                // Nobody will join a port that is alone.
                Mux::Detached => Mux::Waiting(if self.partner.has(AGGREGATES) { now + WAIT } else { now }),
                Mux::Waiting(until) if until <= now => {
                    self.tell(state | IN_SYNC);
                    Mux::Attached
                }
                Mux::Attached if in_sync => {
                    self.tell(state | COLLECTS);
                    Mux::Collecting
                }
                Mux::Collecting | Mux::Distributing if !in_sync => {
                    self.tell(state & !(COLLECTS | DISTRIBUTES));
                    Mux::Attached
                }
                Mux::Collecting if self.partner.has(COLLECTS) => {
                    self.tell(state | DISTRIBUTES);
                    Mux::Distributing
                }
                Mux::Distributing if !self.partner.has(COLLECTS) => {
                    self.tell(state & !DISTRIBUTES);
                    Mux::Collecting
                }
                _ => return,
            };
            self.mux = next;
        }
    }

    /// Whether a message may leave now, and else when.
    fn room(&self, now: u64) -> Result<(), u64> {
        match self.sent[0] {
            Some(first) if now < first + FAST_PERIOD => Err(first + FAST_PERIOD),
            _ => Ok(()),
        }
    }

    /// Do what is due at `now`, and give the next frame to send from the address `from`,
    /// until there is none.
    pub fn poll(&mut self, from: &Mac, now: u64) -> Option<[u8; FRAME]> {
        if self.receive == Receive::Disabled {
            return None;
        }
        self.pass(now);
        self.need |= self.periodic <= now;
        if !(self.need || self.marker.is_some()) || self.room(now).is_err() {
            return None;
        }
        let mut frame = [0; FRAME];
        frame[..6].copy_from_slice(&SLOW_GROUP);
        frame[6..12].copy_from_slice(from);
        frame[12..ETHERNET_HEADER_SIZE].copy_from_slice(&ETHERTYPE_SLOW.to_be_bytes());
        let message = &mut frame[ETHERNET_HEADER_SIZE..];
        if core::mem::take(&mut self.need) {
            message[..2].copy_from_slice(&[SUBTYPE_LACP, 1]);
            message[2..2 + SIDE].copy_from_slice(&self.actor.write(1));
            message[2 + SIDE..2 + 2 * SIDE].copy_from_slice(&self.partner.write(2));
            // The collector's information: it adds no delay.
            message[2 + 2 * SIDE..4 + 2 * SIDE].copy_from_slice(&[3, COLLECTOR as u8]);
            self.periodic = now + self.period();
        } else if let Some(marker) = self.marker.take() {
            message.copy_from_slice(&marker);
            message[2] = MARKER_RESPONSE;
        }
        self.sent.rotate_left(1);
        self.sent[BURST - 1] = Some(now);
        Some(frame)
    }

    /// When `poll` next has something to do.
    pub fn due(&self) -> Option<u64> {
        let receive = match self.receive {
            Receive::Disabled => return None,
            Receive::Expired(until) | Receive::Current(until) => until,
            Receive::Defaulted => u64::MAX,
        };
        let mux = if let Mux::Waiting(until) = self.mux { until } else { u64::MAX };
        let told = if self.need || self.marker.is_some() { 0 } else { self.periodic };
        let told = self.room(told).err().unwrap_or(told);
        Some(receive.min(mux).min(told).min(self.patience.unwrap_or(u64::MAX)))
    }
}
