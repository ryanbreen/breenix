//! What Preferences and bprefs-helper share about the network settings, as
//! pure functions over bytes: the checks on each value (an IPv4 address and
//! its netmask and gateway, a host name, and name servers), and the reading
//! of `/etc/network/interfaces` (interfaces(5)) and `/etc/resolv.conf`
//! (resolv.conf(5)) line by line. Both sides use the same checks, so the
//! window refuses what the helper would refuse. The helper's rewrites are in
//! `netchange.rs`; the pane's readers are in `bprefs/network.rs`.
use std::net::{IpAddr, Ipv4Addr};

/// The longest host name (HOST_NAME_MAX).
pub const MAX_HOSTNAME: usize = 64;
/// The most name servers the resolver reads (MAXNS).
pub const MAX_NAMESERVERS: usize = 3;
/// The longest name-server list on the wire: three IPv6 addresses and
/// their separators.
pub const MAX_SERVERS_FIELD: usize = MAX_NAMESERVERS * 40;

pub const INTERFACES: &str = "/etc/network/interfaces";
pub const RESOLV_CONF: &str = "/etc/resolv.conf";

/// How an interface gets its IPv4 address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Method {
    Dhcp,
    Static { address: Ipv4Addr, prefix: u8, gateway: Option<Ipv4Addr> },
}

/// The dotted netmask of a prefix length.
pub fn mask_of(prefix: u8) -> Ipv4Addr {
    Ipv4Addr::from(u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0))
}

fn text(field: &[u8]) -> Result<&str, ()> {
    std::str::from_utf8(field).map_err(|_| ())
}

/// An IPv4 address in dotted-quad form.
fn ipv4(field: &[u8]) -> Result<Ipv4Addr, ()> {
    text(field)?.parse::<Ipv4Addr>().map_err(|_| ())
}

/// A host's own unicast address: not unspecified, loopback, multicast,
/// broadcast, or in 240.0.0.0/4.
fn unicast(address: Ipv4Addr) -> bool {
    !(address.is_unspecified() || address.is_loopback() || address.is_multicast() || address.is_broadcast() || address.octets()[0] >= 240)
}

/// A netmask as a prefix length (`24`) or a dotted mask (`255.255.255.0`)
/// with contiguous ones, from 1 to 32 bits.
pub fn netmask(field: &[u8]) -> Result<u8, &'static str> {
    const BAD: &str = "the netmask must be a prefix length from 1 to 32 or a dotted mask";
    let field = text(field).map_err(|_| BAD)?;
    let prefix = if field.contains('.') {
        let mask = u32::from(field.parse::<Ipv4Addr>().map_err(|_| BAD)?);
        let ones = mask.leading_ones();
        if mask.checked_shl(ones).unwrap_or(0) != 0 {
            return Err(BAD);
        }
        ones as u8
    } else {
        if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) || field.len() > 2 {
            return Err(BAD);
        }
        field.parse::<u8>().map_err(|_| BAD)?
    };
    if !(1..=32).contains(&prefix) {
        return Err(BAD);
    }
    Ok(prefix)
}

/// The method from the interface request's fields: `dhcp` with the other
/// three empty, or `static` with an address, a netmask, and an optional
/// gateway on the address's own network.
pub fn method(method: &[u8], address: &[u8], mask: &[u8], gateway: &[u8]) -> Result<Method, &'static str> {
    match method {
        b"dhcp" => {
            if !(address.is_empty() && mask.is_empty() && gateway.is_empty()) {
                return Err("DHCP takes no address, netmask, or gateway");
            }
            Ok(Method::Dhcp)
        }
        b"static" => {
            let address = ipv4(address).ok().filter(|a| unicast(*a)).ok_or("the address must be a unicast IPv4 address")?;
            let prefix = netmask(mask)?;
            let net = u32::from(mask_of(prefix));
            if prefix <= 30 && (u32::from(address) & !net == 0 || u32::from(address) | net == u32::MAX) {
                return Err("the address is its network's network or broadcast address");
            }
            let gateway = if gateway.is_empty() {
                None
            } else {
                let gw = ipv4(gateway).ok().filter(|g| unicast(*g)).ok_or("the gateway must be a unicast IPv4 address")?;
                if gw == address {
                    return Err("the gateway cannot be the interface's own address");
                }
                if u32::from(gw) & net != u32::from(address) & net {
                    return Err("the gateway must be on the address's network");
                }
                Some(gw)
            };
            Ok(Method::Static { address, prefix, gateway })
        }
        _ => Err("the method must be dhcp or static"),
    }
}

/// A host name: at most 64 bytes of dot-separated labels, each of letters,
/// digits, and hyphens, not starting or ending with a hyphen (the rule
/// hostname(1) applies when it sets the name).
pub fn hostname(field: &[u8]) -> Result<&str, &'static str> {
    let label = |l: &[u8]| !l.is_empty() && l[0] != b'-' && l[l.len() - 1] != b'-' && l.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-');
    if field.is_empty() || field.len() > MAX_HOSTNAME || !field.split(|&b| b == b'.').all(label) {
        return Err("a host name is letters, digits, and hyphens in dot-separated labels, at most 64 characters");
    }
    std::str::from_utf8(field).map_err(|_| "malformed host name")
}

/// Name servers separated by spaces or commas: up to three IPv4 or IPv6
/// addresses, each listed once. An empty list removes the `nameserver` lines.
pub fn nameservers(field: &[u8]) -> Result<Vec<IpAddr>, &'static str> {
    if field.len() > MAX_SERVERS_FIELD {
        return Err("too many name servers");
    }
    let field = text(field).map_err(|_| "a name server must be an IP address")?;
    let mut servers: Vec<IpAddr> = Vec::new();
    for word in field.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|w| !w.is_empty()) {
        let ip: IpAddr = word.parse().map_err(|_| "a name server must be an IP address")?;
        if ip.is_unspecified() || ip.is_multicast() {
            return Err("a name server must be a unicast address");
        }
        if servers.contains(&ip) {
            return Err("a name server is listed twice");
        }
        servers.push(ip);
    }
    if servers.len() > MAX_NAMESERVERS {
        return Err("at most three name servers");
    }
    Ok(servers)
}

/// The lines of a file, each with its line end, so a rewrite can keep the
/// bytes of the lines it does not change.
pub fn lines(file: &[u8]) -> impl Iterator<Item = &[u8]> {
    file.split_inclusive(|&b| b == b'\n')
}

/// A line's first whitespace-separated word and the words after it.
pub fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty())
}

/// The keywords that start a new stanza or mark interfaces in interfaces(5);
/// any other line belongs to the stanza above it.
pub fn starts_stanza(keyword: &[u8]) -> bool {
    matches!(keyword, b"iface" | b"auto" | b"allow-auto" | b"allow-hotplug" | b"mapping" | b"source" | b"source-directory") || keyword.starts_with(b"allow-")
}

pub fn is_comment_or_blank(line: &[u8]) -> bool {
    let trimmed = line.trim_ascii();
    trimmed.is_empty() || trimmed.starts_with(b"#")
}

/// Whether `line` opens `iface`'s IPv4 stanza.
pub fn opens_inet(line: &[u8], iface: &str) -> bool {
    let mut w = words(line);
    w.next() == Some(b"iface") && w.next() == Some(iface.as_bytes()) && w.next() == Some(b"inet")
}

/// Whether an `auto` (or `allow-auto`) line names `iface`.
pub fn marks_auto(file: &[u8], iface: &str) -> bool {
    lines(file).filter(|l| !is_comment_or_blank(l)).any(|l| {
        let mut w = words(l);
        matches!(w.next(), Some(b"auto" | b"allow-auto")) && w.any(|name| name == iface.as_bytes())
    })
}

/// Whether a non-comment line is a `nameserver` line.
pub fn is_nameserver(line: &[u8]) -> bool {
    !is_comment_or_blank(line) && words(line).next() == Some(b"nameserver")
}
