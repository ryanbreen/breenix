#[cfg(not(target_os = "breenix"))]
use std::net::ToSocketAddrs;
use std::{
    fs::File,
    io::{self, Read},
    net::{IpAddr, SocketAddr, TcpStream, UdpSocket},
    os::fd::AsFd,
    time::Duration,
};

/// Each hosts, services, or resolver snapshot is limited to one MiB.
pub fn config(path: &str) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    File::open(path)?.take(1048577).read_to_end(&mut b)?;
    if b.len() > 1048576 {
        return Err(io::Error::other("network configuration too large"));
    }
    Ok(b)
}
pub fn fields(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(|b| matches!(b, b'#' | b';'))
        .next()
        .unwrap_or_default()
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty())
}
/// The first name /etc/hosts gives an address.
pub fn hosts_name(ip: IpAddr) -> Option<Vec<u8>> {
    config("/etc/hosts").ok()?.split(|b| *b == b'\n').find_map(|line| {
        let mut words = fields(line);
        (words.next().and_then(crate::parse_ip) == Some(ip)).then(|| words.next().map(Vec::from)).flatten()
    })
}
pub fn service(name: &[u8], proto: &[u8]) -> io::Result<u16> {
    if let Ok(p) = std::str::from_utf8(name).unwrap_or("").parse() {
        return Ok(p);
    }
    for line in config("/etc/services")?.split(|b| *b == 10) {
        let mut f = fields(line);
        if let (Some(n), Some(value)) = (f.next(), f.next()) {
            if n == name || f.any(|a| a == name) {
                let mut v = value.split(|b| *b == b'/');
                if let (Some(p), Some(kind)) = (v.next(), v.next()) {
                    if kind == proto {
                        if let Ok(port) = std::str::from_utf8(p).unwrap_or("").parse() {
                            return Ok(port);
                        }
                    }
                }
            }
        }
    }
    Err(io::Error::other("unknown service"))
}
pub fn endpoints(host: &[u8], port: u16) -> io::Result<Vec<SocketAddr>> {
    if let Some(ip) = crate::parse_ip(host) {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let text = std::str::from_utf8(host);
    if host.contains(&b':') {
        let literal = text.map_err(io::Error::other)?;
        // Preserve the zone across connect. Named interfaces use the host resolver.
        if let Some(a) = crate::parse_socket(format!("[{literal}]:{port}").as_bytes()) {
            return Ok(vec![a]);
        }
    }
    let mut addresses = Vec::new();
    if let Ok(data) = config("/etc/hosts") {
        for line in data.split(|b| *b == 10) {
            let mut f = fields(line);
            if let Some(ip) = f.next().and_then(crate::parse_ip) {
                if f.any(|n| n.eq_ignore_ascii_case(host)) {
                    addresses.push(SocketAddr::new(ip, port));
                }
            }
        }
    }
    if !addresses.is_empty() {
        return Ok(addresses);
    }
    let name = text.map_err(io::Error::other)?;
    #[cfg(target_os = "breenix")]
    {
        let answer =
            libbreenix::dns::resolve_auto(name).map_err(|_| io::Error::other("no address"))?;
        Ok(vec![SocketAddr::new(IpAddr::from(answer.addr), port)])
    }
    #[cfg(not(target_os = "breenix"))]
    {
        addresses.extend((name, port).to_socket_addrs()?);
        if addresses.is_empty() {
            return Err(io::Error::other("no address"));
        }
        Ok(addresses)
    }
}
/// The strerror(3) text of a socket error, without std's "(os error N)"
/// suffix. The kinds a connection reports are named here so the guest's
/// libc wording cannot leak into client diagnostics.
pub fn reason(error: &io::Error) -> String {
    use io::ErrorKind::*;
    // EMSGSIZE, for which std has no kind.
    let too_long = if cfg!(any(target_os = "linux", target_os = "breenix")) { 90 } else { 40 };
    if error.raw_os_error() == Some(too_long) {
        return "Message too long".into();
    }
    match error.kind() {
        ConnectionRefused => "Connection refused",
        ConnectionReset => "Connection reset by peer",
        TimedOut => "Connection timed out",
        HostUnreachable => "No route to host",
        NetworkUnreachable => "Network is unreachable",
        AddrInUse => "Address already in use",
        AddrNotAvailable => "Cannot assign requested address",
        _ => {
            let text = error.to_string();
            return match text.split_once(" (os error ") {
                Some((reason, _)) => reason.to_owned(),
                None => text,
            };
        }
    }
    .to_owned()
}
pub fn try_addresses<T>(
    addresses: &[SocketAddr],
    mut attempt: impl FnMut(SocketAddr) -> io::Result<T>,
) -> io::Result<T> {
    let mut last = io::Error::other("no address");
    for &addr in addresses {
        match attempt(addr) {
            Ok(value) => return Ok(value),
            Err(e) => last = e,
        }
    }
    Err(last)
}
pub fn connect(addr: SocketAddr, timeout: Option<Duration>) -> io::Result<TcpStream> {
    let s = match timeout {
        Some(t) => TcpStream::connect_timeout(&addr, t)?,
        None => TcpStream::connect(addr)?,
    };
    s.set_read_timeout(timeout)?;
    s.set_write_timeout(timeout)?;
    Ok(s)
}
pub fn udp(addr: SocketAddr, timeout: Option<Duration>) -> io::Result<UdpSocket> {
    let s = UdpSocket::bind(SocketAddr::new(
        if addr.is_ipv4() {
            std::net::Ipv4Addr::UNSPECIFIED.into()
        } else {
            std::net::Ipv6Addr::UNSPECIFIED.into()
        },
        0,
    ))?;
    s.set_read_timeout(timeout)?;
    s.set_write_timeout(timeout)?;
    Ok(s)
}
/// inet_ntop also writes a dotted suffix for deprecated compatible IPv6.
pub fn presentation(ip: IpAddr) -> String {
    if let IpAddr::V6(v) = ip {
        if (65536..=u32::MAX as u128).contains(&v.to_bits()) {
            return format!("::{}", std::net::Ipv4Addr::from_bits(v.to_bits() as u32));
        }
    }
    ip.to_string()
}
/// Wait for socket or unbuffered keyboard input, including hangup.
pub fn ready(
    fd: &impl AsFd,
    keyboard: bool,
    timeout: Option<Duration>,
) -> io::Result<(bool, bool)> {
    #[cfg(not(target_os = "breenix"))]
    {
        let stdin = io::stdin();
        let (r, _, i) = bu_sys::terminal::poll_terminal(
            fd.as_fd(),
            keyboard.then(|| stdin.as_fd()),
            false,
            timeout.map_or(-1, |d| d.as_millis().min(i32::MAX as u128) as i32),
        )?;
        Ok((r, i))
    }
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::{
            error::Error,
            io::{poll_events::POLLIN, poll_ns, PollFd},
            Fd,
        };
        use std::os::fd::AsRawFd;
        let mut fds = [
            PollFd::new(Fd::from_raw(fd.as_fd().as_raw_fd() as u64), POLLIN),
            PollFd::new(Fd::STDIN, POLLIN),
        ];
        poll_ns(
            &mut fds[..1 + usize::from(keyboard)],
            timeout.map(|d| d.as_nanos() as u64),
        )
        .map_err(|Error::Os(e)| io::Error::from_raw_os_error(e as i32))?;
        Ok((fds[0].revents != 0, fds[1].revents != 0))
    }
}
