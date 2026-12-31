//! Tunnel devices in the interface table: the interfaces that a program makes with
//! `/dev/net/tun`, whose packets it reads and writes itself. Here are their names,
//! their settings, and who may take one; `tunnel.rs` carries the packets.
//!
//! The requests' numbers and structures are the kernel's published ABI
//! (Documentation/networking/tuntap, and the libc crate). The errnos and the rules
//! for names are what Linux answered in a container, recorded in
//! `tools/net-host-tests/src/tunnel_checks.rs`. One is ours: a device that stays and
//! has neither owner nor group is root's alone, where Linux gives it to anyone.

use super::{label, text, valid_name, Link, List, Name, Table, IFNAMSIZ, MAX_PORTS};
use crate::syscall::errno::{EBADFD, EBUSY, EEXIST, EINVAL, ENOBUFS, ENODEV, EPERM};

/// The tunnel devices there can be at once.
pub const MAX_TUNNELS: usize = 8;

// TUNSETIFF's flags.
pub const IFF_TUN: u16 = 0x0001;
pub const IFF_TAP: u16 = 0x0002;
pub const IFF_PERSIST: u16 = 0x0800;
/// No four bytes about the packet ahead of it.
pub const IFF_NO_PI: u16 = 0x1000;
pub const IFF_ONE_QUEUE: u16 = 0x2000;
/// The device must be a new one.
pub const IFF_TUN_EXCL: u16 = 0x8000;
/// What TUNGETFEATURES tells of. IFF_ONE_QUEUE is what each device has.
pub const FEATURES: u16 = IFF_TUN | IFF_TAP | IFF_NO_PI | IFF_ONE_QUEUE;
/// The flags that ask for what no device here has: polled input, its fragments, no
/// carrier at first, several queues, and a header for a virtual machine.
const REFUSED: u16 = 0x0010 | 0x0020 | 0x0040 | 0x0100 | 0x4000;

/// What a tunnel device carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// IP packets, to one other end.
    Tun,
    /// Ethernet frames.
    Tap,
}

impl Kind {
    pub const fn flag(self) -> u16 {
        match self {
            Kind::Tun => IFF_TUN,
            Kind::Tap => IFF_TAP,
        }
    }

    /// The greatest MTU, as Linux has it: the longest packet, and for a TAP one
    /// that leaves room for the frame's header.
    pub const fn most(self) -> u32 {
        match self {
            Kind::Tun => 65_535,
            Kind::Tap => 65_521,
        }
    }

    /// The packets that wait for the program (netdevice(7)'s ifr_qlen).
    pub const fn queue(self) -> u32 {
        match self {
            Kind::Tun => 500,
            Kind::Tap => 1_000,
        }
    }

    /// The start of the name of a device that is given none.
    const fn stem(self) -> &'static [u8] {
        match self {
            Kind::Tun => b"tun",
            Kind::Tap => b"tap",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tunnel {
    pub index: u16,
    pub kind: Kind,
    /// Its hardware address, 0 for a TUN.
    pub mac: [u8; 6],
    pub up: bool,
    pub mtu: u32,
    /// Who may take it, beside root.
    pub owner: Option<u32>,
    pub group: Option<u32>,
    /// It stays when its program closes it.
    pub persists: bool,
    /// Its packets have four bytes ahead of them that tell of them.
    pub informs: bool,
    /// The open file that has it, by a number that no other file ever has. A file has the
    /// device whose row names it, and none once that row is gone, whatever index and name
    /// the next device gets.
    pub holder: Option<u64>,
}

impl Tunnel {
    pub(super) const NONE: Tunnel = Tunnel {
        index: 0,
        kind: Kind::Tun,
        mac: [0; 6],
        up: false,
        mtu: 0,
        owner: None,
        group: None,
        persists: false,
        informs: false,
        holder: None,
    };

    /// Whether a program has it, which is its carrier.
    pub fn attached(&self) -> bool {
        self.holder.is_some()
    }

    /// The flags TUNGETIFF and `tun_flags` in /sys show. IFF_NO_PI is among them
    /// whatever the program asked for, as on Linux.
    pub fn flags(&self) -> u16 {
        self.kind.flag() | IFF_NO_PI | if self.persists { IFF_PERSIST } else { 0 }
    }
}

/// Who asks for a tunnel device.
pub struct Asker<'a> {
    /// The open file that is to have it (`Tunnel::holder`).
    pub file: u64,
    pub root: bool,
    pub user: u32,
    pub in_group: &'a dyn Fn(u32) -> bool,
}

impl Asker<'_> {
    /// Whether they may take a device that is there. The owner and the group must
    /// each be theirs, when it has them.
    fn may_take(&self, tunnel: &Tunnel) -> bool {
        let owns = tunnel.owner.is_none_or(|owner| owner == self.user);
        let belongs = tunnel.group.is_none_or(|group| (self.in_group)(group));
        self.root || (tunnel.owner, tunnel.group) != (None, None) && owns && belongs
    }
}

/// The kind that TUNSETIFF's `flags` ask for. With both it is a TUN, as on Linux.
pub fn kind_of(flags: u16) -> Result<Kind, i32> {
    if flags & REFUSED != 0 {
        return Err(EINVAL);
    }
    match flags & (IFF_TUN | IFF_TAP) {
        0 => Err(EINVAL),
        IFF_TAP => Ok(Kind::Tap),
        _ => Ok(Kind::Tun),
    }
}

/// `number` in decimal, in the end of `digits`.
fn decimal(mut number: usize, digits: &mut [u8; 8]) -> &[u8] {
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (number % 10) as u8;
        number /= 10;
        if number == 0 || at == 0 {
            return &digits[at..];
        }
    }
}

impl Table {
    pub fn tunnels(&self) -> &[Tunnel] {
        self.tunnels.as_slice()
    }

    /// The tunnel devices, copied for a reader that will not hold the table's lock.
    pub fn tunnel_list(&self) -> List<Tunnel, MAX_TUNNELS> {
        self.tunnels
    }

    pub fn tunnel(&self, link: Link) -> Option<&Tunnel> {
        self.tunnels().iter().find(|tunnel| Link::Tunnel(tunnel.index) == link)
    }

    pub(super) fn tunnel_mut(&mut self, link: Link) -> Option<&mut Tunnel> {
        self.tunnels.as_mut_slice().iter_mut().find(|tunnel| Link::Tunnel(tunnel.index) == link)
    }

    /// The device that the open file `file` has.
    pub fn held(&self, file: u64) -> Option<&Tunnel> {
        self.tunnels().iter().find(|tunnel| tunnel.holder == Some(file))
    }

    /// Whether the interface has one other end, and no neighbors to ask for.
    pub fn points(&self, link: Link) -> bool {
        self.tunnel(link).is_some_and(|tunnel| tunnel.kind == Kind::Tun)
    }

    /// Give the program that asks a tunnel device: the one `wanted` names, else a new
    /// one with that name, in which `%d` is the lowest number that is free, or with
    /// its kind's own name when it is empty. `flags` are TUNSETIFF's, and `mac` a new
    /// TAP's hardware address. Returns whether it is new. EEXIST for a file that has one.
    pub fn attach(&mut self, wanted: &Name, flags: u16, mac: [u8; 6], who: &Asker) -> Result<(Link, bool), i32> {
        if self.held(who.file).is_some() {
            return Err(EEXIST);
        }
        let kind = kind_of(flags)?;
        let informs = flags & IFF_NO_PI == 0;
        // The last byte is a NUL, whatever it was.
        let wanted = label(wanted);
        if let Ok(link) = self.names.exactly(&wanted) {
            let tunnel = self.tunnel_mut(link).ok_or(EINVAL)?;
            if flags & IFF_TUN_EXCL != 0 {
                return Err(EBUSY);
            }
            if tunnel.kind != kind {
                return Err(EINVAL);
            }
            if !who.may_take(tunnel) {
                return Err(EPERM);
            }
            if tunnel.attached() {
                return Err(EBUSY);
            }
            (tunnel.holder, tunnel.informs) = (Some(who.file), informs);
            self.refresh();
            return Ok((link, false));
        }
        if !who.root {
            return Err(EPERM);
        }
        let name = self.fresh_name(&wanted, kind)?;
        let index = self.fresh_index();
        let mac = if kind == Kind::Tap { mac } else { [0; 6] };
        let mtu = super::MAX_MTU;
        let tunnel = Tunnel { index, kind, mac, mtu, informs, holder: Some(who.file), ..Tunnel::NONE };
        // In the order of the indexes, which start over after the last there is.
        let at = self.tunnels().iter().position(|old| old.index > index).unwrap_or(self.tunnels().len());
        self.tunnels.place(at, tunnel)?;
        self.names.tunnels.place(at, (index, name))?;
        self.last_index = index;
        Ok((Link::Tunnel(index), true))
    }

    /// The next index, which no device had for as long as there are others.
    fn fresh_index(&self) -> u16 {
        let mut index = self.last_index;
        loop {
            index = index.checked_add(1).unwrap_or(self.last_port_index() + 1);
            if self.tunnels().iter().all(|tunnel| tunnel.index != index) {
                return index;
            }
        }
    }

    /// The name of a new device that asks for `wanted`.
    fn fresh_name(&self, wanted: &Name, kind: Kind) -> Result<Name, i32> {
        let asked = text(wanted);
        // `all` and `default` are places in /proc/sys/net.
        if matches!(asked, b"all" | b"default") {
            return Err(EINVAL);
        }
        let (stem, rest) = match asked.iter().position(|&byte| byte == b'%') {
            _ if asked.is_empty() => (kind.stem(), &[][..]),
            Some(at) if asked[at..].starts_with(b"%d") => (&asked[..at], &asked[at + 2..]),
            Some(_) => return Err(EINVAL),
            None if valid_name(wanted) => return Ok(*wanted),
            None => return Err(EINVAL),
        };
        // One of these is free: the others' names are fewer.
        for number in 0..MAX_TUNNELS + MAX_PORTS + 2 {
            let mut digits = [0; 8];
            let digits = decimal(number, &mut digits);
            let len = stem.len() + digits.len() + rest.len();
            if len > IFNAMSIZ - 1 {
                return Err(EINVAL);
            }
            let mut name = [0; IFNAMSIZ];
            for (slot, byte) in name.iter_mut().zip(stem.iter().chain(digits).chain(rest)) {
                *slot = *byte;
            }
            if !valid_name(&name) {
                return Err(EINVAL);
            }
            if self.names.exactly(&name).is_err() {
                return Ok(name);
            }
        }
        Err(ENOBUFS)
    }

    /// Change a tunnel device's settings.
    pub fn change_tunnel(&mut self, link: Link, change: impl FnOnce(&mut Tunnel)) -> Result<(), i32> {
        change(self.tunnel_mut(link).ok_or(ENODEV)?);
        self.refresh();
        Ok(())
    }

    /// Change what decides who may have the device of the open file `file` next, and whether
    /// it stays. That is for who may make one, `admin`, and EPERM for others, who may have been
    /// lent it. A change to what is so already is none.
    pub fn change_held(&mut self, file: u64, admin: bool, change: impl FnOnce(&mut Tunnel)) -> Result<(), i32> {
        let tunnel = *self.held(file).ok_or(EBADFD)?;
        let mut changed = tunnel;
        change(&mut changed);
        if changed == tunnel {
            return Ok(());
        }
        if !admin {
            return Err(EPERM);
        }
        self.change_tunnel(Link::Tunnel(tunnel.index), |tunnel| *tunnel = changed)
    }

    /// The open file `file` is closed. Returns the device that it had, and whether that is
    /// gone too: one that does not stay goes with its addresses and routes.
    pub fn detach(&mut self, file: u64) -> Option<(Link, bool)> {
        let tunnel = *self.held(file)?;
        let link = Link::Tunnel(tunnel.index);
        let left = if tunnel.persists {
            self.change_tunnel(link, |tunnel| tunnel.holder = None)
        } else {
            self.remove_tunnel(link)
        };
        left.ok().map(|()| (link, !tunnel.persists))
    }

    /// Take a tunnel device away, with its addresses and routes. ENODEV without it.
    pub fn remove_tunnel(&mut self, link: Link) -> Result<(), i32> {
        let at = self.tunnels().iter().position(|tunnel| Link::Tunnel(tunnel.index) == link).ok_or(ENODEV)?;
        self.tunnels.remove(at);
        self.names.tunnels.retain(|(index, _)| Link::Tunnel(*index) != link);
        self.addresses.retain(|address| address.link != link);
        self.routes.retain(|route| route.link != Some(link));
        self.refresh();
        Ok(())
    }
}

/// The four bytes ahead of a packet that `informs` puts there: flags, and the
/// packet's Ethernet type.
pub const INFORMATION: usize = 4;
/// The flag of a packet that did not fit the program's buffer.
pub const CUT: u16 = 1;

/// Those bytes, for a packet of the type `ethertype`.
pub fn information(cut: bool, ethertype: u16) -> [u8; INFORMATION] {
    let ([a, b], [c, d]) = ((if cut { CUT } else { 0 }).to_ne_bytes(), ethertype.to_be_bytes());
    [a, b, c, d]
}

/// The packet in `written`, what a program wrote to a device of this `kind`: its
/// Ethernet type and where it starts. EINVAL for one that is too short to be a
/// packet, or without its version where nothing else tells it, before the device is
/// asked whether it is up (`ENETDOWN` is not among the answers: Linux's is EIO).
pub fn written(kind: Kind, informs: bool, written: &[u8]) -> Result<(u16, usize), i32> {
    const FRAME_HEADER: usize = 14;
    let (said, start) = if informs {
        let said = written.first_chunk::<INFORMATION>().ok_or(EINVAL)?;
        (Some(u16::from_be_bytes([said[2], said[3]])), INFORMATION)
    } else {
        (None, 0)
    };
    let packet = &written[start..];
    if kind == Kind::Tap {
        let header = packet.first_chunk::<FRAME_HEADER>().ok_or(EINVAL)?;
        return Ok((u16::from_be_bytes([header[12], header[13]]), start));
    }
    match (said, packet.first().map(|byte| byte >> 4)) {
        (Some(said), _) => Ok((said, start)),
        (None, Some(4)) => Ok((super::super::ethernet::ETHERTYPE_IPV4, start)),
        (None, Some(6)) => Ok((super::super::ethernet::ETHERTYPE_IPV6, start)),
        (None, _) => Err(EINVAL),
    }
}
