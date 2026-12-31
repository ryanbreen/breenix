//! What a bond decides: which of its ports carry, by which one a frame leaves, and from
//! which ones frames count. Pure state, which `bond.rs` holds and carries out.
//!
//! Sources: the kernel's published document on bonding (the modes, the options, and the
//! formulas of the hashes), IEEE 802.1AX-2008 for mode 802.3ad (`lacp.rs`), and
//! black-box runs of Linux 7.0's bond in a container for its files, its defaults, and
//! which change it refuses when.

use core::fmt::{self, Write};

use super::ethernet::{ETHERNET_HEADER_SIZE, ETHERTYPE_IPV4, ETHERTYPE_IPV6};
use super::interface::{self, CARDS};
use super::lacp::{self, Group, Mac, FRAME};
use crate::syscall::errno::{EBUSY, EINVAL, ENODEV, EOPNOTSUPP};

/// The modes, by the numbers of the published interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    RoundRobin = 0,
    ActiveBackup = 1,
    Xor = 2,
    Broadcast = 3,
    Lacp = 4,
}

impl Mode {
    const ALL: [(Self, &'static str, &'static str); 5] = [
        (Self::RoundRobin, "balance-rr", "load balancing (round-robin)"),
        (Self::ActiveBackup, "active-backup", "fault-tolerance (active-backup)"),
        (Self::Xor, "balance-xor", "load balancing (xor)"),
        (Self::Broadcast, "broadcast", "fault-tolerance (broadcast)"),
        (Self::Lacp, "802.3ad", "IEEE 802.3ad Dynamic link aggregation"),
    ];

    pub fn of(number: u32) -> Option<Self> {
        Self::ALL.get(number as usize).map(|(mode, ..)| *mode)
    }

    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }

    fn hashes(self) -> bool {
        matches!(self, Self::Xor | Self::Lacp)
    }
}

/// Which of a frame's fields choose its port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Layer2 = 0,
    Layer34 = 1,
    Layer23 = 2,
}

impl Hash {
    const ALL: [(Self, &'static str); 3] =
        [(Self::Layer2, "layer2"), (Self::Layer34, "layer3+4"), (Self::Layer23, "layer2+3")];

    pub fn of(number: u32) -> Option<Self> {
        Self::ALL.get(number as usize).map(|(hash, _)| *hash)
    }

    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }

    /// The number of `frame`'s flow, by the document's formulas. The parts of a packet in
    /// fragments have no ports, so they are one flow by their addresses.
    fn value(self, frame: &[u8]) -> u32 {
        let Some((header, packet)) = frame.split_at_checked(ETHERNET_HEADER_SIZE) else { return 0 };
        let kind = u16::from_be_bytes([header[12], header[13]]);
        let hardware = u32::from(header[5]) ^ u32::from(header[11]) ^ u32::from(kind);
        let words = |from: usize, to: usize| {
            let words = packet.get(from..to)?.chunks_exact(4);
            Some(words.fold(0, |sum, word| sum ^ u32::from_be_bytes([word[0], word[1], word[2], word[3]])))
        };
        // The addresses, the protocol, and where its header is.
        let ip = match (kind, packet.first()) {
            _ if self == Self::Layer2 => None,
            (ETHERTYPE_IPV4, Some(first)) if packet.len() >= 20 => {
                let whole = u16::from_be_bytes([packet[6], packet[7]]) & 0x3fff == 0;
                Some((words(12, 20), if whole { packet[9] } else { 0 }, usize::from(first & 0xf) * 4))
            }
            (ETHERTYPE_IPV6, _) if packet.len() >= 40 => Some((words(8, 40), packet[6], 40)),
            _ => None,
        };
        let Some((Some(addresses), protocol, at)) = ip else { return hardware };
        const TCP: u8 = 6;
        const UDP: u8 = 17;
        let first = match self {
            Self::Layer34 if matches!(protocol, TCP | UDP) => words(at, at + 4).unwrap_or(0),
            Self::Layer34 => 0,
            _ => hardware,
        };
        let sum = first ^ addresses;
        let sum = sum ^ sum >> 16;
        let sum = sum ^ sum >> 8;
        if self == Self::Layer34 { sum >> 1 } else { sum }
    }
}

/// How the group that carries is chosen (`ad_select`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Select {
    Stable = 0,
    Bandwidth = 1,
    Count = 2,
}

impl Select {
    const ALL: [(Self, &'static str); 3] =
        [(Self::Stable, "stable"), (Self::Bandwidth, "bandwidth"), (Self::Count, "count")];

    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].1
    }
}

/// The options of a bond.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    /// How often the links are looked at, in milliseconds: 0 for never, and then each
    /// counts as up. A driver here tells of a change when it comes, so a longer time
    /// delays nothing but `up_delay` and `down_delay`, which it rounds.
    pub monitor: u32,
    pub up_delay: u32,
    pub down_delay: u32,
    pub least_links: u32,
    pub hash: Hash,
    /// The partner is to speak each second, and not each 30.
    pub fast: bool,
    pub select: Select,
    /// The port that is the active one while it works.
    pub primary: Option<u8>,
}

impl Settings {
    pub const DEFAULT: Self = Self {
        mode: Mode::RoundRobin,
        monitor: 100,
        up_delay: 0,
        down_delay: 0,
        least_links: 0,
        hash: Hash::Layer2,
        fast: false,
        select: Select::Stable,
        primary: None,
    };

    /// `delay`, rounded down to whole looks.
    fn whole(&self, delay: u32) -> u32 {
        delay - delay.checked_rem(self.monitor).unwrap_or(delay)
    }
}

/// One change of the options, as a request has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Mode(u32),
    Monitor(u32),
    UpDelay(u32),
    DownDelay(u32),
    LeastLinks(u32),
    Hash(u32),
    Fast(u32),
    Select(u32),
    /// The port of a card, or none.
    Primary(Option<u8>),
    Active(Option<u8>),
}

/// What is told of a bond or of a port of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Bond {
        settings: Settings,
        active: Option<u8>,
        /// The number of the group that carries, how many ports it has, and itself.
        group: Option<(u16, u16, Group)>,
        ports: [Option<u8>; CARDS],
    },
    Port {
        carries: bool,
        mii: u8,
        failures: u32,
        /// The card's own.
        mac: Mac,
        /// The number of its group, and what both ends said last of themselves.
        group: Option<(u16, u8, u8)>,
    },
}

impl Shown {
    /// The files of `bonding/`, or of `bonding_slave/`, in sysfs, by their names, with the
    /// names that `name` gives the ports of a bond, which has a link or not.
    pub fn files(&self, linked: bool, name: &dyn Fn(u8) -> interface::Name, each: &mut dyn FnMut(&str, fmt::Arguments<'_>)) {
        // Of no port it says nothing at all.
        let port = |port: Option<u8>| Line(port.map(|port| Text(name(port))));
        match *self {
            Self::Bond { settings: set, active, group, ports } => {
                each("active_slave", format_args!("{}", port(active)));
                if let Some((number, count, group)) = group {
                    each("ad_actor_key", format_args!("{}\n", group.key));
                    each("ad_aggregator", format_args!("{number}\n"));
                    each("ad_num_ports", format_args!("{count}\n"));
                    each("ad_partner_key", format_args!("{}\n", group.partner_key));
                    each("ad_partner_mac", format_args!("{}\n", Hardware(group.partner)));
                }
                each("ad_select", format_args!("{} {}\n", set.select.name(), set.select as u8));
                each("downdelay", format_args!("{}\n", set.down_delay));
                each("lacp_active", format_args!("on 1\n"));
                each("lacp_rate", format_args!("{}\n", if set.fast { "fast 1" } else { "slow 0" }));
                each("mii_status", format_args!("{}\n", if linked { "up" } else { "down" }));
                each("miimon", format_args!("{}\n", set.monitor));
                each("min_links", format_args!("{}\n", set.least_links));
                each("mode", format_args!("{} {}\n", set.mode.name(), set.mode as u8));
                each("primary", format_args!("{}", port(set.primary)));
                let [a, b, c, d] = ports.map(|port| Word(port.map(|port| Text(name(port)))));
                each("slaves", format_args!("{a}{b}{c}{d}\n"));
                each("updelay", format_args!("{}\n", set.up_delay));
                each("use_carrier", format_args!("1\n"));
                each("xmit_hash_policy", format_args!("{} {}\n", set.hash.name(), set.hash as u8));
            }
            Self::Port { carries, mii, failures, mac, group } => {
                if let Some((number, actor, partner)) = group {
                    each("ad_actor_oper_port_state", format_args!("{actor}\n"));
                    each("ad_aggregator_id", format_args!("{number}\n"));
                    each("ad_partner_oper_port_state", format_args!("{partner}\n"));
                }
                each("link_failure_count", format_args!("{failures}\n"));
                each("mii_status", format_args!("{}\n", mii_name(mii)));
                each("perm_hwaddr", format_args!("{}\n", Hardware(mac)));
                each("queue_id", format_args!("0\n"));
                each("state", format_args!("{}\n", if carries { "active" } else { "backup" }));
            }
        }
    }
}

/// Why a change is refused: the errno, and the reason in words.
pub type Refused = (i32, &'static str);

const NO_SUCH_VALUE: Refused = (EINVAL, "The option has no such value here");
const HAS_PORTS: Refused = (EBUSY, "The bond has ports, and this option is set without any");
const IS_UP: Refused = (EBUSY, "The bond is up, and this option is set while it is down");
const NOT_IN_MODE: Refused = (EOPNOTSUPP, "The bond's mode does not have this option");
const NOT_A_PORT: Refused = (EINVAL, "That link is not a port of the bond");

/// What the monitor makes of a port's link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mii {
    Up,
    /// It is gone, and counts until this time.
    GoingDown(u64),
    Down,
    /// It is back, and counts from this time.
    GoingBack(u64),
}

#[derive(Clone, Debug)]
pub struct Member {
    /// The port's number among the cards'.
    pub port: u8,
    /// The address of its card.
    pub mac: Mac,
    linked: bool,
    mii: Mii,
    pub failures: u32,
    pub lacp: lacp::Port,
}

impl Member {
    /// Whether it counts as having a link.
    pub fn works(&self) -> bool {
        matches!(self.mii, Mii::Up | Mii::GoingDown(_))
    }

    /// `mii_status`, by the published numbers.
    pub fn mii(&self) -> u8 {
        match self.mii {
            Mii::Up => 0,
            Mii::GoingDown(_) => 1,
            Mii::Down => 2,
            Mii::GoingBack(_) => 3,
        }
    }

    fn look(&mut self, settings: &Settings, first: bool, now: u64) {
        let linked = self.linked || settings.monitor == 0;
        let until = |delay: u32| now + u64::from(settings.whole(delay));
        self.mii = match (self.mii, linked) {
            (Mii::Up, false) => Mii::GoingDown(until(settings.down_delay)),
            (Mii::GoingDown(_), true) => Mii::Up,
            (Mii::Down, true) => Mii::GoingBack(until(settings.up_delay)),
            (Mii::GoingBack(_), false) => Mii::Down,
            (mii, _) => mii,
        };
        match self.mii {
            Mii::GoingDown(until) if until <= now => {
                self.mii = Mii::Down;
                self.failures += 1;
            }
            // Without another one nothing is gained by waiting.
            Mii::GoingBack(until) if until <= now || first => self.mii = Mii::Up,
            _ => {}
        }
    }
}

/// Where frames go and which count: what the packets' paths need of a bond, in one word,
/// so that they take no lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    mode: Mode,
    hash: Hash,
    /// The ports that carry, the first `count` of them.
    ports: [u8; CARDS],
    count: u8,
    /// A bit for each port whose frames count.
    takes: u8,
}

impl Plan {
    pub const NONE: Self =
        Self { mode: Mode::RoundRobin, hash: Hash::Layer2, ports: [0; CARDS], count: 0, takes: 0 };

    pub fn pack(self) -> u64 {
        let ports = self.ports.iter().rev().fold(0, |word, port| word << 4 | u64::from(*port));
        ports | u64::from(self.takes) << 32 | u64::from(self.count) << 40 | (self.mode as u64) << 48
            | (self.hash as u64) << 56
    }

    pub fn unpack(word: u64) -> Self {
        let byte = |at: u32| u32::from((word >> at) as u8);
        Self {
            mode: Mode::of(byte(48)).unwrap_or(Mode::RoundRobin),
            hash: Hash::of(byte(56)).unwrap_or(Hash::Layer2),
            ports: core::array::from_fn(|at| (word >> (4 * at)) as u8 & 0xf),
            count: (byte(40) as u8).min(CARDS as u8),
            takes: byte(32) as u8,
        }
    }

    pub fn ports(&self) -> &[u8] {
        &self.ports[..usize::from(self.count)]
    }

    /// Whether each frame leaves by one port.
    pub fn is_single(&self) -> bool {
        self.count == 1 || self.count != 0 && self.mode != Mode::Broadcast
    }

    /// Whether a frame that came by `port` counts: another would be there twice.
    pub fn takes(&self, port: u8) -> bool {
        self.takes & 1 << port != 0
    }

    /// The ports by which the frame leaves that starts with `head`, `turn` being another
    /// number for each. All frames of one connection leave by one port, in every mode but
    /// round robin, as long as the plan is this one.
    pub fn picks(&self, head: &[u8], turn: impl FnOnce() -> u32) -> &[u8] {
        let ports = self.ports();
        let number = match self.mode {
            _ if ports.len() < 2 => return ports,
            Mode::Broadcast => return ports,
            Mode::RoundRobin => turn(),
            Mode::ActiveBackup => 0,
            Mode::Xor | Mode::Lacp => self.hash.value(head),
        };
        core::slice::from_ref(&ports[number as usize % ports.len()])
    }

    /// The port by which the frame leaves that starts with `head`, where the addresses and
    /// the ports of its packet are all that decides.
    pub fn picks_by_ports(&self, head: &[u8]) -> Option<u8> {
        let known = match self.mode {
            Mode::RoundRobin | Mode::Broadcast => false,
            Mode::ActiveBackup => true,
            Mode::Xor | Mode::Lacp => self.hash == Hash::Layer34,
        };
        known.then(|| self.picks(head, || 0).first().copied())?
    }
}

/// A bond.
#[derive(Clone, Debug)]
pub struct Bond {
    pub settings: Settings,
    /// Its address: the first port's, and before that one of its own.
    pub mac: Mac,
    up: bool,
    /// In the order in which they came.
    members: [Option<Member>; CARDS],
    /// The port that carries in active-backup.
    active: Option<u8>,
    /// The group that carries in 802.3ad.
    group: Option<Group>,
    /// The port that carries alone there while no group does.
    lone: Option<u8>,
}

impl Bond {
    pub fn new(mac: Mac) -> Self {
        Self {
            settings: Settings::DEFAULT,
            mac,
            up: false,
            members: [const { None }; CARDS],
            active: None,
            group: None,
            lone: None,
        }
    }

    pub fn members(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().flatten()
    }

    pub fn member(&self, port: u8) -> Option<&Member> {
        self.members().find(|member| member.port == port)
    }

    /// Take `port` in, whose card has the address `mac`. A port of a bond already is
    /// `EBUSY`.
    pub fn add(&mut self, port: u8, mac: Mac, linked: bool, now: u64) -> Result<(), Refused> {
        if self.member(port).is_some() {
            return Err((EBUSY, "The link is a port of a bond already"));
        }
        if self.members().next().is_none() {
            self.mac = mac;
        }
        let mut member = Member {
            port,
            mac,
            linked,
            mii: Mii::Down,
            failures: 0,
            // Its number in the protocol starts at 1.
            lacp: lacp::Port::new(self.mac, u16::from(port) + 1, self.settings.fast),
        };
        if linked || self.settings.monitor == 0 {
            member.mii = Mii::Up;
        }
        let free = self.members.iter_mut().find(|slot| slot.is_none());
        *free.ok_or((EBUSY, "The bond has no room for another port"))? = Some(member);
        self.settle(now);
        Ok(())
    }

    pub fn remove(&mut self, port: u8, now: u64) -> Result<(), Refused> {
        let at = self.members.iter().position(|slot| slot.as_ref().is_some_and(|member| member.port == port));
        self.members[at.ok_or((ENODEV, "The link is not a port of a bond"))?..].rotate_left(1);
        self.members[CARDS - 1] = None;
        if self.settings.primary == Some(port) {
            self.settings.primary = None;
        }
        self.settle(now);
        Ok(())
    }

    pub fn set_up(&mut self, up: bool, now: u64) {
        self.up = up;
        self.settle(now);
    }

    /// The link of `port` came or went, or its interface did.
    pub fn link(&mut self, port: u8, linked: bool, now: u64) {
        if let Some(member) = self.members.iter_mut().flatten().find(|member| member.port == port) {
            member.linked = linked;
        }
        self.settle(now);
    }

    /// Take `frame`, of the Slow Protocols, which came by `port`.
    pub fn received(&mut self, port: u8, frame: &[u8], now: u64) {
        if self.settings.mode != Mode::Lacp {
            return;
        }
        if let Some(member) = self.members.iter_mut().flatten().find(|member| member.port == port) {
            member.lacp.received(frame, now);
        }
    }

    pub fn change(&mut self, change: Change, now: u64) -> Result<(), Refused> {
        let (old, lacp) = (self.settings, self.settings.mode == Mode::Lacp);
        // Of the port that the change names, whether it is one, and whether it works.
        let (is_port, works) = match change {
            Change::Primary(Some(port)) | Change::Active(Some(port)) => {
                (self.member(port).is_some(), self.member(port).is_some_and(Member::works))
            }
            _ => (true, true),
        };
        let settings = &mut self.settings;
        match change {
            Change::Mode(mode) => {
                let mode = Mode::of(mode).ok_or((EOPNOTSUPP, "The bond has no such mode here"))?;
                if mode == old.mode {
                    return Ok(());
                }
                if self.members.iter().any(Option::is_some) {
                    return Err(HAS_PORTS);
                }
                if self.up {
                    return Err(IS_UP);
                }
                settings.mode = mode;
                // These two hear of a link by nothing else.
                if matches!(mode, Mode::Lacp | Mode::ActiveBackup) && settings.monitor == 0 {
                    settings.monitor = Settings::DEFAULT.monitor;
                }
            }
            Change::Monitor(0) if lacp => return Err(NO_SUCH_VALUE),
            Change::Monitor(time) => settings.monitor = time,
            Change::UpDelay(time) => settings.up_delay = time,
            Change::DownDelay(time) => settings.down_delay = time,
            Change::LeastLinks(links) => settings.least_links = links,
            Change::Hash(hash) => {
                settings.hash = Hash::of(hash).ok_or((EOPNOTSUPP, "The bond has no such hash here"))?;
            }
            Change::Fast(_) | Change::Select(_) if !lacp => return Err(NOT_IN_MODE),
            Change::Fast(_) | Change::Select(_) if self.up => return Err(IS_UP),
            Change::Fast(fast) => {
                settings.fast = match fast {
                    0 | 1 => fast == 1,
                    _ => return Err(NO_SUCH_VALUE),
                };
                let ports = self.members.iter_mut().flatten();
                ports.for_each(|member| member.lacp.set_fast(settings.fast));
            }
            Change::Select(select) => {
                settings.select = Select::ALL.get(select as usize).ok_or(NO_SUCH_VALUE)?.0;
            }
            Change::Primary(_) | Change::Active(_) if old.mode != Mode::ActiveBackup => return Err(NOT_IN_MODE),
            Change::Primary(_) | Change::Active(_) if !is_port => return Err(NOT_A_PORT),
            Change::Primary(port) => settings.primary = port,
            Change::Active(_) if !works => return Err((EINVAL, "That port has no link")),
            Change::Active(port) => self.active = port,
        }
        self.settings.up_delay = self.settings.whole(self.settings.up_delay);
        self.settings.down_delay = self.settings.whole(self.settings.down_delay);
        self.settle(now);
        Ok(())
    }

    /// Bring what the monitor and the protocol hold in line with what is known at `now`.
    fn settle(&mut self, now: u64) {
        let speaks = self.up && self.settings.mode == Mode::Lacp;
        let mut works = self.members().any(Member::works);
        for member in self.members.iter_mut().flatten() {
            member.look(&self.settings, !works, now);
            works |= member.works();
            member.lacp.set_system(self.mac);
            member.lacp.enable(speaks && member.works(), now);
        }
    }

    /// Do what is due at `now`, and give the next message to send, with its port, until
    /// there is none.
    pub fn poll(&mut self, now: u64) -> Option<(u8, [u8; FRAME])> {
        self.settle(now);
        self.members.iter_mut().flatten().find_map(|member| Some((member.port, member.lacp.poll(&member.mac, now)?)))
    }

    /// When `poll` next has something to do.
    pub fn due(&self) -> Option<u64> {
        let of = |member: &Member| {
            let mii = match member.mii {
                Mii::GoingDown(until) | Mii::GoingBack(until) => Some(until),
                Mii::Up | Mii::Down => None,
            };
            mii.into_iter().chain(member.lacp.due()).min()
        };
        self.members().filter_map(of).min()
    }

    /// Who carries now. The active port and the group are chosen here.
    pub fn plan(&mut self) -> Plan {
        let mut plan = Plan { mode: self.settings.mode, hash: self.settings.hash, ..Plan::NONE };
        if !self.up {
            return plan;
        }
        match self.settings.mode {
            Mode::ActiveBackup => self.active = self.choose_active(),
            Mode::Lacp => {
                self.group = self.choose_group();
                self.lone = if self.group.is_none() { self.choose_lone() } else { None };
            }
            _ => {}
        }
        let (mode, active, group, lone) = (self.settings.mode, self.active, self.group, self.lone);
        for member in self.members() {
            let (sends, takes) = match mode {
                Mode::ActiveBackup => (active == Some(member.port), active == Some(member.port)),
                Mode::Lacp if group.is_none() => (lone == Some(member.port), lone == Some(member.port)),
                Mode::Lacp => {
                    let carries = member.lacp.group() == group;
                    (carries && member.lacp.distributes(), carries && member.lacp.collects())
                }
                _ => (member.works(), member.works()),
            };
            if sends {
                plan.ports[usize::from(plan.count)] = member.port;
                plan.count += 1;
            }
            plan.takes |= u8::from(takes) << member.port;
        }
        if mode == Mode::Lacp && u32::from(plan.count) < self.settings.least_links {
            return Plan { count: 0, takes: 0, ..plan };
        }
        plan
    }

    fn choose_active(&self) -> Option<u8> {
        let works = |port: &u8| self.member(*port).is_some_and(Member::works);
        let first = self.members().find(|member| member.works()).map(|member| member.port);
        self.settings.primary.filter(works).or(self.active.filter(works)).or(first)
    }

    /// How many ports of `group` carry.
    fn carriers(&self, group: Group) -> usize {
        self.members().filter(|member| member.lacp.group() == Some(group) && member.lacp.distributes()).count()
    }

    /// The group that carries. One with a partner goes before a port that is alone, and
    /// then the one that is there stays, unless the options have the widest win. The
    /// speeds of the ports are not known here, so the widest has the most ports.
    fn choose_group(&self) -> Option<Group> {
        let worth = |group: Group| {
            let carriers = self.carriers(group);
            let is_now = self.group == Some(group);
            let width = if self.settings.select == Select::Stable && is_now { usize::MAX } else { carriers };
            (carriers != 0).then_some((group.port == 0, width, is_now))
        };
        let mut best = None;
        for group in self.members().filter_map(|member| member.lacp.group()) {
            let worth = worth(group);
            // Of equals the first.
            if worth > best.map(|(worth, _)| worth) {
                best = worth.map(|worth| (worth, group));
            }
        }
        best.map(|(_, group)| group)
    }

    /// The port that carries though no partner agreed, so that a bond with a link is never
    /// cut off for longer than a silent partner takes to be known as one. It is one port
    /// alone, so nothing comes twice. It stays the same one while it can.
    fn choose_lone(&self) -> Option<u8> {
        let waited = |port: &u8| self.member(*port).is_some_and(|member| member.lacp.waited());
        self.lone.filter(waited).or_else(|| self.members().map(|member| member.port).find(waited))
    }

    /// Whether the switch has to hear at once that another port carries: it takes each port
    /// for a link of its own.
    pub fn moves(&self) -> bool {
        match self.settings.mode {
            Mode::ActiveBackup => true,
            Mode::Lacp => self.group.is_none_or(|group| group.port != 0),
            _ => false,
        }
    }

    pub fn active(&self) -> Option<u8> {
        self.active.filter(|_| self.settings.mode == Mode::ActiveBackup)
    }

    /// The number of the group that `member` is in: that of its first port.
    pub fn group_number(&self, member: &Member) -> u16 {
        let group = member.lacp.group();
        let first = self.members().find(|other| group.is_some() && other.lacp.group() == group);
        first.unwrap_or(member).lacp.actor.port
    }

    /// The group that carries: its number, how many ports it has, and itself.
    pub fn carrying(&self) -> Option<(u16, u16, Group)> {
        let group = self.group.filter(|_| self.settings.mode == Mode::Lacp && self.up)?;
        let mut ports = self.members().filter(|member| member.lacp.group() == Some(group));
        let first = ports.next()?;
        Some((self.group_number(first), 1 + ports.count() as u16, group))
    }

    /// What is told of the port with this number, which `carries`, or of the bond, for any other.
    pub fn shown(&self, port: u8, carries: bool) -> Shown {
        let speaks = self.settings.mode == Mode::Lacp;
        match self.member(port) {
            None => {
                let mut ports = [None; CARDS];
                self.members().zip(&mut ports).for_each(|(member, port)| *port = Some(member.port));
                Shown::Bond { settings: self.settings, active: self.active(), group: self.carrying(), ports }
            }
            Some(member) => Shown::Port {
                carries,
                mii: member.mii(),
                failures: member.failures,
                mac: member.mac,
                group: speaks
                    .then(|| (self.group_number(member), member.lacp.actor.state, member.lacp.partner.state)),
            },
        }
    }

    /// /proc/net/bonding/ of this bond, which has a link or not, with the names that `name`
    /// gives its ports, and the Mb/s and full duplex that `speed` knows of a port, or of the
    /// bond without one.
    pub fn show(
        &self,
        out: &mut dyn Write,
        linked: bool,
        name: &dyn Fn(u8) -> interface::Name,
        speed: &dyn Fn(Option<u8>) -> Option<(u32, bool)>,
    ) -> fmt::Result {
        let set = &self.settings;
        let state = |up: bool| if up { "up" } else { "down" };
        let name = |port: u8| Text(name(port));
        writeln!(out, "Ethernet Channel Bonding Driver: Breenix\n")?;
        writeln!(out, "Bonding Mode: {}", Mode::ALL[set.mode as usize].2)?;
        if set.mode == Mode::ActiveBackup {
            match set.primary {
                Some(port) => writeln!(out, "Primary Slave: {} (primary_reselect always)", name(port))?,
                None => writeln!(out, "Primary Slave: None")?,
            }
            match self.active {
                Some(port) if linked => writeln!(out, "Currently Active Slave: {}", name(port))?,
                _ => writeln!(out, "Currently Active Slave: None")?,
            }
        }
        if set.mode.hashes() {
            writeln!(out, "Transmit Hash Policy: {} ({})", set.hash.name(), set.hash as u8)?;
        }
        writeln!(out, "MII Status: {}", state(linked))?;
        rate(out, speed(None))?;
        writeln!(out, "MII Polling Interval (ms): {}", set.monitor)?;
        writeln!(out, "Up Delay (ms): {}\nDown Delay (ms): {}", set.up_delay, set.down_delay)?;
        if set.mode == Mode::Lacp {
            writeln!(out, "\n802.3ad info\nLACP active: on\nLACP rate: {}", if set.fast { "fast" } else { "slow" })?;
            writeln!(out, "Min links: {}", set.least_links)?;
            writeln!(out, "Aggregator selection policy (ad_select): {}", set.select.name())?;
            writeln!(out, "System priority: 65535\nSystem MAC address: {}", Hardware(self.mac))?;
            match self.carrying() {
                Some((number, ports, group)) => {
                    writeln!(out, "Active Aggregator Info:\n\tAggregator ID: {number}\n\tNumber of ports: {ports}")?;
                    writeln!(out, "\tActor Key: {}\n\tPartner Key: {}", group.key, group.partner_key)?;
                    writeln!(out, "\tPartner Mac Address: {}", Hardware(group.partner))?;
                }
                None => match self.lone.filter(|_| linked) {
                    Some(port) => writeln!(out, "No partner agrees, so {} carries alone", name(port))?,
                    None => writeln!(out, "The bond has no active aggregator")?,
                },
            }
        }
        for member in self.members() {
            writeln!(out, "\nSlave Interface: {}\nMII Status: {}", name(member.port), mii_name(member.mii()))?;
            rate(out, speed(Some(member.port)))?;
            writeln!(out, "Link Failure Count: {}", member.failures)?;
            writeln!(out, "Permanent HW addr: {}\nSlave queue ID: 0", Hardware(member.mac))?;
            if set.mode == Mode::Lacp {
                writeln!(out, "Aggregator ID: {}", self.group_number(member))?;
                side(out, "details actor lacp pdu:", "port key", &member.lacp.actor)?;
                side(out, "details partner lacp pdu:", "oper key", &member.lacp.partner)?;
            }
        }
        Ok(())
    }
}

fn rate(out: &mut dyn Write, speed: Option<(u32, bool)>) -> fmt::Result {
    match speed {
        Some((mbps, full)) => writeln!(out, "Speed: {mbps} Mbps\nDuplex: {}", if full { "full" } else { "half" }),
        None => writeln!(out, "Speed: Unknown\nDuplex: Unknown"),
    }
}

fn mii_name(mii: u8) -> &'static str {
    ["up", "going down", "down", "going back"][usize::from(mii & 3)]
}

fn side(out: &mut dyn Write, title: &str, key: &str, side: &lacp::Side) -> fmt::Result {
    writeln!(out, "{title}\n    system priority: {}", side.system_priority)?;
    writeln!(out, "    system mac address: {}\n    {key}: {}", Hardware(side.system), side.key)?;
    writeln!(out, "    port priority: {}\n    port number: {}", side.port_priority, side.port)?;
    writeln!(out, "    port state: {}", side.state)
}

/// A hardware address as text.
pub struct Hardware(pub Mac);

impl fmt::Display for Hardware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

/// A name with a line's end, if there is one.
struct Line(Option<Text>);

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.as_ref().map_or(Ok(()), |name| writeln!(f, "{name}"))
    }
}

/// A name in a row, with a space behind it.
struct Word(Option<Text>);

impl fmt::Display for Word {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.as_ref().map_or(Ok(()), |name| write!(f, "{name} "))
    }
}

/// An interface's name as text.
struct Text(interface::Name);

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(core::str::from_utf8(interface::text(&self.0)).unwrap_or("?"))
    }
}
