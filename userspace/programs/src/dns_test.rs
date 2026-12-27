//! Exercise the real DNS client against a local resolver fixture, over UDP and TCP.
//! Loopback works with every NIC profile, including a disconnected VMware NIC.
//! A missing response, wrong answer, wrong RCODE or repeated transaction ID fails.
use libbreenix::dns::{self, DnsError};
use libbreenix::process::{fork, waitpid, wexitstatus, wifexited, yield_now, ForkResult};
use libbreenix::signal::{kill, SIGKILL};
use libbreenix::types::Fd;
use libbreenix::socket::{self, SockAddrIn, AF_INET, SOCK_DGRAM, SOCK_NONBLOCK, SOCK_STREAM};
use std::time::{Duration, Instant};

const LOCAL: [u8; 4] = [127, 0, 0, 1];
const ANSWER: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 0, 2, 42);

/// A name with so many addresses that they do not fit in a datagram.
const MANY: &str = "many.breenix.test";
const COUNT: u8 = 32;

struct Resolver(i32);
impl Drop for Resolver {
    fn drop(&mut self) {
        if self.0 != 0 {
            let _ = kill(self.0, SIGKILL);
            let mut status = 0;
            let _ = waitpid(self.0, &mut status, 0);
        }
    }
}

/// The answer to `question`, for the IPv4 addresses of `MANY`: the first `count` of them.
fn many(question: &[u8], count: u8) -> Vec<u8> {
    let mut answer = question.to_vec();
    (answer[2], answer[3], answer[7]) = (0x81, 0x80, count);
    for last in 1..=count {
        answer.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 2, last]);
    }
    answer
}

/// Say over UDP that the IPv4 addresses do not fit, keep silent about the IPv6 ones, and give
/// all over TCP.
fn serve_many(fd: Fd, stream: Fd) -> Result<(), &'static str> {
    let deadline = Instant::now() + Duration::from_secs(30);
    for kind in [dns::TYPE_A, dns::TYPE_AAAA] {
        let mut query = [0u8; dns::DNS_BUF_SIZE];
        let mut source = SockAddrIn::default();
        let len = loop {
            match socket::recvfrom(fd, &mut query, Some(&mut source)) {
                Ok(len) => break len,
                Err(_) if Instant::now() < deadline => { let _ = yield_now(); }
                Err(_) => return Err("resolver receive deadline"),
            }
        };
        if u16::from_be_bytes([query[len - 4], query[len - 3]]) != kind {
            return Err("resolver was asked for another kind of address");
        }
        if kind == dns::TYPE_A {
            let mut cut = many(&query[..len], 1);
            cut[2] |= 2;
            if socket::sendto(fd, &cut, &source).ok() != Some(cut.len()) {
                return Err("resolver send failed");
            }
        }
    }
    let peer = socket::accept(stream, None).map_err(|_| "resolver accept failed")?;
    let mut message = Vec::new();
    while message.len() < 2 || message.len() < 2 + usize::from(u16::from_be_bytes([message[0], message[1]])) {
        let mut part = [0; 64];
        match socket::recv(peer, &mut part) {
            Ok(len) if len != 0 => message.extend(&part[..len]),
            _ => return Err("resolver stream receive failed"),
        }
    }
    let answer = many(&message[2..], COUNT);
    // In two parts, as a stream can bring it.
    let whole = [&(answer.len() as u16).to_be_bytes()[..], &answer].concat();
    for part in whole.chunks(300) {
        if socket::send(peer, part).ok() != Some(part.len()) {
            return Err("resolver stream send failed");
        }
    }
    let _ = libbreenix::io::close(peer);
    Ok(())
}

fn serve(fd: Fd) -> Result<(), &'static str> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut previous_id = None;
    for index in 0..5 {
        let mut query = [0u8; dns::DNS_BUF_SIZE];
        let mut source = SockAddrIn::default();
        let len = loop {
            match socket::recvfrom(fd, &mut query, Some(&mut source)) {
                Ok(len) => break len,
                Err(_) if Instant::now() < deadline => { let _ = yield_now(); }
                Err(_) => return Err("resolver receive deadline"),
            }
        };
        let id = u16::from_be_bytes([query[0], query[1]]);
        let hostname = match index {
            0 => "www.breenix.test",
            2 => "missing.breenix.test",
            _ => "example.breenix.test",
        };
        let mut expected = [0u8; dns::DNS_BUF_SIZE];
        let expected_len = dns::encode_query(hostname, id, &mut expected);
        if len != expected_len || query[..len] != expected[..len] {
            return Err("resolver received an incorrect question");
        }
        if index == 4 && previous_id == Some(id) {
            return Err("transaction ID did not change");
        }
        previous_id = Some(id);
        query[2] = 0x81;
        query[3] = if index == 2 { 0x83 } else { 0x80 };
        query[7] = if index == 2 { 0 } else { 1 };
        let mut response_len = len;
        if index != 2 {
            // Compressed name, A/IN, TTL 60, four octets of RDATA.
            let ip = ANSWER.octets();
            let answer = [0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4,
                ip[0], ip[1], ip[2], ip[3]];
            query[len..len + answer.len()].copy_from_slice(&answer);
            response_len += answer.len();
        }
        if socket::sendto(fd, &query[..response_len], &source).ok() != Some(response_len) {
            return Err("resolver send failed");
        }
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let fd = socket::socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK, 0)
        .map_err(|e| format!("resolver socket: {e:?}"))?;
    socket::bind_inet(fd, &SockAddrIn::new(LOCAL, dns::DNS_PORT))
        .map_err(|e| format!("resolver bind: {e:?}"))?;
    let stream = socket::socket(AF_INET, SOCK_STREAM, 0).map_err(|e| format!("resolver stream: {e:?}"))?;
    socket::bind_inet(stream, &SockAddrIn::new(LOCAL, dns::DNS_PORT))
        .and_then(|()| socket::listen(stream, 1))
        .map_err(|e| format!("resolver listen: {e:?}"))?;
    let mut resolver = match fork().map_err(|e| format!("resolver fork: {e:?}"))? {
        ForkResult::Child => {
            let result = serve(fd).and_then(|()| serve_many(fd, stream));
            let _ = libbreenix::io::close(fd);
            if let Err(message) = result { eprintln!("DNS_TEST: fixture FAILED {message}"); }
            std::process::exit(if result.is_ok() { 0 } else { 1 });
        }
        ForkResult::Parent(pid) => Resolver(pid.raw() as i32),
    };
    let _ = libbreenix::io::close(fd);
    let _ = libbreenix::io::close(stream);
    for (name, hostname) in [("local_resolve", "www.breenix.test"),
        ("example_resolve", "example.breenix.test")] {
        let result = dns::resolve(hostname, LOCAL).map_err(|e| format!("{name}: {e:?}"))?;
        if result.addr != ANSWER || result.ttl != 60 { return Err(format!("{name}: wrong answer")); }
        println!("DNS_TEST: {name} OK");
    }
    if !matches!(dns::resolve("missing.breenix.test", LOCAL), Err(DnsError::ServerError(3))) {
        return Err("NXDOMAIN did not return RCODE 3".into());
    }
    println!("DNS_TEST: nxdomain OK");
    if !matches!(dns::resolve("", LOCAL), Err(DnsError::InvalidHostname)) {
        return Err("empty hostname accepted".into());
    }
    println!("DNS_TEST: empty_hostname OK");
    if !matches!(dns::resolve(&"a".repeat(256), LOCAL), Err(DnsError::HostnameTooLong)) {
        return Err("long hostname accepted".into());
    }
    println!("DNS_TEST: long_hostname OK");
    for _ in 0..2 {
        let answer = dns::resolve("example.breenix.test", LOCAL)
            .map_err(|e| format!("transaction query: {e:?}"))?;
        if answer.addr != ANSWER { return Err("transaction query returned wrong answer".into()); }
    }
    let start = Instant::now();
    let answer = dns::resolve_soon(MANY, (LOCAL, dns::DNS_PORT).into(), dns::Families::BOTH)
        .map_err(|e| format!("answer over TCP: {e:?}"))?;
    let (took, came) = (start.elapsed(), answer.addresses());
    let whole = (1..=COUNT).eq(came.iter().map(|answer| match answer.addr {
        std::net::IpAddr::V4(addr) => addr.octets()[3],
        _ => 0,
    }));
    if !whole { return Err(format!("answer over TCP: {} of {COUNT} addresses", came.len())); }
    println!("DNS_TEST: truncated_by_tcp OK");
    // The second kind has a moment, and not the three attempts of 500 ms.
    if took >= Duration::from_millis(450) { return Err(format!("a silent AAAA took {took:?}")); }
    println!("DNS_TEST: silent_aaaa OK ({} ms)", took.as_millis());
    let mut status = 0;
    let reaped = waitpid(resolver.0, &mut status, 0).map_err(|e| format!("resolver wait: {e:?}"))?;
    if reaped.raw() as i32 != resolver.0 || !wifexited(status) || wexitstatus(status) != 0 {
        return Err("resolver failed its question/transaction assertions".into());
    }
    resolver.0 = 0;
    println!("DNS_TEST: txid_varies OK");
    Ok(())
}

fn main() {
    println!("DNS Test: Starting local resolver");
    match run() {
        Ok(()) => println!("DNS Test: All tests passed!"),
        Err(message) => { eprintln!("DNS_TEST: FAILED {message}"); std::process::exit(1); }
    }
}
