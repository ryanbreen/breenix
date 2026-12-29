//! DNS client library for Breenix: a host's addresses from the servers of its
//! network, over UDP, or TCP for an answer that does not fit. `message.rs` has
//! the messages, `order.rs` the order to try addresses in, and `conf.rs`
//! resolv.conf(5).
//!
//! # Example
//!
//! This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
//!
//! ```rust,no_run
//! use libbreenix::dns::{resolve, SLIRP_DNS};
//!
//! // Resolve hostname using QEMU's DNS server
//! match resolve("www.google.com", SLIRP_DNS) {
//!     Ok(result) => println!("IP: {:?}", result.addr),
//!     Err(e) => println!("DNS error: {:?}", e),
//! }
//! ```

pub mod conf;
pub mod message;
pub mod order;

pub use message::{
    encode_query, DnsLookup, DnsResult, Families, CLASS_IN, MAX_ANSWERS, TYPE_A, TYPE_AAAA, TYPE_CNAME,
};

use core::net::{IpAddr, SocketAddr};

use crate::error::Error;
use crate::io::{poll, poll_events::{POLLIN, POLLOUT}, PollFd};
use crate::socket::{self, socket, SOCK_CLOEXEC, SOCK_DGRAM, SOCK_NONBLOCK, SOCK_STREAM};
use crate::syscall::{nr, raw};
use crate::time::now_monotonic;
use crate::types::Fd;
#[cfg(feature = "std")]
use crate::types::Timespec;
use message::Questions;
use order::{Own, Policy};

// ============================================================================
// Constants
// ============================================================================

/// DNS port
pub const DNS_PORT: u16 = 53;

/// Maximum hostname length
pub const MAX_HOSTNAME_LEN: usize = 255;

/// DNS query/response buffer size (RFC 1035)
pub const DNS_BUF_SIZE: usize = 512;

/// How much of an answer over TCP is read. The addresses are at its start, and
/// the most that count here fit.
const STREAM_BUF_SIZE: usize = 4096;

/// How long a server has to answer over TCP.
const STREAM_MS: u64 = 1_500;

/// How long a program that has addresses of one kind waits for the other (RFC
/// 8305 section 3's Resolution Delay).
const RESOLUTION_DELAY_MS: u64 = 50;

/// Independent budget for automatic resolution, including configuration discovery.
pub const RESOLUTION_DEADLINE_MS: u64 = 20_000;

/// QEMU SLIRP's built-in DNS server
pub const SLIRP_DNS: [u8; 4] = [10, 0, 2, 3];

/// Parallels Desktop shared networking DNS/gateway
pub const PARALLELS_DNS: [u8; 4] = [10, 211, 55, 1];

/// Google's public DNS server
pub const GOOGLE_DNS: [u8; 4] = [8, 8, 8, 8];

// ============================================================================
// Error Types
// ============================================================================

/// DNS resolution error
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsError {
    /// Failed to create socket
    SocketError,
    /// Failed to bind socket
    BindError,
    /// Failed to send query
    SendError,
    /// Failed to receive response
    RecvError,
    /// Response timeout (no response received)
    Timeout,
    /// The complete automatic resolution exhausted its own phase budget.
    ResolutionDeadline,
    /// Failed to parse response
    ParseError,
    /// DNS server returned an error (RCODE in response)
    /// Common values: 1=FormatError, 2=ServerFailure, 3=NXDOMAIN
    ServerError(u8),
    /// The name has no address of the kinds asked for
    NoAddress,
    /// The answer did not fit in a datagram, and did not come whole over TCP
    Truncated,
    /// Hostname too long
    HostnameTooLong,
    /// Invalid hostname format
    InvalidHostname,
}

impl From<Error> for DnsError {
    fn from(_e: Error) -> Self {
        // Map OS errors to the closest DnsError variant.
        // Since DnsError predates the unified Error type, we map generically.
        DnsError::SocketError
    }
}

/// Draw transaction IDs from the pool without waiting for credited entropy at boot.
/// IDs may be predictable before the pool is ready.
fn generate_txid() -> Result<u16, DnsError> {
    let mut bytes = [0; 2];
    let mut used = 0;
    while used < bytes.len() {
        let n = unsafe {
            raw::syscall3(
                nr::GETRANDOM,
                bytes[used..].as_mut_ptr() as u64,
                (bytes.len() - used) as u64,
                crate::syscall::GRND_INSECURE as u64,
            )
        } as i64;
        if n <= 0 || n as usize > bytes.len() - used {
            return Err(DnsError::SocketError);
        }
        used += n as usize;
    }
    Ok(u16::from_ne_bytes(bytes))
}

// ============================================================================
// Internal helpers
// ============================================================================

/// Close a file descriptor (used internally for cleanup).
fn close_fd(fd: Fd) {
    unsafe {
        raw::syscall1(nr::CLOSE, fd.raw());
    }
}

// ============================================================================
// High-Level API
// ============================================================================

/// Where a computer asks the others on its network for a name under `.local`, which no DNS server
/// needs to know: a one-shot question of multicast DNS (RFC 6762, section 5.1). `resolve_all` asks
/// there as it asks a server.
pub const LOCAL_NAMES: [u8; 4] = [224, 0, 0, 251];
const LOCAL_NAMES_PORT: u16 = 5353;

/// Whether `hostname` is a computer's own name on the local network.
pub fn is_local(hostname: &str) -> bool {
    let name = hostname.strip_suffix('.').unwrap_or(hostname).as_bytes();
    name.len() > 6 && name[name.len() - 6..].eq_ignore_ascii_case(b".local")
}

/// Where `server` is asked.
fn endpoint(server: SocketAddr) -> SocketAddr {
    if server.ip() == IpAddr::from(LOCAL_NAMES) { (LOCAL_NAMES, LOCAL_NAMES_PORT).into() } else { server }
}

/// Whether what came from `source` can be the answer of `server`. The computer that has a local
/// name answers from its own address.
fn expected_source(source: &SocketAddr, server: &SocketAddr) -> bool {
    let from = if server.ip() == IpAddr::from(LOCAL_NAMES) { source.is_ipv4() } else { source.ip() == server.ip() };
    from && source.port() == server.port()
}

/// The first IPv4 address that `dns_server` gives for `hostname`.
pub fn resolve(hostname: &str, dns_server: [u8; 4]) -> Result<DnsResult, DnsError> {
    resolve_all(hostname, (dns_server, DNS_PORT).into(), Families::V4).map(|reply| reply.answers[0])
}

/// The addresses of the kinds in `families` that `server` gives for `hostname`,
/// asked for at the same time. It waits for the answer about each kind.
pub fn resolve_all(hostname: &str, server: SocketAddr, families: Families) -> Result<DnsLookup, DnsError> {
    resolve_until(hostname, server, families, u64::MAX, u64::MAX)
}

/// The same, for a program that can do with one kind: once it has addresses,
/// the other kind's are only waited for a moment.
pub fn resolve_soon(hostname: &str, server: SocketAddr, families: Families) -> Result<DnsLookup, DnsError> {
    resolve_until(hostname, server, families, RESOLUTION_DELAY_MS, u64::MAX)
}

fn monotonic_ms() -> Result<u64, DnsError> {
    now_monotonic()
        .map(|t| (t.tv_sec.max(0) as u64).saturating_mul(1000)
            .saturating_add(t.tv_nsec.max(0) as u64 / 1_000_000))
        .map_err(|_| DnsError::RecvError)
}

fn check_resolution_deadline(deadline: u64) -> Result<(), DnsError> {
    if monotonic_ms()? >= deadline {
        Err(DnsError::ResolutionDeadline)
    } else {
        Ok(())
    }
}

/// `patience` is how many milliseconds the second answer has after addresses
/// came in the first.
fn resolve_until(
    hostname: &str,
    server: SocketAddr,
    families: Families,
    patience: u64,
    resolution_deadline: u64,
) -> Result<DnsLookup, DnsError> {
    if hostname.is_empty() {
        return Err(DnsError::InvalidHostname);
    }
    if hostname.len() > MAX_HOSTNAME_LEN {
        return Err(DnsError::HostnameTooLong);
    }
    let server = endpoint(server);
    let mut asked = Questions::new(hostname, families, [generate_txid()?, generate_txid()?]);
    let fd = socket(socket::family(&server), SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0)
        .map_err(|_| DnsError::SocketError)?;
    let result = exchange(fd, &server, &mut asked, patience, resolution_deadline);
    close_fd(fd);
    result?;
    for at in 0..2 {
        let mut question = [0; DNS_BUF_SIZE];
        if let Some(len) = asked.reopen(at, &mut question) {
            let mut answer = [0; STREAM_BUF_SIZE];
            let deadline = monotonic_ms()?.saturating_add(STREAM_MS).min(resolution_deadline);
            // Without it, there may still be addresses of the other kind.
            let len = ask_by_stream(&server, &question[..len], &mut answer, deadline).unwrap_or(0);
            check_resolution_deadline(resolution_deadline)?;
            asked.take(&answer[..len]);
        }
    }
    asked.finish()
}

/// Wait until `fd` is ready for `events`. False once it is `deadline`.
fn ready(fd: Fd, events: i16, deadline: u64) -> Result<bool, DnsError> {
    loop {
        let remaining = deadline.saturating_sub(monotonic_ms()?);
        if remaining == 0 {
            return Ok(false);
        }
        match poll(&mut [PollFd::new(fd, events)], remaining.min(i32::MAX as u64) as i32) {
            Ok(0) => return Ok(false),
            Ok(_) => return Ok(true),
            Err(Error::Os(e)) if e == crate::errno::Errno::EINTR => {}
            Err(_) => return Err(DnsError::RecvError),
        }
    }
}

/// Ask `server` over TCP, where each message has its length before it (RFC
/// 7766). Returns the length of the answer, or of as much as `answer` holds.
fn ask_by_stream(server: &SocketAddr, question: &[u8], answer: &mut [u8], deadline: u64) -> Result<usize, DnsError> {
    let fd = socket(socket::family(server), SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0)
        .map_err(|_| DnsError::SocketError)?;
    let result = converse(fd, server, question, answer, deadline);
    close_fd(fd);
    result
}

fn converse(
    fd: Fd,
    server: &SocketAddr,
    question: &[u8],
    answer: &mut [u8],
    deadline: u64,
) -> Result<usize, DnsError> {
    let in_time = |events| match ready(fd, events, deadline) {
        Ok(false) => Err(DnsError::Timeout),
        result => result,
    };
    match socket::connect(fd, server) {
        Ok(()) | Err(Error::Os(crate::errno::Errno::EINPROGRESS | crate::errno::Errno::EINTR)) => {}
        Err(_) => return Err(DnsError::SendError),
    }
    in_time(POLLOUT)?;
    let mut message = [0; 2 + DNS_BUF_SIZE];
    message[..2].copy_from_slice(&(question.len() as u16).to_be_bytes());
    let message = &mut message[..2 + question.len()];
    message[2..].copy_from_slice(question);
    // A new connection has room for it all. One that failed says so here.
    if socket::send_quietly(fd, message).ok() != Some(message.len()) {
        return Err(DnsError::SendError);
    }
    let receive = |buf: &mut [u8]| {
        let mut got = 0;
        while got < buf.len() {
            in_time(POLLIN)?;
            match socket::recv_from(fd, &mut buf[got..]) {
                Ok((0, _)) => return Err(DnsError::RecvError),
                Ok((more, _)) => got += more,
                Err(Error::Os(crate::errno::Errno::EAGAIN | crate::errno::Errno::EINTR)) => {}
                Err(_) => return Err(DnsError::RecvError),
            }
        }
        Ok(())
    };
    let mut len = [0; 2];
    receive(&mut len)?;
    let len = usize::from(u16::from_be_bytes(len)).min(answer.len());
    receive(&mut answer[..len])?;
    Ok(len)
}

/// Ask `server` what is open of `asked`, up to three times. The time for its
/// answers can run out, which `asked` shows.
fn exchange(
    fd: Fd,
    server: &SocketAddr,
    asked: &mut Questions,
    patience: u64,
    resolution_deadline: u64,
) -> Result<(), DnsError> {
    let mut buf = [0; DNS_BUF_SIZE];
    for _ in 0..3 {
        check_resolution_deadline(resolution_deadline)?;
        let mut sent = 0;
        while let Some(len) = asked.open(sent, &mut buf) {
            if len == 0 {
                return Err(DnsError::InvalidHostname);
            }
            socket::send_to(fd, &buf[..len], server).map_err(|_| DnsError::SendError)?;
            sent += 1;
        }
        let mut deadline = monotonic_ms()?.saturating_add(500).min(resolution_deadline);
        while ready(fd, POLLIN, deadline)? {
            check_resolution_deadline(resolution_deadline)?;
            let (n, source) = match socket::recv_from(fd, &mut buf) {
                Ok(got) => got,
                Err(Error::Os(e)) if e == crate::errno::Errno::EAGAIN || e == crate::errno::Errno::EINTR => {
                    continue
                }
                Err(_) => return Err(DnsError::RecvError),
            };
            if source.is_none_or(|source| !expected_source(&source, server)) {
                continue;
            }
            if asked.take(&buf[..n]) {
                return Ok(());
            }
            if asked.found() {
                deadline = deadline.min(monotonic_ms()?.saturating_add(patience));
            }
        }
        if asked.found() && patience != u64::MAX {
            break;
        }
    }
    Ok(())
}

/// Read the file at `path`, up to the length of `buf`. None if there is none.
fn read_file<'a>(path: &str, buf: &'a mut [u8]) -> Result<Option<&'a [u8]>, DnsError> {
    let fd = match crate::fs::open(path, crate::fs::O_RDONLY) {
        Ok(fd) => fd,
        Err(Error::Os(crate::errno::Errno::ENOENT)) => return Ok(None),
        Err(_) => return Err(DnsError::RecvError),
    };
    let mut used = 0;
    let read = loop {
        match crate::fs::read(fd, &mut buf[used..]) {
            Ok(0) => break Ok(used),
            Ok(more) => used += more,
            Err(_) => break Err(DnsError::RecvError),
        }
    };
    close_fd(fd);
    read.map(|size| Some(&buf[..size]))
}

/// The servers of /etc/resolv.conf: the network's, or those that somebody wrote
/// there. If it has none, the network's.
///
/// DHCP management remains authoritative while discovery or renewal is pending.
/// Static virtual-network fallbacks are only for interfaces without DHCP policy.
fn network_servers() -> Result<(bool, [Option<SocketAddr>; conf::SERVERS]), DnsError> {
    let mut buf = [0; 2048];
    let text = read_file("/etc/resolv.conf", &mut buf).ok().flatten().unwrap_or_default();
    if let Some(chosen) = chosen_servers(text, crate::netdev::index) {
        return Ok(chosen);
    }
    let text = read_file("/proc/net/pnp", &mut buf)?.unwrap_or_default();
    Ok(parse_network_servers(text, crate::netdev::index))
}

/// The servers that /etc/resolv.conf has, if any. Only one with the kernel's
/// `#MANUAL` leaves the fallbacks to be asked too.
fn chosen_servers(
    text: &[u8],
    scope: impl Fn(&str) -> Option<u32>,
) -> Option<(bool, [Option<SocketAddr>; conf::SERVERS])> {
    let (_, servers) = parse_network_servers(text, scope);
    let manual = text.split(|byte| *byte == b'\n').any(|line| line == b"#MANUAL");
    servers[0].map(|_| (!manual, servers))
}

fn parse_network_servers(
    text: &[u8],
    scope: impl Fn(&str) -> Option<u32>,
) -> (bool, [Option<SocketAddr>; conf::SERVERS]) {
    let mut config = conf::Config::new();
    let mut required = false;
    for line in text.split(|byte| *byte == b'\n') {
        required |= line == b"#PROTO: DHCP";
        config.line(line.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty()), &scope);
    }
    let mut servers = [None; conf::SERVERS];
    servers.iter_mut().zip(config.servers()).for_each(|(slot, server)| *slot = Some(server));
    (required, servers)
}

/// The servers to ask, in turn. A virtual network whose router tells of none
/// still has one of the well-known ones.
fn resolver_candidates(dhcp_required: bool, told: [Option<SocketAddr>; conf::SERVERS]) -> [Option<SocketAddr>; 6] {
    let known = [GOOGLE_DNS, PARALLELS_DNS, SLIRP_DNS];
    core::array::from_fn(|at| match at.checked_sub(told.len()) {
        None => told[at],
        Some(at) => (!dhcp_required).then_some((known[at], DNS_PORT).into()),
    })
}

/// This host's IPv6 addresses.
const OWN: usize = 32;

fn own_addresses() -> [Option<Own>; OWN] {
    let mut buf = [0; 2048];
    let text = read_file("/proc/net/if_inet6", &mut buf).ok().flatten().unwrap_or_default();
    let mut own = [None; OWN];
    let rows = text.split(|byte| *byte == b'\n').filter_map(Own::parse);
    own.iter_mut().zip(rows).for_each(|(slot, row)| *slot = Some(row));
    own
}

/// The address this host would send to `to` from, if it has a way there. No
/// packet is sent.
fn source_to(to: &IpAddr) -> Option<IpAddr> {
    let to = SocketAddr::new(*to, DNS_PORT);
    let fd = socket(socket::family(&to), SOCK_DGRAM | SOCK_CLOEXEC, 0).ok()?;
    let from = socket::connect(fd, &to).and_then(|()| socket::local_address(fd));
    close_fd(fd);
    from.ok().map(|from| from.ip())
}

/// Put the addresses of `lookup` in the order to try them (RFC 6724). Those of
/// IPv4 alone stay as they came.
fn put_in_order(lookup: &mut DnsLookup, own: &[Option<Own>; OWN]) {
    let list = &mut lookup.answers[..lookup.len];
    if list.len() < 2 || list.iter().all(|answer| answer.addr.is_ipv4()) {
        return;
    }
    let usable = own.map(|own| own.unwrap_or(Own::NONE));
    let mut ranked = [None; 2 * MAX_ANSWERS];
    for (at, (slot, answer)) in ranked.iter_mut().zip(list.iter()).enumerate() {
        let from = source_to(&answer.addr);
        *slot = Some((order::rank(&Policy::DEFAULT, at, &answer.addr, from.as_ref(), &usable), *answer));
    }
    let ranked = &mut ranked[..list.len()];
    ranked.sort_unstable_by_key(|entry| entry.map(|(rank, _)| rank));
    list.iter_mut().zip(ranked.iter().flatten()).for_each(|(slot, (_, answer))| *slot = *answer);
}

/// Say on standard error what the resolver does, if BREENIX_DNS_TRACE is set.
#[cfg(feature = "std")]
fn trace(message: core::fmt::Arguments<'_>) {
    if std::env::var_os("BREENIX_DNS_TRACE").is_some() {
        eprintln!("[dns] {message}");
    }
}

/// The addresses of `hostname`, in the order to try them, from the servers of
/// the network this host is on. They are of both kinds if it has an IPv6 address
/// that reaches past its link: nothing is asked for that it cannot use.
///
/// Of a name with addresses of one kind, the other kind's are only waited for a
/// moment. An address that no other host has is left out.
///
/// Interfaces that DHCP manages use only the servers the network told of. Others
/// try the established static servers for their virtual network too.
pub fn lookup_auto(hostname: &str) -> Result<DnsLookup, DnsError> {
    let resolution_deadline = monotonic_ms()?.saturating_add(RESOLUTION_DEADLINE_MS);
    #[cfg(feature = "std")]
    let total_start = now_monotonic().unwrap_or(Timespec { tv_sec: 0, tv_nsec: 0 });
    let (required, told) = network_servers()?;
    let own = own_addresses();
    // Whoever has a local name does not say that it has no address of a kind,
    // and an IPv6 one would need its link.
    let local = is_local(hostname);
    let families = Families { v4: true, v6: !local && own.iter().flatten().any(Own::reaches_out) };
    check_resolution_deadline(resolution_deadline)?;

    let mut last_err = DnsError::Timeout;
    // The computers on the network know their own names better than a server does.
    let nearest = local.then_some(SocketAddr::from((LOCAL_NAMES, LOCAL_NAMES_PORT)));
    for server in nearest.iter().chain(resolver_candidates(required, told).iter().flatten()) {
        #[cfg(feature = "std")]
        let attempt_start = now_monotonic().unwrap_or(Timespec { tv_sec: 0, tv_nsec: 0 });
        let result = resolve_until(hostname, *server, families, RESOLUTION_DELAY_MS, resolution_deadline);
        check_resolution_deadline(resolution_deadline)?;
        #[cfg(feature = "std")]
        trace(format_args!(
            "'{hostname}' via {server}: {:?} ({}ms, total {}ms)",
            result.as_ref().map(|found| found.addresses()),
            elapsed_ms(&attempt_start),
            elapsed_ms(&total_start)
        ));
        match result {
            Ok(mut found) => {
                found.retain(|addr| !useless(addr));
                if found.len != 0 {
                    put_in_order(&mut found, &own);
                    return Ok(found);
                }
                last_err = DnsError::NoAddress;
            }
            Err(DnsError::ResolutionDeadline) => return Err(DnsError::ResolutionDeadline),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Whether a server that gives `addr` does so to say that it does not want to
/// tell.
fn useless(addr: &IpAddr) -> bool {
    match addr {
        IpAddr::V4(addr) => addr.octets()[0] == 0 || addr.is_loopback(),
        IpAddr::V6(addr) => addr.is_unspecified() || addr.is_loopback(),
    }
}

/// The address of `hostname` to try first (`lookup_auto`).
pub fn resolve_auto(hostname: &str) -> Result<DnsResult, DnsError> {
    lookup_auto(hostname).map(|found| found.answers[0])
}

/// Compute elapsed milliseconds since a start time.
#[cfg(feature = "std")]
fn elapsed_ms(start: &Timespec) -> u64 {
    let now = now_monotonic().unwrap_or(Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    });
    let start_ms = start.tv_sec as u64 * 1000 + start.tv_nsec as u64 / 1_000_000;
    let now_ms = now.tv_sec as u64 * 1000 + now.tv_nsec as u64 / 1_000_000;
    now_ms.saturating_sub(start_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(addr: [u8; 4], port: u16) -> SocketAddr {
        (addr, port).into()
    }

    #[test]
    fn dhcp_policy_keeps_discovery_and_lease_dns_off_virtual_fallbacks() {
        let candidates = |text: &str| {
            let (required, told) = parse_network_servers(text.as_bytes(), |_| Some(2));
            resolver_candidates(required, told).into_iter().flatten().map(|server| server.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(candidates("#PROTO: DHCP\n"), [""; 0]);
        assert_eq!(candidates("#PROTO: DHCP\nnameserver 192.0.2.53\nnameserver fe80::1%eth0\n"),
            ["192.0.2.53:53", "[fe80::1%2]:53"]);
        assert_eq!(candidates("#MANUAL\n").len(), 3);
        let chosen = |text: &str| chosen_servers(text.as_bytes(), |_| Some(2))
            .map(|(only, told)| resolver_candidates(only, told).into_iter().flatten().count());
        assert_eq!(chosen("search example\n"), None);
        assert_eq!(chosen("nameserver 192.0.2.7\n"), Some(1));
        assert_eq!(chosen("nameserver  192.0.2.7 \nnameserver\t \t192.0.2.8\n"), Some(2));
        assert_eq!(chosen("#MANUAL\nnameserver 192.0.2.7\n"), Some(4));
    }

    #[test]
    fn an_address_that_no_other_host_has_does_not_hide_the_others() {
        let list = ["::1", "192.0.2.7", "0.0.0.0", "2001:db8::7", "127.0.0.1", "::"].map(|text| text.parse().unwrap());
        let mut found = DnsLookup {
            answers: core::array::from_fn(|at| DnsResult { addr: list[at % list.len()], ttl: 60 }),
            len: list.len(),
            canonical: [0; 256],
            canonical_len: 0,
        };
        found.retain(|addr| !useless(addr));
        assert_eq!(found.addresses().iter().map(|answer| answer.addr).collect::<Vec<_>>(), [list[1], list[3]]);
    }

    #[test]
    fn answers_come_from_who_was_asked() {
        let server = at([192, 0, 2, 53], DNS_PORT);
        assert!(expected_source(&server, &server));
        assert!(!expected_source(&at([192, 0, 2, 54], 53), &server));
        assert!(!expected_source(&at([192, 0, 2, 53], 54), &server));
        // Whoever has a local name answers for it, from the port that was asked.
        let local = endpoint(at(LOCAL_NAMES, DNS_PORT));
        assert!(expected_source(&at([192, 0, 2, 7], 5353), &local));
        assert!(!expected_source(&at([192, 0, 2, 7], 53), &local));
        assert_eq!(["paint.local", "Paint.LOCAL.", ".local", "local", "paint.local.test"].map(is_local), [true, true, false, false, false]);
    }
}
