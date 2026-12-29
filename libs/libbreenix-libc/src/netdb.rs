//! Clean-room name and service translation (POSIX, RFC 3493, RFC 6724, and RFC 6761).
//! EAI/AI/NI values and addrinfo layout follow the Linux ABI.

use crate::inet::{c_bytes, decimal, parse_inet_addr, Text, AF_INET, AF_INET6, INET6_TEXT};
use crate::netif;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{mem, ptr};
use libbreenix::dns::{conf::{self, Config}, order::{self, Own, Policy}, DnsError, Families};
use libbreenix::errno::Errno;
const O_CLOEXEC: i32 = 0x80000;

const EAI_BADFLAGS: i32 = -1;
const EAI_NONAME: i32 = -2;
// Internal distinction: getaddrinfo maps this to NONAME; hostent uses NO_DATA.
const NO_ADDRESS: i32 = -100;
const EAI_AGAIN: i32 = -3;
const EAI_FAIL: i32 = -4;
const EAI_FAMILY: i32 = -6;
const EAI_SOCKTYPE: i32 = -7;
const EAI_SERVICE: i32 = -8;
const EAI_ADDRFAMILY: i32 = -9;
const EAI_MEMORY: i32 = -10;
const EAI_SYSTEM: i32 = -11;
const EAI_OVERFLOW: i32 = -12;
const AI_PASSIVE: i32 = 1;
const AI_CANONNAME: i32 = 2;
const AI_NUMERICHOST: i32 = 4;
const AI_V4MAPPED: i32 = 8;
const AI_ALL: i32 = 0x10;
const AI_ADDRCONFIG: i32 = 0x20;
const AI_NUMERICSERV: i32 = 0x400;
const AI_KNOWN: i32 = 0x3f | AI_NUMERICSERV;
const NI_NUMERICHOST: i32 = 1;
const NI_NUMERICSERV: i32 = 2;
const NI_NOFQDN: i32 = 4;
const NI_NAMEREQD: i32 = 8;
const NI_DGRAM: i32 = 16;
const NI_NUMERICSCOPE: i32 = 0x100;
const NI_KNOWN: i32 = 0x1f | NI_NUMERICSCOPE;

#[repr(C)]
pub struct AddrInfo {
    pub flags: i32,
    pub family: i32,
    pub socktype: i32,
    pub protocol: i32,
    pub addrlen: u32,
    pub addr: *mut u8,
    pub canonname: *mut u8,
    pub next: *mut AddrInfo,
}

#[repr(C)]
struct Entry {
    info: AddrInfo,
    addr: SockAddr,
    name: [u8; 256],
}

/// `struct sockaddr_in6`, whose first half is a `struct sockaddr_in` too. An
/// IPv4 address is in the place of the flow.
#[repr(C)]
#[derive(Clone, Copy)]
struct SockAddr {
    family: u16,
    port: u16,
    first: [u8; 4],
    addr: [u8; 16],
    scope: u32,
}
const INET_LEN: u32 = 16;
const INET6_LEN: u32 = mem::size_of::<SockAddr>() as u32;

#[derive(Clone, Copy)]
struct Name {
    bytes: [u8; 256],
    len: usize,
}
impl Name {
    fn new(text: &[u8]) -> Result<Self, i32> {
        if text.len() > 255 {
            return Err(EAI_NONAME);
        }
        let mut name = Self {
            bytes: [0; 256],
            len: text.len(),
        };
        name.bytes[..text.len()].copy_from_slice(text);
        Ok(name)
    }
    fn text(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Read configuration as bounded lines, without caching files applications can edit.
/// Oversized lines are discarded whole, never parsed as partial records.
fn lines(path: &[u8], mut visit: impl FnMut(&[u8]) -> Result<(), i32>) -> Result<(), i32> {
    unsafe {
        let fd = crate::open(path.as_ptr(), O_CLOEXEC, 0);
        if fd < 0 {
            return if matches!(*crate::__errno_location(), e if e == Errno::ENOENT as i32 || e == Errno::EACCES as i32)
            {
                Ok(())
            } else {
                Err(EAI_SYSTEM)
            };
        }
        // /etc/services has all that IANA lists, 220 KiB.
        let mut chunk = [0; 4096];
        let mut line = [0; 1024];
        let mut used = 0;
        let mut oversized = false;
        let result = (|| loop {
            let n = crate::read(fd, chunk.as_mut_ptr(), chunk.len());
            if n < 0 {
                if *crate::__errno_location() == Errno::EINTR as i32 {
                    continue;
                }
                return Err(EAI_SYSTEM);
            }
            if n == 0 {
                if used != 0 && !oversized {
                    visit(&line[..used])?;
                }
                return Ok(());
            }
            for b in &chunk[..n as usize] {
                if *b == b'\n' {
                    if !oversized {
                        visit(&line[..used])?;
                    }
                    used = 0;
                    oversized = false;
                } else if used < line.len() {
                    line[used] = *b;
                    used += 1;
                } else {
                    oversized = true;
                }
            }
        })();
        let saved_errno = *crate::__errno_location();
        crate::close(fd);
        *crate::__errno_location() = saved_errno;
        result
    }
}

fn fields(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    let end = line.iter().position(|b| *b == b'#').unwrap_or(line.len());
    line[..end]
        .split(|b| b.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
}
fn equal_name(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}
fn reserved(name: &[u8], suffix: &[u8]) -> bool {
    let name = name.strip_suffix(b".").unwrap_or(name);
    equal_name(name, suffix)
        || (name.len() > suffix.len()
            && name[name.len() - suffix.len() - 1] == b'.'
            && equal_name(&name[name.len() - suffix.len()..], suffix))
}

/// An address, and for one that needs it the number of its interface.
#[derive(Clone, Copy, PartialEq)]
struct Address {
    ip: IpAddr,
    scope: u32,
}
impl Address {
    /// An address in its usual form. One of IPv6 can name its interface.
    fn parse(text: &[u8]) -> Option<Self> {
        match conf::address(core::str::from_utf8(text).ok()?, 0, netif::index)? {
            SocketAddr::V4(addr) => Some((*addr.ip()).into()),
            SocketAddr::V6(addr) => Some(Self { ip: (*addr.ip()).into(), scope: addr.scope_id() }),
        }
    }
}
impl<T: Into<IpAddr>> From<T> for Address {
    fn from(ip: T) -> Self {
        Self { ip: ip.into(), scope: 0 }
    }
}

struct Addresses {
    list: [Address; 64],
    len: usize,
    canon: Name,
}
impl Addresses {
    fn new(canon: &[u8]) -> Result<Self, i32> {
        Ok(Self {
            list: [Address { ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED), scope: 0 }; 64],
            len: 0,
            canon: Name::new(canon)?,
        })
    }
    fn all(&self) -> &[Address] {
        &self.list[..self.len]
    }
    fn add(&mut self, addr: Address) -> Result<(), i32> {
        if self.all().contains(&addr) {
            return Ok(());
        }
        if self.len == self.list.len() {
            return Err(EAI_MEMORY);
        }
        self.list[self.len] = addr;
        self.len += 1;
        Ok(())
    }
    fn retain(&mut self, keep: impl Fn(&Address) -> bool) {
        let mut kept = 0;
        for at in 0..self.len {
            if keep(&self.list[at]) {
                self.list[kept] = self.list[at];
                kept += 1;
            }
        }
        self.len = kept;
    }
    fn has(&self, kind: fn(&IpAddr) -> bool) -> bool {
        self.all().iter().any(|addr| kind(&addr.ip))
    }
}

fn hosts_line(line: &[u8]) -> Option<(Address, &[u8])> {
    let mut f = fields(line);
    Some((Address::parse(f.next()?)?, f.next()?))
}
fn hosts_forward(name: &[u8], families: Families, out: &mut Addresses) -> Result<(), i32> {
    lines(b"/etc/hosts\0", |line| {
        if let Some((addr, canon)) = hosts_line(line).filter(|(addr, _)| families.takes(&addr.ip)) {
            if fields(line).skip(1).any(|alias| equal_name(alias, name)) {
                if out.len == 0 {
                    if let Ok(valid) = Name::new(canon) {
                        out.canon = valid;
                    }
                }
                out.add(addr)?;
            }
        }
        Ok(())
    })
}
fn hosts_reverse(addr: IpAddr) -> Result<Option<Name>, i32> {
    let mut found = None;
    lines(b"/etc/hosts\0", |line| {
        if found.is_none() {
            if let Some((_, canon)) = hosts_line(line).filter(|(listed, _)| listed.ip == addr) {
                found = Name::new(canon).ok();
            }
        }
        Ok(())
    })?;
    Ok(found)
}

/// What this host calls itself: the name that uname(2) gives, or none.
struct ThisHost([u8; 65]);
impl ThisHost {
    /// The address that Debian's /etc/hosts gives the host's own name.
    const V4: Ipv4Addr = Ipv4Addr::new(127, 0, 1, 1);
    fn read() -> Self {
        // SAFETY: utsname is byte arrays, which uname fills, and this thread owns errno.
        unsafe {
            let mut identity = mem::zeroed::<crate::utsname>();
            let saved_errno = *crate::__errno_location();
            let status = crate::uname(&mut identity);
            *crate::__errno_location() = saved_errno;
            Self(if status == 0 { identity.nodename } else { [0; 65] })
        }
    }
    fn name(&self) -> &[u8] {
        self.0.split(|b| *b == 0).next().unwrap_or(b"")
    }
}

/// This host's IPv6 addresses.
struct Here {
    own: [Own; 32],
    len: usize,
}
impl Here {
    fn read() -> Result<Self, i32> {
        let mut here = Self { own: [Own::NONE; 32], len: 0 };
        lines(b"/proc/net/if_inet6\0", |line| {
            if let (Some(slot), Some(own)) = (here.own.get_mut(here.len), Own::parse(line)) {
                *slot = own;
                here.len += 1;
            }
            Ok(())
        })?;
        Ok(here)
    }
    fn own(&self) -> &[Own] {
        &self.own[..self.len]
    }
    /// Whether it has an IPv6 address that reaches past its link.
    fn reaches_out(&self) -> bool {
        self.own().iter().any(Own::reaches_out)
    }
}

/// What is asked of the servers.
#[derive(Clone, Copy)]
struct Wanted {
    families: Families,
    /// Whether it matters that there is none of a kind. Otherwise a program that
    /// has addresses of one does not wait long for the other.
    each: bool,
    /// The interface that link-local addresses are on.
    link: u32,
}

/// Ask `server` for the addresses of `hostname`. A computer on this network that
/// names itself has its IPv6 addresses on the link of this host.
fn ask(hostname: &str, server: SocketAddr, wanted: Wanted, out: &mut Addresses) -> Result<(), DnsError> {
    let resolve = if wanted.each { libbreenix::dns::resolve_all } else { libbreenix::dns::resolve_soon };
    let answer = resolve(hostname, server, wanted.families)?;
    for record in answer.addresses() {
        let near = matches!(record.addr, IpAddr::V6(addr) if on_link(&addr));
        // As many as the list has room for are enough.
        let _ = out.add(Address { ip: record.addr, scope: if near { wanted.link } else { 0 } });
    }
    out.canon = Name::new(&answer.canonical[..answer.canonical_len]).map_err(|_| DnsError::ParseError)?;
    Ok(())
}
/// Whether `addr` means something on its own link only, and so needs its scope.
fn on_link(addr: &Ipv6Addr) -> bool {
    let [first, second, ..] = addr.octets();
    first == 0xfe && second & 0xc0 == 0x80 || first == 0xff && second & 0xf == 2
}

/// Ask the servers in turn for the addresses of `hostname`.
fn ask_servers(hostname: &str, config: &Config, wanted: Wanted, out: &mut Addresses) -> Result<(), i32> {
    // The computers on the network are asked for their own names before a server is.
    if libbreenix::dns::is_local(hostname) {
        // One of them that has no address of a kind does not say so. Unless
        // that matters, the second kind is asked for only without one of the
        // first.
        let families = wanted.families;
        let turns = if wanted.each {
            [families, Families { v4: false, v6: false }]
        } else {
            [Families { v6: false, ..families }, Families { v4: false, ..families }]
        };
        for families in turns.into_iter().filter(|kind| kind.v4 || kind.v6) {
            let wanted = Wanted { families, ..wanted };
            if ask(hostname, (libbreenix::dns::LOCAL_NAMES, 0).into(), wanted, out).is_ok() {
                return Ok(());
            }
        }
    }
    let nobody = config.servers().next().is_none();
    let here = nobody.then_some((Ipv4Addr::LOCALHOST, libbreenix::dns::DNS_PORT).into());
    let mut failure = EAI_AGAIN;
    for server in config.servers().chain(here) {
        failure = match ask(hostname, server, wanted, out) {
            Ok(()) => return Ok(()),
            Err(
                DnsError::ServerError(3)
                | DnsError::InvalidHostname
                | DnsError::HostnameTooLong,
            ) => return Err(EAI_NONAME),
            Err(DnsError::NoAddress) => return Err(NO_ADDRESS),
            Err(DnsError::ParseError) => EAI_FAIL,
            Err(DnsError::ServerError(code)) if code != 2 => EAI_FAIL,
            Err(_) => EAI_AGAIN,
        };
    }
    Err(failure)
}

/// The addresses of `name` from name servers, as resolv.conf(5) says.
fn dns_lookup(name: &[u8], wanted: Wanted, out: &mut Addresses) -> Result<(), i32> {
    let mut config = Config::new();
    lines(b"/etc/resolv.conf\0", |line| {
        config.line(fields(line), netif::index);
        Ok(())
    })?;
    let mut failure = EAI_NONAME;
    for name in config.names(name) {
        let hostname = core::str::from_utf8(name.text()).map_err(|_| EAI_NONAME)?;
        match ask_servers(hostname, &config, wanted, out) {
            Ok(()) => return Ok(()),
            // Where nobody answers, nobody does for the next name.
            Err(EAI_AGAIN) => return Err(EAI_AGAIN),
            Err(error) if failure == EAI_NONAME => failure = error,
            Err(_) => {}
        }
    }
    Err(failure)
}

/// The addresses of `node` for a program that wants those of `family`, in the
/// order to try them.
fn node_addresses(node: Option<&[u8]>, family: i32, flags: i32) -> Result<Addresses, i32> {
    let mapped = family == AF_INET6 && flags & AI_V4MAPPED != 0;
    let mut families = match family {
        AF_INET => Families::V4,
        AF_INET6 if !mapped => Families::V6,
        _ => Families::BOTH,
    };
    let mut out = Addresses::new(node.unwrap_or(b""))?;
    let mut here = None;
    match node {
        None => {
            // A server that takes only the first address gets IPv4's clients,
            // and a client tries IPv6 first (RFC 6724).
            let both = if flags & AI_PASSIVE != 0 {
                [Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into()]
            } else {
                [Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()]
            };
            for addr in both.into_iter().filter(|addr: &Address| families.takes(&addr.ip)) {
                out.add(addr)?;
            }
        }
        Some(name) => {
            if let Some(addr) = parse_inet_addr(name).map(Address::from).or_else(|| Address::parse(name)) {
                if !families.takes(&addr.ip) {
                    return Err(EAI_ADDRFAMILY);
                }
                out.add(addr)?;
            } else {
                if flags & AI_NUMERICHOST != 0 || name.is_empty() || reserved(name, b"invalid") {
                    return Err(EAI_NONAME);
                }
                if flags & AI_ADDRCONFIG != 0 {
                    // The kind goes that this host has no address of. On no
                    // network it has neither, and still knows its own names.
                    let v6 = here.insert(Here::read()?).reaches_out();
                    let v4 = netif::has_ipv4();
                    if v4 || v6 {
                        families = Families { v4: families.v4 && v4, v6: families.v6 && v6 };
                    }
                    if !families.v4 && !families.v6 {
                        return Err(EAI_NONAME);
                    }
                }
                hosts_forward(name, families, &mut out)?;
                if out.len == 0 && reserved(name, b"localhost") {
                    out.canon = Name::new(b"localhost")?;
                    for addr in [Address::from(Ipv6Addr::LOCALHOST), Ipv4Addr::LOCALHOST.into()] {
                        if families.takes(&addr.ip) {
                            out.add(addr)?;
                        }
                    }
                }
                // A host knows its own name, also one that hostname(1) or DHCP
                // gave it since /etc/hosts was written.
                if out.len == 0 && equal_name(name, ThisHost::read().name()) {
                    for addr in [Address::from(Ipv6Addr::LOCALHOST), ThisHost::V4.into()] {
                        if families.takes(&addr.ip) {
                            out.add(addr)?;
                        }
                    }
                }
                if out.len == 0 {
                    let host = match &here {
                        Some(host) => host,
                        None => here.insert(Here::read()?),
                    };
                    // Without a word from the program, only what this host can
                    // use is asked for: nobody waits for the rest.
                    let v6 = families.v6 && (host.reaches_out() || family == AF_INET6);
                    let asked = Families { v6, ..families };
                    let link = host.own().iter().find(|own| on_link(&own.addr)).map_or(0, |own| own.index);
                    // IPv4's addresses are given for IPv6 ones where the name
                    // has none of those (RFC 3493 section 6.1).
                    let wanted = Wanted { families: asked, each: mapped, link };
                    match dns_lookup(name, wanted, &mut out) {
                        // It has addresses of the other kind perhaps, which
                        // the program did not say it cannot use.
                        Err(NO_ADDRESS) if asked != families => {
                            dns_lookup(name, Wanted { families, ..wanted }, &mut out)?
                        }
                        other => other?,
                    }
                }
                put_in_order(&mut out, here)?;
            }
        }
    }
    if mapped {
        if flags & AI_ALL == 0 && out.has(IpAddr::is_ipv6) {
            out.retain(|addr| addr.ip.is_ipv6());
        }
        for addr in &mut out.list[..out.len] {
            if let IpAddr::V4(ip) = addr.ip {
                addr.ip = ip.to_ipv6_mapped().into();
            }
        }
    }
    if out.len == 0 { Err(EAI_ADDRFAMILY) } else { Ok(out) }
}

/// Put `out` in the order of RFC 6724, with the tables of gai.conf(5). IPv4's
/// addresses alone stay as they came.
fn put_in_order(out: &mut Addresses, here: Option<Here>) -> Result<(), i32> {
    if out.len < 2 || !out.has(IpAddr::is_ipv6) {
        return Ok(());
    }
    let here = here.map_or_else(Here::read, Ok)?;
    let mut policy = Policy::DEFAULT;
    lines(b"/etc/gai.conf\0", |line| {
        policy.line(fields(line));
        Ok(())
    })?;
    let list = &mut out.list[..out.len];
    let mut ranked = [None; 64];
    for (at, (slot, addr)) in ranked.iter_mut().zip(list.iter()).enumerate() {
        let from = netif::source(addr.ip, addr.scope);
        *slot = Some((order::rank(&policy, at, &addr.ip, from.as_ref(), here.own()), *addr));
    }
    let ranked = &mut ranked[..list.len()];
    ranked.sort_unstable_by_key(|entry| entry.map(|(rank, _)| rank));
    for (slot, (_, addr)) in list.iter_mut().zip(ranked.iter().flatten()) {
        *slot = *addr;
    }
    Ok(())
}

/// The first IPv4 address of a node, for gethostid.
pub(crate) fn ipv4(node: &[u8]) -> Option<[u8; 4]> {
    node_addresses(Some(node), AF_INET, 0).ok()?.all().iter().find_map(|address| match address.ip {
        IpAddr::V4(ip) => Some(ip.octets()),
        IpAddr::V6(_) => None,
    })
}

fn numeric_port(text: &[u8]) -> Option<u16> {
    if text.is_empty() {
        return None;
    }
    let mut port = 0u16;
    for b in text {
        if !b.is_ascii_digit() {
            return None;
        }
        port = port.checked_mul(10)?.checked_add((b - b'0') as u16)?;
    }
    Some(port)
}
// Snapshot both protocols in one read, independent of the number of addresses.
fn service_ports(name: &[u8]) -> Result<[Option<u16>; 3], i32> {
    let mut found = [None; 3];
    lines(b"/etc/services\0", |line| {
        let mut f = fields(line);
        let Some(canon) = f.next() else {
            return Ok(());
        };
        let Some(spec) = f.next() else {
            return Ok(());
        };
        let mut parts = spec.split(|b| *b == b'/');
        let Some(port) = parts.next().and_then(numeric_port) else {
            return Ok(());
        };
        let index = match parts.next() {
            Some(b"tcp") => 0,
            Some(b"udp") => 1,
            Some(b"sctp") => 2,
            _ => return Ok(()),
        };
        if parts.next().is_none()
            && found[index].is_none()
            && (canon == name || f.any(|a| a == name))
        {
            found[index] = Some(port);
        }
        Ok(())
    })?;
    Ok(found)
}
fn service_name(port: u16, protocol: i32) -> Result<Option<Name>, i32> {
    let mut found = None;
    lines(b"/etc/services\0", |line| {
        let mut f = fields(line);
        let Some(canon) = f.next() else {
            return Ok(());
        };
        let Some(spec) = f.next() else {
            return Ok(());
        };
        let mut parts = spec.split(|b| *b == b'/');
        if parts.next().and_then(numeric_port) == Some(port)
            && parts.next() == Some(if protocol == 17 { b"udp" } else { b"tcp" })
            && found.is_none()
        {
            found = Name::new(canon).ok();
        }
        Ok(())
    })?;
    Ok(found)
}

#[no_mangle]
pub unsafe extern "C" fn freeaddrinfo(mut info: *mut AddrInfo) {
    while !info.is_null() {
        let next = (*info).next;
        crate::free(info as *mut u8);
        info = next;
    }
}

unsafe fn lookup(
    node: *const u8,
    service: *const u8,
    hints: *const AddrInfo,
) -> Result<*mut AddrInfo, i32> {
    let (flags, family, kind, protocol) = if hints.is_null() {
        (AI_V4MAPPED | AI_ADDRCONFIG, 0, 0, 0)
    } else {
        (
            (*hints).flags,
            (*hints).family,
            (*hints).socktype,
            (*hints).protocol,
        )
    };
    if node.is_null() && service.is_null() {
        return Err(EAI_NONAME);
    }
    if flags & !AI_KNOWN != 0 || (flags & AI_CANONNAME != 0 && node.is_null()) {
        return Err(EAI_BADFLAGS);
    }
    if family != 0 && family != AF_INET && family != AF_INET6 {
        return Err(EAI_FAMILY);
    }
    if kind != 0 && kind != 1 && kind != 2 && kind != 5 {
        return Err(EAI_SOCKTYPE);
    }
    if protocol != 0 && protocol != 6 && protocol != 17 && protocol != 132 {
        return Err(if kind != 0 { EAI_SOCKTYPE } else { EAI_SERVICE });
    }
    if (kind == 1 && protocol == 17)
        || (kind == 2 && protocol != 0 && protocol != 17)
        || (kind == 5 && protocol != 0 && protocol != 132)
    {
        return Err(EAI_SOCKTYPE);
    }
    let node = if node.is_null() {
        None
    } else {
        Some(c_bytes(node, 255).ok_or(EAI_NONAME)?)
    };
    let service = if service.is_null() {
        None
    } else {
        Some(c_bytes(service, 255).ok_or(EAI_SERVICE)?)
    };
    let numeric = service.and_then(numeric_port);
    if flags & AI_NUMERICSERV != 0 && service.is_some() && numeric.is_none() {
        return Err(EAI_NONAME);
    }
    let ports = match (service, numeric) {
        (Some(name), None) => service_ports(name)?,
        _ => [numeric; 3],
    };
    let addresses = node_addresses(node, family, flags).map_err(|e| if e == NO_ADDRESS { EAI_NONAME } else { e })?;
    let mut head: *mut AddrInfo = ptr::null_mut();
    let mut tail: *mut AddrInfo = ptr::null_mut();
    for addr in addresses.all() {
        for (ty, proto) in [(1, 6), (2, 17), (1, 132), (5, 132)] {
            if protocol == 0 && kind != 5 && proto == 132 {
                continue;
            }
            if (kind != 0 && kind != ty) || (protocol != 0 && protocol != proto) {
                continue;
            }
            let port = if service.is_none() {
                0
            } else {
                match ports[match proto {
                    6 => 0,
                    17 => 1,
                    _ => 2,
                }] {
                    Some(port) => port,
                    None => continue,
                }
            };
            let entry = crate::calloc(1, mem::size_of::<Entry>()) as *mut Entry;
            if entry.is_null() {
                freeaddrinfo(head);
                return Err(EAI_MEMORY);
            }
            let entry = &mut *entry;
            let (family, first, bytes) = match addr.ip {
                IpAddr::V4(ip) => (AF_INET, ip.octets(), [0; 16]),
                IpAddr::V6(ip) => (AF_INET6, [0; 4], ip.octets()),
            };
            let port = port.to_be();
            entry.addr = SockAddr { family: family as u16, port, first, addr: bytes, scope: addr.scope };
            entry.info = AddrInfo {
                flags,
                family,
                socktype: ty,
                protocol: proto,
                addrlen: if family == AF_INET { INET_LEN } else { INET6_LEN },
                addr: ptr::addr_of_mut!(entry.addr).cast(),
                canonname: ptr::null_mut(),
                next: ptr::null_mut(),
            };
            if flags & AI_CANONNAME != 0 && head.is_null() {
                entry.name = addresses.canon.bytes;
                entry.info.canonname = entry.name.as_mut_ptr();
            }
            let info = &mut entry.info as *mut AddrInfo;
            if tail.is_null() {
                head = info;
            } else {
                (*tail).next = info;
            }
            tail = info;
        }
    }
    if head.is_null() {
        Err(EAI_SERVICE)
    } else {
        Ok(head)
    }
}

#[no_mangle]
pub unsafe extern "C" fn getaddrinfo(
    node: *const u8,
    service: *const u8,
    hints: *const AddrInfo,
    result: *mut *mut AddrInfo,
) -> i32 {
    if result.is_null() {
        *crate::__errno_location() = Errno::EFAULT as i32;
        return EAI_SYSTEM;
    }
    *result = ptr::null_mut();
    match lookup(node, service, hints) {
        Ok(info) => {
            *result = info;
            0
        }
        Err(e) => e,
    }
}

unsafe fn output(text: &[u8], dest: *mut u8, cap: u32) -> Result<(), i32> {
    if text.len() >= cap as usize {
        return Err(EAI_OVERFLOW);
    }
    ptr::copy_nonoverlapping(text.as_ptr(), dest, text.len());
    *dest.add(text.len()) = 0;
    Ok(())
}
/// NI_NOFQDN only shortens names in the machine's local DNS domain.
fn local_name_end(text: &[u8]) -> usize {
    let this = ThisHost::read();
    let hostname = this.name();
    if let Some(dot) = hostname.iter().position(|b| *b == b'.') {
        let suffix = &hostname[dot..];
        if suffix.len() > 1
            && text.len() > suffix.len()
            && equal_name(&text[text.len() - suffix.len()..], suffix)
        {
            return text.len() - suffix.len();
        }
    }
    text.len()
}

unsafe fn reverse(
    addr: *const u8,
    addrlen: u32,
    host: *mut u8,
    hostlen: u32,
    service: *mut u8,
    servicelen: u32,
    flags: i32,
) -> Result<(), i32> {
    if flags & !NI_KNOWN != 0 {
        return Err(EAI_BADFLAGS);
    }
    if addr.is_null() || addrlen < INET_LEN {
        return Err(EAI_FAMILY);
    }
    let (ip, scope) = match i32::from(ptr::read_unaligned(addr as *const u16)) {
        AF_INET => (IpAddr::from(ptr::read_unaligned(addr.add(4) as *const [u8; 4])), 0),
        AF_INET6 if addrlen >= INET6_LEN => {
            let whole = ptr::read_unaligned(addr.cast::<SockAddr>());
            (IpAddr::from(whole.addr), whole.scope)
        }
        _ => return Err(EAI_FAMILY),
    };
    let want_host = !host.is_null() && hostlen != 0;
    let want_service = !service.is_null() && servicelen != 0;
    if !want_host && !want_service {
        return Err(EAI_NONAME);
    }
    let port = u16::from_be_bytes([*addr.add(2), *addr.add(3)]);
    if want_host {
        let name = if flags & NI_NUMERICHOST == 0 {
            match hosts_reverse(ip)? {
                None if ip == ThisHost::V4 => Name::new(ThisHost::read().name()).ok(),
                listed => listed,
            }
        } else {
            None
        };
        if let Some(name) = name {
            let text = name.text();
            let end = if flags & NI_NOFQDN != 0 {
                local_name_end(text)
            } else {
                text.len()
            };
            output(&text[..end], host, hostlen)?;
        } else {
            if flags & NI_NAMEREQD != 0 {
                return Err(EAI_NONAME);
            }
            // The interface has its name, or with NI_NUMERICSCOPE its number.
            type Whole = Text<{ INET6_TEXT + 1 + netif::NAME }>;
            let text = match (ip, scope) {
                (IpAddr::V6(ip), 1..) if on_link(&ip) => {
                    let name = (flags & NI_NUMERICSCOPE == 0).then(|| netif::name(scope)).flatten();
                    match name.as_ref().map(netif::Name::text) {
                        Some(name) => Whole::of(format_args!("{ip}%{name}")),
                        None => Whole::of(format_args!("{ip}%{scope}")),
                    }
                }
                _ => Whole::of(format_args!("{ip}")),
            };
            output(text.as_ref().map_or(b"", Text::text), host, hostlen)?;
        }
    }
    if want_service {
        let name = if flags & NI_NUMERICSERV == 0 {
            service_name(port, if flags & NI_DGRAM != 0 { 17 } else { 6 })?
        } else {
            None
        };
        if let Some(name) = name {
            output(name.text(), service, servicelen)?;
        } else {
            let mut text = [0; 5];
            output(decimal(port, &mut text), service, servicelen)?;
        }
    }
    Ok(())
}

#[no_mangle]
pub unsafe extern "C" fn getnameinfo(
    addr: *const u8,
    addrlen: u32,
    host: *mut u8,
    hostlen: u32,
    service: *mut u8,
    servicelen: u32,
    flags: i32,
) -> i32 {
    match reverse(addr, addrlen, host, hostlen, service, servicelen, flags) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

#[no_mangle]
pub extern "C" fn gai_strerror(code: i32) -> *const u8 {
    let text: &[u8] = match code {
        0 => b"Success\0",
        EAI_BADFLAGS => b"Invalid resolver flags\0",
        EAI_NONAME => b"Name or service not known\0",
        EAI_AGAIN => b"Temporary name resolution failure\0",
        EAI_FAIL => b"Name resolution failure\0",
        EAI_FAMILY => b"Unsupported address family\0",
        EAI_SOCKTYPE => b"Unsupported socket type\0",
        EAI_SERVICE => b"Service unavailable for socket type\0",
        EAI_ADDRFAMILY => b"No address of the family wanted for hostname\0",
        EAI_MEMORY => b"Resolver allocation failed\0",
        EAI_SYSTEM => b"System error\0",
        EAI_OVERFLOW => b"Resolver output buffer too small\0",
        _ => b"Unknown resolver error\0",
    };
    text.as_ptr()
}

// gethostbyname is the obsolete, non-reentrant hostent interface. Its result is
// overwritten by the next call; h_errno itself is per thread. Resolution shares
// the existing bounded IPv4 resolver rather than introducing another DNS path.
#[repr(C)]
pub struct HostEnt {
    pub name: *mut u8,
    pub aliases: *mut *mut u8,
    pub addrtype: i32,
    pub length: i32,
    pub addr_list: *mut *mut u8,
}
struct HostStorage {
    entry: HostEnt,
    name: [u8; 256],
    alias_names: [[u8; 256]; 64],
    aliases: [*mut u8; 65],
    addresses: [[u8; 4]; 64],
    pointers: [*mut u8; 65],
}
static mut HOST: HostStorage = HostStorage {
    entry: HostEnt { name: ptr::null_mut(), aliases: ptr::null_mut(), addrtype: AF_INET,
                     length: 4, addr_list: ptr::null_mut() },
    name: [0; 256], alias_names: [[0; 256]; 64], aliases: [ptr::null_mut(); 65], addresses: [[0; 4]; 64],
    pointers: [ptr::null_mut(); 65],
};
#[no_mangle]
pub unsafe extern "C" fn gethostbyname(name: *const u8) -> *mut HostEnt {
    let saved_errno = *crate::__errno_location();
    let error = crate::pthread::__h_errno_location();
    // The names of the result being replaced can hold `name` itself, so it is copied.
    let name = if name.is_null() { Err(EAI_NONAME) }
               else { c_bytes(name, 256).ok_or(EAI_NONAME).and_then(Name::new) };
    let alias_names = &mut *ptr::addr_of_mut!(HOST.alias_names);
    let mut alias_count = 0;
    let result = name.and_then(|name| {
                     let text = name.text();
                     let addresses = node_addresses(Some(text), AF_INET, 0)?;
                     let mut add_alias = |alias: &[u8]| -> Result<(), i32> {
                         if equal_name(alias, addresses.canon.text()) || alias_names[..alias_count].iter()
                             .any(|n| equal_name(&n[..n.iter().position(|b| *b == 0).unwrap_or(256)], alias)) {
                             return Ok(());
                         }
                         if alias_count == alias_names.len() { return Err(EAI_MEMORY); }
                         alias_names[alias_count] = Name::new(alias)?.bytes;
                         alias_count += 1;
                         Ok(())
                     };
                     // Hosts aliases are available even when the query was the canonical name.
                     lines(b"/etc/hosts\0", |line| {
                         if let Some((addr, canon)) = hosts_line(line) {
                             if equal_name(canon, addresses.canon.text()) && addresses.all().contains(&addr) {
                                 for alias in fields(line).skip(2) { add_alias(alias)?; }
                             }
                         }
                         Ok(())
                     })?;
                     // A DNS CNAME query is also an alias of its final canonical target.
                     add_alias(text)?;
                     Ok(addresses)
                 });
    match result {
        Ok(addresses) => {
            let storage = ptr::addr_of_mut!(HOST);
            (*storage).name = addresses.canon.bytes;
            let bytes = &mut *ptr::addr_of_mut!((*storage).addresses);
            for (slot, addr) in bytes.iter_mut().zip(addresses.all()) {
                if let IpAddr::V4(ip) = addr.ip {
                    *slot = ip.octets();
                }
            }
            for i in 0..alias_count {
                (*storage).aliases[i] = ptr::addr_of_mut!((*storage).alias_names[i]).cast();
            }
            (*storage).aliases[alias_count] = ptr::null_mut();
            for i in 0..addresses.len {
                (*storage).pointers[i] = ptr::addr_of_mut!((*storage).addresses[i]).cast();
            }
            (*storage).pointers[addresses.len] = ptr::null_mut();
            (*storage).entry.name = ptr::addr_of_mut!((*storage).name).cast();
            (*storage).entry.aliases = ptr::addr_of_mut!((*storage).aliases).cast();
            (*storage).entry.addr_list = ptr::addr_of_mut!((*storage).pointers).cast();
            *error = 0;
            *crate::__errno_location() = saved_errno;
            ptr::addr_of_mut!((*storage).entry)
        }
        Err(e) => {
            *error = match e { EAI_NONAME | EAI_ADDRFAMILY => 1, EAI_AGAIN => 2, NO_ADDRESS => 4, _ => 3 };
            if e == EAI_MEMORY { *crate::__errno_location() = Errno::ENOMEM as i32; }
            else if e != EAI_SYSTEM { *crate::__errno_location() = saved_errno; }
            ptr::null_mut()
        }
    }
}
#[no_mangle]
pub extern "C" fn hstrerror(error: i32) -> *const u8 {
    match error {
        0 => b"Resolver success\0".as_ptr(),
        1 => b"Host not found\0".as_ptr(),
        2 => b"Temporary resolver failure\0".as_ptr(),
        3 => b"Unrecoverable resolver failure\0".as_ptr(),
        4 => b"No address data\0".as_ptr(),
        _ => b"Unknown resolver error\0".as_ptr(),
    }
}
