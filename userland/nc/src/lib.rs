//! One TCP stream or UDP conversation at a time.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::fd::AsFd,
    process::ExitCode,
    time::Duration,
};
const HELP: &str = "Usage: nc [-nuvz] [-w SECONDS] HOST PORT
       nc -l [-knuv] [-p PORT] [ADDRESS] [PORT]
Copy bytes between standard I/O and a TCP stream or UDP socket (-u).
Listen with -l, serve successive clients with -k, and describe the peer
with -v. Use -p for the listening port or the local source port. -z only
checks that the TCP port accepts a connection, and is refused with -l or
-u. -n takes numeric addresses only and refuses a host name instead of
looking it up.";
fn usage() -> io::Error {
    io::Error::other(HELP)
}
#[derive(Default)]
struct Options {
    listen: bool,
    keep: bool,
    udp: bool,
    verbose: bool,
    zero: bool,
    numeric: bool,
    port: Option<u16>,
    timeout: Option<Duration>,
}
/// Refuse option combinations before any socket is opened.
fn combination(o: &Options) -> io::Result<()> {
    if o.keep && !o.listen {
        return Err(io::Error::other("must use -l with -k"));
    }
    // -z probes a TCP port as a client; listening or UDP is a usage error.
    if o.zero && (o.listen || o.udp) {
        return Err(usage());
    }
    Ok(())
}
fn relay(mut socket: TcpStream, opt: &Options) -> io::Result<()> {
    let mut input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut stdin = true;
    if opt.verbose && opt.listen {
        let peer = socket.peer_addr()?;
        eprintln!("Connection received on {} {}", peer.ip(), peer.port())
    }
    let mut out = io::stdout().lock();
    let mut buf = [0; 16384];
    loop {
        let (r, i) = bu_inet::ready(&socket, stdin, opt.timeout)?;
        if !r && !i {
            return Ok(());
        }
        if r {
            let n = socket.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            out.write_all(&buf[..n])?;
            out.flush()?
        }
        if i {
            let n = input.read(&mut buf)?;
            if n == 0 {
                stdin = false
            } else {
                socket.write_all(&buf[..n])?
            }
        }
    }
}
fn datagrams(addresses: &[SocketAddr], opt: &Options) -> io::Result<()> {
    let mut peer = None;
    let socket = if opt.listen {
        UdpSocket::bind(addresses)?
    } else {
        bu_inet::try_addresses(addresses, |addr| {
            let source = if addr.is_ipv4() {
                Ipv4Addr::UNSPECIFIED.into()
            } else {
                Ipv6Addr::UNSPECIFIED.into()
            };
            let s = UdpSocket::bind(SocketAddr::new(source, opt.port.unwrap_or(0)))?;
            s.connect(addr)?;
            peer = Some(addr);
            Ok(s)
        })?
    };
    let mut input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut stdin = true;
    let mut out = io::stdout().lock();
    let mut buf = vec![0; 65535];
    loop {
        let (r, i) = bu_inet::ready(
            &socket,
            stdin && peer.is_some(),
            if peer.is_some() { opt.timeout } else { None },
        )?;
        if !r && !i {
            return Ok(());
        }
        if r {
            let (n, from) = socket.recv_from(&mut buf)?;
            if opt.listen && (opt.keep || peer.is_none()) {
                if !opt.keep {
                    socket.connect(from)?
                }
                peer = Some(from)
            }
            if opt.verbose {
                eprintln!("Received {n} bytes from {from}")
            }
            out.write_all(&buf[..n])?;
            out.flush()?
        }
        if i {
            let n = input.read(&mut buf[..8192])?;
            if n == 0 {
                stdin = false
            } else if opt.listen && opt.keep {
                socket.send_to(&buf[..n], peer.unwrap())?;
            } else {
                socket.send(&buf[..n])?;
            }
        }
    }
}
fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut args = argv.skip(1);
    let mut o = Options::default();
    let mut operands = vec![];
    while let Some(s) = args.next() {
        if s == "--version" {
            return writeln!(
                io::stdout(),
                "{}",
                bu_diag::version_line("nc", env!("CARGO_PKG_VERSION"))
            );
        }
        if s == "--help" {
            println!("{HELP}");
            return Ok(());
        }
        if s == "--" {
            operands.extend(args);
            break;
        }
        let Some(flags) = s.as_encoded_bytes().strip_prefix(b"-") else {
            operands.push(s);
            continue;
        };
        for (i, c) in flags.iter().enumerate() {
            match c {
                b'l' => o.listen = true,
                b'k' => o.keep = true,
                b'u' => o.udp = true,
                b'v' => o.verbose = true,
                b'z' => o.zero = true,
                b'n' => o.numeric = true,
                b'p' | b'w' => {
                    let tail = &flags[i + 1..];
                    let value = if tail.is_empty() {
                        args.next().ok_or_else(usage)?.into_encoded_bytes()
                    } else {
                        tail.to_vec()
                    };
                    let n = std::str::from_utf8(&value)
                        .ok()
                        .and_then(|s| s.parse::<u16>().ok())
                        .ok_or_else(usage)?;
                    if *c == b'p' {
                        o.port = Some(n)
                    } else if n > 0 {
                        o.timeout = Some(Duration::from_secs(n.into()))
                    }
                    break;
                }
                _ => return Err(usage()),
            }
        }
    }
    combination(&o)?;
    let (port, port_text) = if let Some(p) = o.port.filter(|_| o.listen) {
        (p, p.to_string().into_bytes())
    } else {
        let operand = operands.pop().ok_or_else(usage)?;
        let text = operand.as_encoded_bytes();
        (
            bu_inet::service(text, if o.udp { b"udp" } else { b"tcp" })?,
            text.to_vec(),
        )
    };
    let addresses = match operands.as_slice() {
        [] if o.listen => vec![SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port)],
        [host] => address(host.as_encoded_bytes(), &port_text, port, o.numeric)?,
        _ => return Err(usage()),
    };
    if o.udp {
        return datagrams(&addresses, &o);
    }
    if o.listen {
        let listener = TcpListener::bind(addresses.as_slice())?;
        if o.verbose {
            let local = listener.local_addr()?;
            eprintln!("Listening on {} {}", local.ip(), local.port())
        }
        loop {
            let (s, _) = listener.accept()?;
            let result = relay(s, &o);
            if !o.keep {
                return result;
            }
            if let Err(err) = result {
                if !matches!(
                    err.kind(),
                    io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                ) {
                    return Err(err);
                }
                if o.verbose {
                    eprintln!("nc: {err}")
                }
            }
        }
    }
    let socket = bu_inet::try_addresses(&addresses, |addr| {
        match o.port {
            Some(p) => bu_sys::connect_bound(addr, p, o.timeout),
            None => bu_inet::connect(addr, o.timeout),
        }
        .map_err(|e| {
            let message = e.to_string();
            let reason = message.split(" (os error ").next().unwrap_or(&message);
            io::Error::new(
                e.kind(),
                format!(
                    "connect to {} port {port} (tcp) failed: {reason}",
                    addr.ip()
                ),
            )
        })
    })?;
    if o.verbose {
        eprintln!(
            "Connection to {} {port} port [tcp/*] succeeded!",
            socket.peer_addr()?.ip()
        );
    }
    if o.zero {
        return Ok(());
    }
    relay(socket, &o)
}
/// The addresses for HOST. With -n a host that is not a numeric address is
/// refused, in the reference's words, instead of being looked up.
fn address(host: &[u8], port_text: &[u8], port: u16, numeric: bool) -> io::Result<Vec<SocketAddr>> {
    if numeric && bu_inet::parse_ip(host).is_none() && !host.contains(&b':') {
        return Err(io::Error::other(Unresolved {
            text: [
                b"getaddrinfo for host \"",
                host,
                b"\" port ",
                port_text,
                b": Name or service not known",
            ]
            .concat(),
        }));
    }
    bu_inet::endpoints(host, port)
}
/// A diagnostic whose bytes (a host or port operand) reach stderr unchanged.
#[derive(Debug)]
struct Unresolved {
    text: Vec<u8>,
}
impl std::fmt::Display for Unresolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.text.escape_ascii())
    }
}
impl std::error::Error for Unresolved {}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(Unresolved { text }) = e.get_ref().and_then(|d| d.downcast_ref()) {
                let _ = io::stderr().write_all(&[b"nc: ", &text[..], b"\n"].concat());
                return ExitCode::FAILURE;
            }
            eprintln!("nc: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{combination, Options, HELP};

    #[test]
    fn zero_io_is_refused_with_listen_or_udp() {
        for o in [
            Options {
                zero: true,
                listen: true,
                ..Options::default()
            },
            Options {
                zero: true,
                udp: true,
                ..Options::default()
            },
            Options {
                zero: true,
                listen: true,
                udp: true,
                ..Options::default()
            },
        ] {
            let e = combination(&o).expect_err("-z with -l or -u");
            assert_eq!(e.to_string(), HELP);
        }
        assert!(combination(&Options {
            zero: true,
            ..Options::default()
        })
        .is_ok());
    }
}
