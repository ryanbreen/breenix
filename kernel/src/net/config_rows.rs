//! /proc/net/dev, route, arp, igmp, dev_mcast, and if_inet6: proc_pid_net(5),
//! with the column widths, tabs, and padding observed on Linux.
use alloc::string::String;
use core::fmt::{self, Write};

use super::interface::{Link, Names, Route};

const ENOMEM: i32 = 12;

pub const DEV: &str = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n";
pub const ARP: &str =
    "IP address       HW type     Flags       HW address            Mask     Device\n";
const ROUTE: &str =
    "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT";
/// Each line of /proc/net/route is padded with spaces to this length.
const ROUTE_WIDTH: usize = 127;

/// One interface's columns of /proc/net/dev. The stack does not compress
/// frames, and its Ethernet links are full duplex, so it has no collisions.
#[derive(Clone, Copy, Debug, Default)]
pub struct Traffic {
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub rx_errors: u64,
    pub rx_dropped: u64,
    pub rx_fifo: u64,
    pub rx_frame: u64,
    pub multicast: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
    pub tx_errors: u64,
    pub tx_dropped: u64,
    pub tx_carrier: u64,
}

impl Traffic {
    /// The same in the order of rtnetlink(7)'s `struct rtnl_link_stats64`, up
    /// to the last that is counted.
    pub fn as_link_stats(&self) -> [u64; 18] {
        let Self { rx_bytes, rx_packets, rx_errors, rx_dropped, rx_fifo, rx_frame, .. } = *self;
        let Self { multicast, tx_bytes, tx_packets, tx_errors, tx_dropped, tx_carrier, .. } = *self;
        let totals = [rx_packets, tx_packets, rx_bytes, tx_bytes, rx_errors, tx_errors, rx_dropped, tx_dropped];
        let [a, b, c, d, e, f, g, h] = totals;
        [a, b, c, d, e, f, g, h, multicast, 0, 0, 0, 0, rx_frame, rx_fifo, 0, 0, tx_carrier]
    }
}

/// Append what `write` prints, with room for `size` bytes reserved first.
fn append(
    out: &mut String,
    size: usize,
    write: impl FnOnce(&mut String) -> fmt::Result,
) -> Result<(), i32> {
    out.try_reserve(size).map_err(|_| ENOMEM)?;
    write(out).map_err(|_| ENOMEM)
}

pub fn dev_row(out: &mut String, name: &str, t: &Traffic) -> Result<(), i32> {
    // Sixteen counters of at most 20 digits with their separators.
    append(out, 384, |out| {
        writeln!(
            out,
            "{name:>6}: {:7} {:7} {:4} {:4} {:4} {:5} {:10} {:9} {:8} {:7} {:4} {:4} {:4} {:5} {:7} {:10}",
            t.rx_bytes, t.rx_packets, t.rx_errors, t.rx_dropped, t.rx_fifo, t.rx_frame, 0,
            t.multicast, t.tx_bytes, t.tx_packets, t.tx_errors, t.tx_dropped, 0, 0, t.tx_carrier, 0
        )
    })
}

fn route_line(
    out: &mut String,
    write: impl FnOnce(&mut String) -> fmt::Result,
) -> Result<(), i32> {
    let start = out.len();
    append(out, ROUTE_WIDTH + 1, write)?;
    let width = (ROUTE_WIDTH + start).saturating_sub(out.len());
    append(out, width + 1, |out| writeln!(out, "{:width$}", ""))
}

/// The whole of /proc/net/route, in destination order. The reference and use
/// counts are Linux's historical zeros; no route here sets a metric of TCP's.
/// Those by an interface that is not `there` are left out.
pub fn routes(out: &mut String, routes: &[Route], names: &Names, there: impl Fn(Link) -> bool) -> Result<(), i32> {
    route_line(out, |out| out.write_str(ROUTE))?;
    // The table is short, so print its routes by repeatedly taking the next
    // in (destination, prefix, position) order.
    let key = |at: usize| {
        let route = &routes[at];
        (u32::from_be_bytes(route.dst), u32::from_be_bytes(route.mask), at)
    };
    let shown = |at: &usize| routes[*at].link.is_none_or(&there);
    let mut last = None;
    while let Some(next) = (0..routes.len()).filter(shown).map(key).filter(|key| Some(*key) > last).min() {
        last = Some(next);
        let route = &routes[next.2];
        route_line(out, |out| {
            write!(
                out,
                "{}\t{:08X}\t{:08X}\t{:04X}\t0\t0\t{}\t{:08X}\t0\t0\t0",
                route.link.map_or("*", |link| names.text(link)),
                u32::from_le_bytes(route.dst),
                u32::from_le_bytes(route.gateway),
                route.flags(),
                route.metric,
                u32::from_le_bytes(route.mask)
            )
        })?;
    }
    Ok(())
}

/// Without a device it is one that this host answers for on each.
pub fn arp_row(
    out: &mut String,
    ip: [u8; 4],
    mac: [u8; 6],
    flags: i32,
    device: Option<&str>,
) -> Result<(), i32> {
    let [a, b, c, d] = ip;
    append(out, 96, |out| {
        let start = out.len();
        write!(out, "{a}.{b}.{c}.{d}")?;
        let pad = 17usize.saturating_sub(out.len() - start);
        write!(out, "{:pad$}0x{:<10x}0x{:<10x}", "", u8::from(device.is_some()), flags)?;
        for (at, byte) in mac.iter().enumerate() {
            write!(out, "{}{byte:02x}", if at == 0 { "" } else { ":" })?;
        }
        writeln!(out, "     *        {}", device.unwrap_or("*"))
    })
}

// The libc crate's IFA_F_* address flags (rtnetlink(7)).
pub const IFA_F_TEMPORARY: u8 = 0x01;
pub const IFA_F_NODAD: u8 = 0x02;
pub const IFA_F_DADFAILED: u8 = 0x08;
pub const IFA_F_DEPRECATED: u8 = 0x20;
pub const IFA_F_TENTATIVE: u8 = 0x40;
pub const IFA_F_PERMANENT: u8 = 0x80;
// The scope values Linux printed for a global address, `::1`, a link-local
// address, and a site-local one.
pub const SCOPE_GLOBAL: u8 = 0;
pub const SCOPE_HOST: u8 = 0x10;
pub const SCOPE_LINK: u8 = 0x20;
pub const SCOPE_SITE: u8 = 0x40;

/// One line of /proc/net/if_inet6 (proc_pid_net(5)): the address, and in hex
/// the interface's index, the prefix length, the scope, and the flags.
pub struct Inet6Row<'a> {
    pub addr: [u8; 16],
    pub index: i32,
    pub prefix: u8,
    pub scope: u8,
    pub flags: u8,
    pub device: &'a str,
}

pub fn if_inet6_row(out: &mut String, row: &Inet6Row) -> Result<(), i32> {
    append(out, 72, |out| {
        for byte in row.addr {
            write!(out, "{byte:02x}")?;
        }
        let Inet6Row { index, prefix, scope, flags, device, .. } = row;
        writeln!(out, " {index:02x} {prefix:02x} {scope:02x} {flags:02x} {device:>8}")
    })
}

/// A route of IPv6's. `via` is `::` when the destination is on the link.
#[derive(Clone, Copy)]
pub struct Route6 {
    pub dst: [u8; 16],
    pub len: u8,
    pub via: [u8; 16],
    pub metric: u32,
    pub flags: u32,
}

// The libc crate's RTF_* flags: up, through a gateway, the default, made by an
// advertisement, one that ends, one with no next hop, and one to this host.
pub const RTF6_UP: u32 = 0x1;
pub const RTF6_GATEWAY: u32 = 0x2;
pub const RTF6_DEFAULT: u32 = 0x1_0000;
pub const RTF6_ADDRCONF: u32 = 0x4_0000;
pub const RTF6_EXPIRES: u32 = 0x40_0000;
pub const RTF6_REJECT: u32 = 0x200;
pub const RTF6_NONEXTHOP: u32 = 0x20_0000;
pub const RTF6_LOCAL: u32 = 0x8000_0000;

/// One line of /proc/net/ipv6_route: the destination and its prefix length, a
/// source this stack has no use for, the gateway, and the metric, references,
/// uses, and flags, all in hex.
pub fn ipv6_route_row(out: &mut String, route: &Route6, device: &str) -> Result<(), i32> {
    append(out, 160, |out| {
        let Route6 { dst, len, via, metric, flags } = route;
        for (addr, len) in [(dst, Some(*len)), (&[0; 16], Some(0)), (via, None)] {
            for byte in addr {
                write!(out, "{byte:02x}")?;
            }
            match len {
                Some(len) => write!(out, " {len:02x} ")?,
                None => out.write_char(' ')?,
            }
        }
        writeln!(out, "{metric:08x} {:08x} {:08x} {flags:08x} {device:>8}", 1, 0)
    })
}

/// /proc/net/igmp's heading. `igmp.rs` has the rest.
pub const IGMP: &str = "Idx\tDevice    : Count Querier\tGroup    Users Timer\tReporter\n";

/// One line of /proc/net/igmp6: the interface's index and name, the group in
/// hex, how many use it, and flags and a timer that this stack does not show.
pub fn igmp6_row(out: &mut String, index: i32, device: &str, group: &[u8; 16], users: u32) -> Result<(), i32> {
    append(out, 80, |out| {
        write!(out, "{index:<4} {device:<15} ")?;
        for byte in group {
            write!(out, "{byte:02x}")?;
        }
        writeln!(out, " {users:5} {:08X} {}", 0, 0)
    })
}

/// One line of /proc/net/dev_mcast: the interface's index and name, the
/// address's users and global users, and the address in hex, in the columns
/// Linux printed. An address SIOCADDMULTI added has one user, a `global` one;
/// a group the port receives has a user more.
pub fn dev_mcast_row(
    out: &mut String,
    index: i32,
    device: &str,
    mac: [u8; 6],
    (global, group): (bool, bool),
) -> Result<(), i32> {
    let users = u8::from(global) + u8::from(group);
    append(out, 64, |out| {
        write!(out, "{index:<4} {device:<15} {users:<5} {:<5} ", u8::from(global))?;
        for byte in mac {
            write!(out, "{byte:02x}")?;
        }
        writeln!(out)
    })
}
