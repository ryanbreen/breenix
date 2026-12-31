//! The network interfaces in sysfs. Each is a directory, in
//! `/sys/devices/net` if it is a machine's card and in
//! `/sys/devices/virtual/net` if it is not, and `/sys/class/net` links to them.
//!
//! Sources (interface facts): the kernel's published ABI documents
//! sysfs-class-net and sysfs-class-net-statistics, its operstates document and
//! its one on bonding, ip-tuntap(8)'s flags, and black-box reads of a Linux 7.0
//! container's `/sys/class/net` for `lo`, tunnel devices, and a bond. A file that says nothing
//! true here is not there. All are read only: rtnetlink(7) and netdevice(7)
//! have the requests that change them.
use super::{render, Facts, EINVAL, EISDIR, ENOENT, ENOMEM, ENOTDIR};
use alloc::string::String;
use core::fmt::{self, Write};

/// One interface as it is now.
#[derive(Clone, Copy)]
pub struct Interface<'a> {
    pub index: u16,
    pub name: &'a str,
    /// It is a card's.
    pub real: bool,
    /// The ARPHRD_* type.
    pub hardware: u16,
    /// Its link-layer address and broadcast address, if its kind has them.
    pub addresses: Option<([u8; 6], [u8; 6])>,
    /// `ifr_flags`.
    pub flags: u16,
    pub mtu: u32,
    pub queue: u32,
    /// None while it is down.
    pub carrier: Option<bool>,
    pub state: &'static str,
    /// The first of `struct rtnl_link_stats64`, and 0 for what follows.
    pub statistics: [u64; 18],
    pub tunnel: Option<Tunnel>,
    pub bond: Option<Bond<'a>>,
}

/// What takes each file's name and text.
pub type EachFile<'a> = &'a mut dyn FnMut(&str, fmt::Arguments<'_>);

/// What a bond, or a port of one, has besides.
#[derive(Clone, Copy)]
pub struct Bond<'a> {
    /// The name of the bond, for a port.
    pub master: Option<&'a str>,
    /// Gives the files of its directory.
    pub files: &'a dyn Fn(EachFile<'_>),
}

impl Bond<'_> {
    fn directory(&self) -> &'static str {
        if self.master.is_some() { "bonding_slave" } else { "bonding" }
    }

    /// What `pick` gives of the file with the number `wanted`.
    fn file(&self, wanted: u8, mut pick: impl FnMut(&str, fmt::Arguments<'_>)) {
        let mut at = 0;
        (self.files)(&mut |name, text| {
            if at == wanted {
                pick(name, text);
            }
            at += 1;
        });
    }
}

/// What a tunnel device has besides.
#[derive(Clone, Copy, Debug)]
pub struct Tunnel {
    /// TUNSETIFF's flags.
    pub flags: u16,
    pub owner: Option<u32>,
    pub group: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum File {
    AddrLen,
    Address,
    Broadcast,
    Carrier,
    DevId,
    DevPort,
    Duplex,
    Flags,
    Ifalias,
    Ifindex,
    Iflink,
    LinkMode,
    Mtu,
    Operstate,
    Speed,
    TxQueueLen,
    Type,
    Uevent,
    TunFlags,
    Owner,
    Group,
}

const FILES: [(&str, File); 21] = [
    ("addr_len", File::AddrLen),
    ("address", File::Address),
    ("broadcast", File::Broadcast),
    ("carrier", File::Carrier),
    ("dev_id", File::DevId),
    ("dev_port", File::DevPort),
    ("duplex", File::Duplex),
    ("flags", File::Flags),
    ("ifalias", File::Ifalias),
    ("ifindex", File::Ifindex),
    ("iflink", File::Iflink),
    ("link_mode", File::LinkMode),
    ("mtu", File::Mtu),
    ("operstate", File::Operstate),
    ("speed", File::Speed),
    ("tx_queue_len", File::TxQueueLen),
    ("type", File::Type),
    ("uevent", File::Uevent),
    ("tun_flags", File::TunFlags),
    ("owner", File::Owner),
    ("group", File::Group),
];

/// The names of `struct rtnl_link_stats64`'s counts, in its order.
const STATISTICS: [&str; 24] = [
    "rx_packets",
    "tx_packets",
    "rx_bytes",
    "tx_bytes",
    "rx_errors",
    "tx_errors",
    "rx_dropped",
    "tx_dropped",
    "multicast",
    "collisions",
    "rx_length_errors",
    "rx_over_errors",
    "rx_crc_errors",
    "rx_frame_errors",
    "rx_fifo_errors",
    "rx_missed_errors",
    "tx_aborted_errors",
    "tx_carrier_errors",
    "tx_fifo_errors",
    "tx_heartbeat_errors",
    "tx_window_errors",
    "rx_compressed",
    "tx_compressed",
    "rx_nohandler",
];

impl File {
    fn of(self, interface: &Interface<'_>) -> bool {
        !matches!(self, Self::TunFlags | Self::Owner | Self::Group) || interface.tunnel.is_some()
    }
}

/// An interface is told by its index, which a rename keeps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Net {
    /// `/sys/class/net`
    Class,
    Link(u16),
    /// `/sys/devices/net`
    Cards,
    /// `/sys/devices/virtual`, and `net` in it
    Virtual,
    Others,
    Interface(u16),
    Subsystem(u16),
    File(u16, File),
    Statistics(u16),
    Statistic(u16, u8),
    /// The link to its bond, the directory of its settings as a bond or as a port of one,
    /// and a file there.
    Master(u16),
    Bonding(u16),
    BondFile(u16, u8),
}

/// What `pick` gives of the interface that `wanted` accepts.
fn find<R>(
    facts: &dyn Facts, wanted: &dyn Fn(&Interface<'_>) -> bool, pick: impl Fn(&Interface<'_>) -> R,
) -> Result<R, i32> {
    let mut found = Err(ENOENT);
    facts.interfaces(&mut |interface| {
        if found.is_err() && wanted(interface) {
            found = Ok(pick(interface));
        }
    });
    found
}

impl Net {
    pub fn directory(self) -> bool {
        matches!(
            self,
            Self::Class
                | Self::Cards
                | Self::Virtual
                | Self::Others
                | Self::Interface(_)
                | Self::Statistics(_)
                | Self::Bonding(_)
        )
    }

    pub fn link(self) -> bool {
        matches!(self, Self::Link(_) | Self::Subsystem(_) | Self::Master(_))
    }

    /// Inode numbers above every other one in sysfs.
    pub fn inode(self) -> u64 {
        let of = |index: u16, slot: u64| (1 << 47) + u64::from(index) * 128 + slot;
        match self {
            Self::Class => 0x510,
            Self::Cards => 0x511,
            Self::Virtual => 0x512,
            Self::Others => 0x513,
            Self::Interface(index) => of(index, 0),
            Self::Link(index) => of(index, 1),
            Self::Subsystem(index) => of(index, 2),
            Self::Statistics(index) => of(index, 3),
            Self::Statistic(index, which) => of(index, 4 + u64::from(which)),
            Self::File(index, file) => of(index, 32 + file as u64),
            Self::Master(index) => of(index, 64),
            Self::Bonding(index) => of(index, 65),
            Self::BondFile(index, which) => of(index, 66 + u64::from(which)),
        }
    }

    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Self> {
        let named = |real: Option<bool>| {
            find(facts, &|i| i.name == name && real.is_none_or(|real| real == i.real), |i| i.index).ok()
        };
        let has = |index: u16, file: File| find(facts, &|i| i.index == index && file.of(i), |_| ()).is_ok();
        match self {
            Self::Class => named(None).map(Self::Link),
            Self::Cards => named(Some(true)).map(Self::Interface),
            Self::Virtual => (name == "net").then_some(Self::Others),
            Self::Others => named(Some(false)).map(Self::Interface),
            Self::Interface(index) => match name {
                "subsystem" => Some(Self::Subsystem(index)),
                "statistics" => Some(Self::Statistics(index)),
                "master" | "bonding" | "bonding_slave" => {
                    let bond = |i: &Interface<'_>| i.index == index && i.bond.is_some_and(|bond| match name {
                        "master" => bond.master.is_some(),
                        name => bond.directory() == name,
                    });
                    find(facts, &bond, |_| ()).ok()?;
                    Some(if name == "master" { Self::Master(index) } else { Self::Bonding(index) })
                }
                _ => {
                    let &(_, file) = FILES.iter().find(|(n, _)| *n == name)?;
                    has(index, file).then_some(Self::File(index, file))
                }
            },
            Self::Statistics(index) => {
                STATISTICS.iter().position(|n| *n == name).map(|which| Self::Statistic(index, which as u8))
            }
            Self::Bonding(index) => {
                let (mut at, mut found) = (0, None);
                facts.interfaces(&mut |i| {
                    if let Some(bond) = i.bond.filter(|_| i.index == index) {
                        (bond.files)(&mut |file, _| {
                            if file == name {
                                found = Some(Self::BondFile(index, at));
                            }
                            at += 1;
                        });
                    }
                });
                found
            }
            _ => None,
        }
    }

    pub fn list(
        self, facts: &dyn Facts, push: &mut dyn FnMut(fmt::Arguments<'_>) -> Result<(), i32>,
    ) -> Result<(), i32> {
        let mut result = Ok(());
        let mut add = |name: &str| {
            if result.is_ok() {
                result = push(format_args!("{name}"));
            }
        };
        match self {
            Self::Class => facts.interfaces(&mut |i| add(i.name)),
            Self::Virtual => add("net"),
            Self::Cards | Self::Others => facts.interfaces(&mut |i| {
                if i.real == (self == Self::Cards) {
                    add(i.name);
                }
            }),
            Self::Interface(index) => {
                facts.interfaces(&mut |i| {
                    if i.index == index {
                        FILES.iter().filter(|(_, file)| file.of(i)).for_each(|(name, _)| add(name));
                        if let Some(bond) = i.bond {
                            add(bond.directory());
                            bond.master.into_iter().for_each(|_| add("master"));
                        }
                    }
                });
                add("statistics");
                add("subsystem");
            }
            Self::Statistics(_) => STATISTICS.iter().for_each(|name| add(name)),
            Self::Bonding(index) => facts.interfaces(&mut |i| {
                if let Some(bond) = i.bond.filter(|_| i.index == index) {
                    (bond.files)(&mut |name, _| add(name));
                }
            }),
            _ => return Err(ENOTDIR),
        }
        result
    }

    /// Where a link leads, from the directory it is in.
    pub fn target(self, facts: &dyn Facts) -> Result<String, i32> {
        match self {
            Self::Link(index) => find(facts, &|i| i.index == index, |i| {
                render(format_args!("../../devices/{}net/{}", if i.real { "" } else { "virtual/" }, i.name))
            })?,
            Self::Subsystem(index) => {
                let real = find(facts, &|i| i.index == index, |i| i.real)?;
                render(format_args!("../../../{}class/net", if real { "" } else { "../" }))
            }
            Self::Master(index) => find(facts, &|i| i.index == index, |i| {
                let master = i.bond.and_then(|bond| bond.master).ok_or(ENOENT)?;
                render(format_args!("../../virtual/net/{master}"))
            })?,
            _ => Err(ENOENT),
        }
    }

    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        let mut written = Err(ENOENT);
        let mut on = |index: u16, write: &mut dyn FnMut(&Interface<'_>) -> Result<(), i32>| {
            facts.interfaces(&mut |i| {
                if i.index == index {
                    written = write(i);
                }
            });
            written
        };
        match self {
            Self::File(index, file) => on(index, &mut |i| file.read(i, out)),
            Self::Statistic(index, which) => on(index, &mut |i| {
                let count = i.statistics.get(usize::from(which)).unwrap_or(&0);
                writeln!(out, "{count}").map_err(|_| ENOMEM)
            }),
            Self::BondFile(index, which) => on(index, &mut |i| {
                let mut written = Err(ENOENT);
                i.bond.ok_or(ENOENT)?.file(which, |_, text| written = out.write_fmt(text).map_err(|_| ENOMEM));
                written
            }),
            _ => Err(EISDIR),
        }
    }
}

impl File {
    fn read(self, i: &Interface<'_>, out: &mut dyn Write) -> Result<(), i32> {
        let written = match self {
            Self::AddrLen => writeln!(out, "{}", if i.addresses.is_some() { 6 } else { 0 }),
            Self::Address => address(out, i.addresses.map(|(own, _)| own)),
            Self::Broadcast => address(out, i.addresses.map(|(_, broadcast)| broadcast)),
            // Neither is known to a card's driver here.
            Self::Duplex | Self::Speed => return Err(EINVAL),
            Self::Carrier => writeln!(out, "{}", u8::from(i.carrier.ok_or(EINVAL)?)),
            Self::DevId => writeln!(out, "0x0"),
            Self::DevPort | Self::LinkMode => writeln!(out, "0"),
            Self::Flags => writeln!(out, "{:#x}", i.flags),
            Self::Ifalias => writeln!(out),
            Self::Ifindex | Self::Iflink => writeln!(out, "{}", i.index),
            Self::Mtu => writeln!(out, "{}", i.mtu),
            Self::Operstate => writeln!(out, "{}", i.state),
            Self::TxQueueLen => writeln!(out, "{}", i.queue),
            Self::Type => writeln!(out, "{}", i.hardware),
            Self::Uevent => writeln!(out, "INTERFACE={}\nIFINDEX={}", i.name, i.index),
            Self::TunFlags | Self::Owner | Self::Group => {
                let tunnel = i.tunnel.ok_or(ENOENT)?;
                match if self == Self::Owner { tunnel.owner } else { tunnel.group } {
                    _ if self == Self::TunFlags => writeln!(out, "{:#x}", tunnel.flags),
                    Some(id) => writeln!(out, "{id}"),
                    None => writeln!(out, "-1"),
                }
            }
        };
        written.map_err(|_| ENOMEM)
    }
}

/// An address, or an empty line for an interface that has none.
fn address(out: &mut dyn Write, address: Option<[u8; 6]>) -> fmt::Result {
    for (at, byte) in address.iter().flatten().enumerate() {
        write!(out, "{}{byte:02x}", if at == 0 { "" } else { ":" })?;
    }
    out.write_char('\n')
}
