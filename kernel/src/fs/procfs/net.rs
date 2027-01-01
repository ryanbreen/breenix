//! Bounded, fallible network configuration snapshots.
use alloc::string::String;
use alloc::vec::Vec;

use crate::net::interface::{Link, MAX_PORTS};
use crate::net::ports;

pub(super) fn list_entries() -> Result<Vec<String>, i32> {
    let mut entries = Vec::new();
    entries.try_reserve_exact(17).map_err(|_| -12)?;
    for listed in [
        "arp", "dev", "dev_mcast", "if_inet6", "igmp", "igmp6", "ipv6_route", "pnp", "route", "snmp",
        "snmp6", "sockstat", "sockstat6", "softnet_stat", "tcp", "tcp6", "tcp_stats",
    ] {
        let mut name = String::new();
        name.try_reserve_exact(listed.len()).map_err(|_| -12)?;
        name.push_str(listed);
        entries.push(name);
    }
    Ok(entries)
}

/// proc_pid_net(5): the sockets of IPv4, or those of IPv6, by protocol. Memory is in
/// pages, and is that of the bytes that wait in the sockets' queues.
pub(super) fn sockstat(v6: bool) -> Result<Vec<u8>, i32> {
    use super::render;
    use crate::socket::object::{live, SocketProto};
    const AF_INET6: u16 = 10;
    let (live, tcp) = (live(), crate::net::tcp::tallies()?);
    let (mut udp, mut queued) = (0, 0);
    for socket in crate::socket::udp::bound_sockets()?.iter().filter_map(|socket| socket.upgrade()) {
        let SocketProto::Udp(own) = &socket.proto else { continue };
        udp += usize::from((socket.family == AF_INET6) == v6);
        queued += own.endpoints().map_or(0, |(_, _, tx, rx)| tx + rx);
    }
    let (fragments, memory) = crate::net::parts::held(v6);
    if v6 {
        return render(format_args!(
            "TCP6: inuse {}\nUDP6: inuse {udp}\nUDPLITE6: inuse 0\nRAW6: inuse {}\nFRAG6: inuse {fragments} memory {memory}\n",
            tcp.in_use[1], live.raw6,
        ))
        .map(String::into_bytes);
    }
    let pages = |bytes: usize| bytes.div_ceil(4096);
    render(format_args!(
        "sockets: used {}\nTCP: inuse {} orphan {} tw {} alloc {} mem {}\nUDP: inuse {udp} mem {}\nUDPLITE: inuse 0\nRAW: inuse {}\nFRAG: inuse {fragments} memory {memory}\n",
        live.all, tcp.in_use[0], tcp.orphans, tcp.waiting, live.tcp + tcp.orphans, pages(tcp.queued),
        pages(queued), live.raw,
    ))
    .map(String::into_bytes)
}

/// A line for each processor, of the 15 numbers that Linux has: what it has received,
/// what was dropped at a full queue, and how often a run ended with more to do. The
/// others count what Breenix does not have (flow limits, packets steered to another
/// processor), but for the processor's number in the thirteenth.
pub(super) fn softnet() -> Result<Vec<u8>, i32> {
    use core::fmt::Write;
    const LINE: usize = 15 * 9;
    let cpus = crate::task::scheduler::online_cpus();
    let mut text = String::new();
    text.try_reserve_exact(cpus * LINE).map_err(|_| -12)?;
    for cpu in 0..cpus {
        let [taken, dropped, squeezed] = crate::tracing::providers::net_rx::softnet(cpu).map(|count| count as u32);
        let _ = write!(text, "{taken:08x} {dropped:08x} {squeezed:08x}");
        for field in 3..15 {
            let _ = write!(text, " {:08x}", if field == 12 { cpu } else { 0 });
        }
        text.push('\n');
    }
    Ok(text.into_bytes())
}

pub(super) fn generate_pnp() -> Result<String, i32> {
    use core::fmt::Write;
    let mut text = String::new();
    let servers = crate::net::inet6::servers();
    // Three resolver addresses, three time sources, and one server of a lease fit in
    // 256 bytes, and a resolver with an IPv6 address and its link in 80.
    let room = 256 * (1 + MAX_PORTS) + 80 * servers.len() + crate::net::inet6::SEARCH_LINE + 1;
    text.try_reserve_exact(room).map_err(|_| -12)?;
    // A machine has the addresses set by hand that it needs once a port with a link
    // has one, or when nothing asks for a lease. A server that two leases name is there
    // once.
    let config = crate::net::config();
    let dhcp = |link| crate::net::dhcp::lease(link).is_some() || crate::net::dhcp::configuration_required(link);
    let fixed = !dhcp(Link::FIRST) && !ports::links().any(dhcp)
        || ports::links().any(|link| ports::linked(link) && !dhcp(link) && config.address_on(link).is_some());
    text.push_str(if fixed { "#MANUAL\n" } else { "#PROTO: DHCP\n" });
    let row = |text: &mut String, kind: &str, [a, b, c, d]: [u8; 4]| {
        let start = text.len();
        let _ = writeln!(text, "{kind} {a}.{b}.{c}.{d}");
        if text[..start].lines().any(|line| line == text[start..].trim_end()) {
            text.truncate(start);
        }
    };
    // resolv.conf(5) takes three name servers, so those that a port without a link
    // named come last. The one set at boot belongs to the first port.
    let by_hand = crate::net::static_nameserver().filter(|_| !dhcp(Link::FIRST));
    for linked in [true, false] {
        if let Some(server) = by_hand.filter(|_| ports::linked(Link::FIRST) == linked) {
            row(&mut text, "nameserver", server);
        }
        let ports = ports::links().filter(|link| ports::linked(*link) == linked);
        for lease in ports.filter_map(crate::net::dhcp::lease) {
            lease.nameservers.into_iter().flatten().for_each(|server| row(&mut text, "nameserver", server));
            lease.ntp_servers.into_iter().flatten().for_each(|server| row(&mut text, "ntpserver", server));
            row(&mut text, "bootserver", lease.server);
        }
        // Behind the leases', as RFC 8106 section 5.3.1 has it. A link-local one
        // needs its link (RFC 4007 section 11).
        for (server, link) in servers.iter().flatten().filter(|(_, link)| ports::linked(*link) == linked) {
            let _ = write!(text, "nameserver {}", core::net::Ipv6Addr::from(*server));
            if crate::net::ipv6::is_link_local(server) {
                let _ = write!(text, "%{}", crate::net::control::names().text(*link));
            }
            text.push('\n');
        }
    }
    crate::net::inet6::search(&mut text);
    Ok(text)
}
