//! The netdevice(7), route(8), and arp(7) ioctl requests: their numbers and
//! structure layouts, and what the interface requests do to the table.
//!
//! The numbers and layouts are Linux's published ABI, as the `libc` crate in
//! `libs/libc` lists them (`SIOC*`, `ifreq`, `ifconf`, `rtentry`, `arpreq`).
//! `syscall::net_ioctl` copies the structures and checks privilege.

use super::interface::{self, Address, Link, Name, RouteRequest, Table, IFNAMSIZ};
use crate::syscall::errno::{EINVAL, ENODEV, EOPNOTSUPP, EPERM};

pub const SIOCADDRT: u64 = 0x890B;
pub const SIOCDELRT: u64 = 0x890C;
pub const SIOCGIFNAME: u64 = 0x8910;
pub const SIOCGIFCONF: u64 = 0x8912;
pub const SIOCGIFFLAGS: u64 = 0x8913;
pub const SIOCSIFFLAGS: u64 = 0x8914;
pub const SIOCGIFADDR: u64 = 0x8915;
pub const SIOCSIFADDR: u64 = 0x8916;
pub const SIOCGIFDSTADDR: u64 = 0x8917;
pub const SIOCSIFDSTADDR: u64 = 0x8918;
pub const SIOCGIFBRDADDR: u64 = 0x8919;
pub const SIOCSIFBRDADDR: u64 = 0x891A;
pub const SIOCGIFNETMASK: u64 = 0x891B;
pub const SIOCSIFNETMASK: u64 = 0x891C;
pub const SIOCGIFMETRIC: u64 = 0x891D;
pub const SIOCSIFMETRIC: u64 = 0x891E;
pub const SIOCGIFMTU: u64 = 0x8921;
pub const SIOCSIFMTU: u64 = 0x8922;
pub const SIOCSIFNAME: u64 = 0x8923;
pub const SIOCSIFHWADDR: u64 = 0x8924;
pub const SIOCGIFHWADDR: u64 = 0x8927;
pub const SIOCADDMULTI: u64 = 0x8931;
pub const SIOCDELMULTI: u64 = 0x8932;
pub const SIOCGIFINDEX: u64 = 0x8933;
pub const SIOCGIFTXQLEN: u64 = 0x8942;
pub const SIOCDARP: u64 = 0x8953;
pub const SIOCGARP: u64 = 0x8954;
pub const SIOCSARP: u64 = 0x8955;
/// The first of netdevice(7)'s device-private requests. Breenix's DHCP client
/// runs in the kernel, so these take the place of a DHCP program: each names
/// its interface in `ifr_name`. `/proc/breenix/dhcp` shows the outcome.
pub const SIOCDEVPRIVATE: u64 = 0x89F0;
/// Give the lease back (RFC 2131 4.4.6) and stay unconfigured until a renew.
pub const BREENIX_DHCP_RELEASE: u64 = SIOCDEVPRIVATE;
/// Ask now for the lease's renewal, or for a new lease without one.
pub const BREENIX_DHCP_RENEW: u64 = SIOCDEVPRIVATE + 1;
/// The IP tunnel requests iptunnel(8) makes on a tunnel device such as `tunl0`
/// or `gre0`. The libc crate lacks them; the published ABI header gives them
/// as SIOCDEVPRIVATE plus 0 to 3, the same numbers as the DHCP requests, so
/// `private_request` tells them apart by `ifr_name`.
pub const SIOCGETTUNNEL: u64 = SIOCDEVPRIVATE;
pub const SIOCADDTUNNEL: u64 = SIOCDEVPRIVATE + 1;
pub const SIOCDELTUNNEL: u64 = SIOCDEVPRIVATE + 2;
pub const SIOCCHGTUNNEL: u64 = SIOCDEVPRIVATE + 3;

/// What a device-private request on a name means here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Private {
    /// A DHCP request on an interface (root only).
    Dhcp(Link),
    /// A tunnel request: Breenix has no tunnel devices, so this is its answer.
    /// A stub: SIOCADDTUNNEL is EOPNOTSUPP to root (EPERM to a user), and the
    /// others name no device (ENODEV) for anyone, as with no tunnel module.
    Tunnel(i32),
}

/// Classify a device-private request on `name` for a caller who is `root` or
/// not. An interface's name makes it a DHCP request; any other name, a tunnel
/// request on a device that does not exist.
pub fn private_request(names: &interface::Names, request: u64, name: &Name, root: bool) -> Result<Private, i32> {
    if let Ok(link) = names.of(name) {
        if !(SIOCDEVPRIVATE..=SIOCDEVPRIVATE + 1).contains(&request) {
            return Err(EOPNOTSUPP);
        }
        return Ok(Private::Dhcp(link));
    }
    Ok(Private::Tunnel(match request {
        SIOCADDTUNNEL if !root => EPERM,
        SIOCADDTUNNEL => EOPNOTSUPP,
        _ => ENODEV,
    }))
}

pub const IFF_UP: u16 = 0x1;
pub const IFF_BROADCAST: u16 = 0x2;
pub const IFF_LOOPBACK: u16 = 0x8;
pub const IFF_RUNNING: u16 = 0x40;
pub const IFF_NOARP: u16 = 0x80;
pub const IFF_PROMISC: u16 = 0x100;
pub const IFF_ALLMULTI: u16 = 0x200;
pub const IFF_MULTICAST: u16 = 0x1000;

const ARPHRD_ETHER: u16 = 1;
const ARPHRD_LOOPBACK: u16 = 772;
const AF_INET: u16 = 2;

/// arp(7): a completed entry, one that stays until it is deleted, and one
/// published for another host.
pub const ATF_COM: i32 = 0x02;
pub const ATF_PERM: i32 = 0x04;
pub const ATF_PUBL: i32 = 0x08;

pub const IFREQ_SIZE: usize = 40;
pub const RTENTRY_SIZE: usize = 120;
/// Where `struct rtentry` holds `rt_dev`, the interface name's address.
pub const RT_DEV: usize = 88;
pub const ARPREQ_SIZE: usize = 68;

/// The device behind `eth0`.
#[derive(Clone, Copy)]
pub struct Device {
    /// Absent while no network device is attached: there is no `eth0`.
    pub mac: Option<[u8; 6]>,
    pub carrier: bool,
}

/// What the rest of the stack must do about a change to the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    None,
    /// `eth0` went up, or down.
    Up,
    Down,
    /// The administrator set or removed the address DHCP would manage.
    OwnAddress,
    /// `eth0`'s multicast list changed; true while it lists any address.
    Multicast(bool),
    /// `eth0`'s MTU is now this.
    Mtu(u16),
    /// `lo`'s is.
    LoopbackMtu(u32),
}

/// True for the requests that change something, which only root may make.
pub fn privileged(request: u64) -> bool {
    matches!(
        request,
        SIOCADDRT
            | SIOCDELRT
            | SIOCSIFFLAGS
            | SIOCSIFADDR
            | SIOCSIFDSTADDR
            | SIOCSIFBRDADDR
            | SIOCSIFNETMASK
            | SIOCSIFMETRIC
            | SIOCSIFMTU
            | SIOCSIFHWADDR
            | SIOCDARP
            | SIOCSARP
            | SIOCSIFNAME
            | SIOCADDMULTI
            | SIOCDELMULTI
    )
}

/// True for the requests that carry a `struct ifreq` about an interface.
pub fn known_interface_request(request: u64) -> bool {
    matches!(
        request,
        SIOCGIFNAME
            | SIOCGIFFLAGS..=SIOCSIFMETRIC
            | SIOCGIFMTU..=SIOCSIFNAME
            | SIOCADDMULTI..=SIOCDELMULTI
            | SIOCSIFHWADDR
            | SIOCGIFHWADDR
            | SIOCGIFINDEX
            | SIOCGIFTXQLEN
    )
}

/// True for the requests about IPv4, which a Unix socket does not take.
pub fn inet_only(request: u64) -> bool {
    matches!(
        request,
        SIOCADDRT..=SIOCDELRT | SIOCGIFADDR..=SIOCSIFNETMASK | SIOCDARP..=SIOCSARP
    )
}

/// An AF_INET `struct sockaddr`.
pub fn sockaddr(ip: [u8; 4]) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..2].copy_from_slice(&AF_INET.to_ne_bytes());
    bytes[4..8].copy_from_slice(&ip);
    bytes
}

/// The IPv4 address in a `struct sockaddr`; EINVAL for another family.
pub fn inet(bytes: &[u8]) -> Result<[u8; 4], i32> {
    if half(bytes, 0) != AF_INET {
        return Err(EINVAL);
    }
    Ok([bytes[4], bytes[5], bytes[6], bytes[7]])
}

fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([bytes[at], bytes[at + 1]])
}

fn word(bytes: &[u8], at: usize) -> i32 {
    i32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The flags word of `link`.
pub fn flags(table: &Table, link: Link, device: &Device) -> u16 {
    let up = table.is_up(link);
    let (fixed, running) = match link {
        Link::Loopback => (IFF_LOOPBACK, true),
        Link::Ethernet => (IFF_BROADCAST | IFF_MULTICAST, device.carrier),
    };
    fixed | if up { IFF_UP } else { 0 } | if up && running { IFF_RUNNING } else { 0 }
}

/// The interface `name` names, when the machine has it.
pub fn link(table: &Table, name: &Name, device: &Device) -> Result<Link, i32> {
    table.names().of(name).and_then(|link| present(link, device))
}

pub fn present(link: Link, device: &Device) -> Result<Link, i32> {
    if link == Link::Ethernet && device.mac.is_none() {
        return Err(ENODEV);
    }
    Ok(link)
}

/// The interface a packet socket binds to (packet(7) `sll_ifindex`). Index 0
/// is the wildcard, any interface; another index must be `lo`'s, or `eth0`'s
/// while a network device is attached, else ENODEV.
pub fn bound_link(index: i32, device: &Device) -> Result<Option<Link>, i32> {
    if index == 0 {
        return Ok(None);
    }
    let link = Link::from_index(index).ok_or(ENODEV)?;
    present(link, device).map(Some)
}

/// Carry out a `struct ifreq` request, leaving its answer in `ifreq`.
pub fn interface_request(
    table: &mut Table,
    device: &Device,
    request: u64,
    ifreq: &mut [u8; IFREQ_SIZE],
) -> Result<Change, i32> {
    let (name, data) = ifreq.split_at_mut(IFNAMSIZ);
    let name: &mut Name = name.try_into().map_err(|_| EINVAL)?;
    if request == SIOCGIFNAME {
        let link = Link::from_index(word(data, 0)).ok_or(ENODEV)?;
        *name = *table.names().get(present(link, device)?);
        return Ok(Change::None);
    }
    let name = &*name;
    let link = link(table, name, device)?;
    match request {
        SIOCGIFFLAGS => data[..2].copy_from_slice(&flags(table, link, device).to_ne_bytes()),
        SIOCGIFADDR | SIOCGIFDSTADDR => {
            data[..16].copy_from_slice(&sockaddr(table.address(name)?.ip));
        }
        SIOCGIFBRDADDR => data[..16].copy_from_slice(&sockaddr(table.address(name)?.broadcast)),
        SIOCGIFNETMASK => data[..16].copy_from_slice(&sockaddr(table.address(name)?.mask)),
        SIOCGIFMTU => data[..4].copy_from_slice(&table.mtu(link).to_ne_bytes()),
        SIOCGIFINDEX => data[..4].copy_from_slice(&link.index().to_ne_bytes()),
        // netdevice(7): the metric reads as 0. Output goes straight to the
        // device's own ring, so the queue ahead of it has length 0 too.
        SIOCGIFMETRIC | SIOCGIFTXQLEN => data[..4].fill(0),
        SIOCGIFHWADDR => {
            data[..16].fill(0);
            let (family, mac) = match link {
                Link::Loopback => (ARPHRD_LOOPBACK, [0; 6]),
                Link::Ethernet => (ARPHRD_ETHER, device.mac.ok_or(ENODEV)?),
            };
            data[..2].copy_from_slice(&family.to_ne_bytes());
            data[2..8].copy_from_slice(&mac);
        }
        SIOCSIFFLAGS => {
            let wanted = half(data, 0);
            // No driver here has these receive modes, so do not accept them.
            if wanted & (IFF_PROMISC | IFF_ALLMULTI | IFF_NOARP) != 0 {
                return Err(EOPNOTSUPP);
            }
            let was_up = table.is_up(link);
            table.set_up(name, wanted & IFF_UP != 0)?;
            if link == Link::Ethernet && table.is_up(link) != was_up {
                return Ok(if was_up { Change::Down } else { Change::Up });
            }
        }
        SIOCSIFADDR => {
            if table.set_address(name, inet(data)?)? {
                return Ok(Change::OwnAddress);
            }
        }
        SIOCSIFNETMASK => table.set_netmask(name, inet(data)?)?,
        SIOCSIFBRDADDR => table.set_broadcast(name, inet(data)?)?,
        SIOCSIFNAME => {
            let mut new = [0; IFNAMSIZ];
            new.copy_from_slice(&data[..IFNAMSIZ]);
            table.rename(name, &new)?;
        }
        // netdevice(7): `ifr_hwaddr` holds the link-layer address. Linux took
        // only family AF_UNSPEC (0) and answered EINVAL to the others.
        SIOCADDMULTI | SIOCDELMULTI => {
            if half(data, 0) != 0 {
                return Err(EINVAL);
            }
            let mut mac = [0; 6];
            mac.copy_from_slice(&data[2..8]);
            if table.change_multicast(link, mac, request == SIOCADDMULTI)? {
                return Ok(Change::Multicast(!table.multicast().is_empty()));
            }
        }
        SIOCSIFMTU => {
            let mtu = u32::try_from(word(data, 0)).map_err(|_| EINVAL)?;
            table.set_mtu(name, mtu)?;
            return Ok(match link {
                Link::Loopback => Change::LoopbackMtu(mtu),
                Link::Ethernet => Change::Mtu(mtu as u16),
            });
        }
        _ => return Err(EOPNOTSUPP),
    }
    Ok(Change::None)
}

/// The addresses SIOCGIFCONF lists: each interface's in turn.
pub fn configured<'a>(
    table: &'a Table,
    device: &Device,
) -> impl Iterator<Item = &'a Address> + Clone {
    let ethernet = device.mac.is_some();
    Link::ALL
        .into_iter()
        .filter(move |link| ethernet || *link != Link::Ethernet)
        .flat_map(|link| table.addresses().iter().filter(move |address| address.link == link))
}

/// The `struct ifreq` SIOCGIFCONF returns for `address`.
pub fn ifconf_row(address: &Address) -> [u8; IFREQ_SIZE] {
    let mut row = [0; IFREQ_SIZE];
    row[..IFNAMSIZ].copy_from_slice(&address.label);
    row[IFNAMSIZ..IFNAMSIZ + 16].copy_from_slice(&sockaddr(address.ip));
    row
}

/// Decode a `struct rtentry` whose `rt_dev` names `link`.
pub fn route_request(entry: &[u8; RTENTRY_SIZE], link: Option<Link>) -> Result<RouteRequest, i32> {
    // A field left out has family 0 and reads as 0.0.0.0.
    let optional = |at: usize| match half(entry, at) {
        0 => Ok([0; 4]),
        _ => inet(&entry[at..at + 16]),
    };
    Ok(RouteRequest {
        dst: inet(&entry[8..24])?,
        gateway: optional(24)?,
        mask: optional(40)?,
        flags: half(entry, 56),
        // One more than the metric; 0 leaves it out.
        metric: (half(entry, 80) as i16).checked_sub(1).and_then(|metric| u32::try_from(metric).ok()),
        link,
        protocol: 0,
        on_link: false,
    })
}

/// A decoded `struct arpreq`.
pub struct ArpRequest {
    pub ip: [u8; 4],
    /// The hardware address is an Ethernet one.
    pub ethernet: bool,
    pub mac: [u8; 6],
    pub flags: i32,
    /// Empty when the request leaves the interface to the kernel.
    pub device: Name,
}

pub fn arp_request(arpreq: &[u8; ARPREQ_SIZE]) -> Result<ArpRequest, i32> {
    let mut mac = [0; 6];
    mac.copy_from_slice(&arpreq[18..24]);
    let mut device = [0; IFNAMSIZ];
    device.copy_from_slice(&arpreq[52..68]);
    Ok(ArpRequest {
        ip: inet(&arpreq[..16])?,
        ethernet: half(arpreq, 16) == ARPHRD_ETHER,
        mac,
        flags: word(arpreq, 32),
        device,
    })
}

/// Fill in SIOCGARP's answer.
pub fn arp_answer(arpreq: &mut [u8; ARPREQ_SIZE], mac: [u8; 6], flags: i32) {
    arpreq[16..32].fill(0);
    arpreq[16..18].copy_from_slice(&ARPHRD_ETHER.to_ne_bytes());
    arpreq[18..24].copy_from_slice(&mac);
    arpreq[32..36].copy_from_slice(&flags.to_ne_bytes());
}
