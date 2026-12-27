//! Bounded, fallible network configuration snapshots.
use alloc::string::String;
use alloc::vec::Vec;

use crate::net::interface::Link;

pub(super) fn list_entries() -> Result<Vec<String>, i32> {
    let mut entries = Vec::new();
    entries.try_reserve_exact(13).map_err(|_| -12)?;
    for listed in [
        "arp", "dev", "dev_mcast", "if_inet6", "igmp", "igmp6", "ipv6_route", "pnp", "route", "snmp",
        "snmp6", "tcp", "tcp6", "tcp_stats",
    ] {
        let mut name = String::new();
        name.try_reserve_exact(listed.len()).map_err(|_| -12)?;
        name.push_str(listed);
        entries.push(name);
    }
    Ok(entries)
}

pub(super) fn generate_pnp() -> Result<String, i32> {
    use core::fmt::Write;
    let mut text = String::new();
    // Three resolver addresses, three time sources, and one server fit in 256
    // bytes, and six resolvers with IPv6 addresses in as many again. Each domain
    // has at most 253, and nothing grows while they are read.
    text.try_reserve_exact(768 + 256 * crate::net::inet6::DOMAINS).map_err(|_| -12)?;
    match crate::net::dhcp::lease() {
        Some(lease) => {
            text.push_str("#PROTO: DHCP\n");
            for [a, b, c, d] in lease.nameservers.into_iter().flatten() {
                let _ = writeln!(text, "nameserver {}.{}.{}.{}", a, b, c, d);
            }
            for [a, b, c, d] in lease.ntp_servers.into_iter().flatten() {
                let _ = writeln!(text, "ntpserver {}.{}.{}.{}", a, b, c, d);
            }
            let [a, b, c, d] = lease.server;
            let _ = writeln!(text, "bootserver {}.{}.{}.{}", a, b, c, d);
        }
        None if crate::net::dhcp::configuration_required() => text.push_str("#PROTO: DHCP\n"),
        None => {
            text.push_str("#MANUAL\n");
            if let Some([a, b, c, d]) = crate::net::static_nameserver() {
                let _ = writeln!(text, "nameserver {a}.{b}.{c}.{d}");
            }
        }
    }
    // Behind the lease's, as RFC 8106 section 5.3.1 has it: resolv.conf(5)
    // takes three. A link-local one needs its link (RFC 4007 section 11).
    for server in crate::net::inet6::servers().into_iter().flatten().map(core::net::Ipv6Addr::from) {
        let _ = write!(text, "nameserver {server}");
        if server.is_unicast_link_local() {
            let _ = write!(text, "%{}", crate::net::control::names().text(Link::Ethernet));
        }
        text.push('\n');
    }
    let mut domains = 0;
    crate::net::inet6::domains(|domain| {
        text.push_str(if domains == 0 { "search " } else { " " });
        text.push_str(domain.as_str());
        domains += 1;
    });
    if domains != 0 {
        text.push('\n');
    }
    Ok(text)
}
