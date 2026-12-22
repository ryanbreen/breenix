//! One TCP stream or UDP conversation at a time, or a check of TCP ports.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::fd::AsFd,
    process::ExitCode,
    time::Duration,
};
const HELP: &str = "Usage: nc [-Nnuvz] [-w SECONDS] [-p SOURCE_PORT] HOST PORT...
       nc -l [-knuv] [-p PORT] [ADDRESS] [PORT]
Copy bytes between standard I/O and a TCP stream or UDP socket (-u).
Listen with -l, serve successive clients with -k, and describe the peer
with -v. Listen on port 0 to let the system choose a free port and use
-v to see the chosen port. Use -p for the listening or source port. -N shuts
down the sending side of the stream once standard input ends. -z only
checks which TCP ports accept a connection, reporting each that does, and
is refused with -l or -u. A PORT is a number, a service name, or a range
LOW-HIGH; only -z takes more than one. -n takes numeric addresses only and
refuses a host name instead of looking it up.";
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
    shutdown: bool,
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
fn stdin() -> io::Result<File> {
    Ok(File::from(io::stdin().as_fd().try_clone_to_owned()?))
}
fn relay(
    mut socket: TcpStream,
    opt: &Options,
    mut input: File,
    mut out: impl Write,
) -> io::Result<()> {
    let mut stdin = true;
    if opt.verbose && opt.listen {
        let peer = socket.peer_addr()?;
        eprintln!("Connection received on {} {}", peer.ip(), peer.port())
    }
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
                stdin = false;
                if opt.shutdown {
                    socket.shutdown(Shutdown::Write)?
                }
            } else {
                socket.write_all(&buf[..n])?
            }
        }
    }
}
fn datagrams(addresses: &[SocketAddr], opt: &Options) -> io::Result<()> {
    let mut peer = None;
    let socket = if opt.listen {
        let socket = UdpSocket::bind(addresses)?;
        if opt.verbose {
            announce(socket.local_addr()?);
        }
        socket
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
    let mut input = stdin()?;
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
/// The port a services file gives NAME for PROTO.
fn lookup_service(services: &[u8], name: &[u8], proto: &[u8]) -> Option<u16> {
    services.split(|b| *b == 10).find_map(|line| {
        let mut f = bu_inet::fields(line);
        let (n, value) = (f.next()?, f.next()?);
        if n != name && !f.any(|alias| alias == name) {
            return None;
        }
        let (port, kind) = value.split_at(value.iter().position(|b| *b == b'/')?);
        (&kind[1..] == proto).then(|| std::str::from_utf8(port).ok()?.parse().ok())?
    })
}
/// The name a services file gives PORT for PROTO, or `*`.
fn service_name(services: &[u8], port: u16, proto: &[u8]) -> Vec<u8> {
    let wanted = [port.to_string().as_bytes(), b"/", proto].concat();
    services
        .split(|b| *b == 10)
        .find_map(|line| {
            let mut f = bu_inet::fields(line);
            let name = f.next()?;
            (f.next()? == wanted.as_slice()).then(|| name.to_vec())
        })
        .unwrap_or_else(|| b"*".to_vec())
}
/// A port number in decimal, in the reference's words when it is not one.
fn port_number(text: &[u8]) -> io::Result<u16> {
    let complaint = |what: &[u8]| {
        io::Error::other(Unresolved {
            text: [what, text].concat(),
        })
    };
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return Err(complaint(b"port number invalid: "));
    }
    match std::str::from_utf8(text)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        Some(0) => Err(complaint(b"port number too small: ")),
        Some(n) if n <= 65535 => Ok(n as u16),
        _ => Err(complaint(b"port number too large: ")),
    }
}
/// Each PORT operand: a number, a service name, or an inclusive range in
/// either order. All are checked before the first connection.
fn ports(operands: &[OsString], services: &[u8]) -> io::Result<Vec<u16>> {
    let mut list = Vec::new();
    for operand in operands {
        let text = operand.as_encoded_bytes();
        if let Some(dash) = text.iter().position(|b| *b == b'-') {
            let (low, high) = (port_number(&text[..dash])?, port_number(&text[dash + 1..])?);
            list.extend(low.min(high)..=low.max(high));
        } else if text.iter().all(u8::is_ascii_digit) {
            list.push(port_number(text)?);
        } else {
            match lookup_service(services, text, b"tcp") {
                Some(port) => list.push(port),
                None => list.push(port_number(text)?),
            }
        }
    }
    Ok(list)
}
/// How a connection line names the peer: the address alone for a numeric
/// host, or the host as given with the address in parentheses.
fn peer_label(host: &[u8], ip: IpAddr) -> Vec<u8> {
    let ip = ip.to_string();
    if bu_inet::parse_ip(host).is_some() {
        ip.into_bytes()
    } else {
        [host, b" (", ip.as_bytes(), b")"].concat()
    }
}
fn report(line: &[u8]) {
    let _ = io::stderr().write_all(&[line, b"\n"].concat());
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
                b'N' => o.shutdown = true,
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
    let services = bu_inet::config("/etc/services").unwrap_or_default();
    if o.listen || o.udp {
        let (port, port_text) = if let Some(p) = o.port.filter(|_| o.listen) {
            (p, p.to_string().into_bytes())
        } else {
            let operand = operands.pop().ok_or_else(usage)?;
            let text = operand.as_encoded_bytes();
            // Only a single listening port may ask bind to choose a free port.
            let port = if o.listen && !text.is_empty() && text.iter().all(|&b| b == b'0') {
                0
            } else {
                match ports(std::slice::from_ref(&operand), &services)?[..] {
                    [port] => port,
                    _ => return Err(usage()),
                }
            };
            (port, operand.into_encoded_bytes())
        };
        let addresses = match operands.as_slice() {
            [] if o.listen => vec![SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port)],
            [host] => address(host.as_encoded_bytes(), &port_text, port, o.numeric)?,
            _ => return Err(usage()),
        };
        if o.udp {
            return datagrams(&addresses, &o);
        }
        return listen(&addresses, &o);
    }
    let [host, port_operands @ ..] = operands.as_slice() else {
        return Err(usage());
    };
    let list = ports(port_operands, &services)?;
    if list.is_empty() || !o.zero && port_operands.len() > 1 {
        return Err(usage());
    }
    let host = host.as_encoded_bytes();
    let mut accepted = false;
    for port in list {
        let addresses = address(host, port.to_string().as_bytes(), port, o.numeric)?;
        let mut connected = None;
        for addr in addresses {
            let attempt = match o.port {
                Some(p) => bu_sys::connect_bound(addr, p, o.timeout),
                None => bu_inet::connect(addr, o.timeout),
            };
            match attempt {
                Ok(socket) => {
                    connected = Some((socket, addr));
                    break;
                }
                Err(e) if o.verbose => report(
                    &[
                        b"nc: connect to ",
                        &peer_label(host, addr.ip())[..],
                        format!(" port {port} (tcp) failed: {}", bu_inet::reason(&e)).as_bytes(),
                    ]
                    .concat(),
                ),
                Err(_) => {}
            }
        }
        let Some((socket, addr)) = connected else {
            continue;
        };
        if o.zero || o.verbose {
            report(
                &[
                    b"Connection to ",
                    &peer_label(host, addr.ip())[..],
                    format!(" {port} port [tcp/").as_bytes(),
                    &service_name(&services, port, b"tcp"),
                    b"] succeeded!",
                ]
                .concat(),
            );
        }
        if !o.zero {
            return relay(socket, &o, stdin()?, io::stdout().lock());
        }
        accepted = true;
    }
    if accepted {
        Ok(())
    } else {
        Err(io::Error::other(Reported))
    }
}
fn announce(local: SocketAddr) {
    eprintln!("Listening on {} {}", local.ip(), local.port())
}
fn listen(addresses: &[SocketAddr], o: &Options) -> io::Result<()> {
    let listener = TcpListener::bind(addresses)?;
    if o.verbose {
        announce(listener.local_addr()?);
    }
    loop {
        let (s, _) = listener.accept()?;
        let result = relay(s, o, stdin()?, io::stdout().lock());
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
/// A failure already described on stderr, or one the reference leaves
/// silent: no port accepted a connection, and -v was not given.
#[derive(Debug)]
struct Reported;
impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no connection")
    }
}
impl std::error::Error for Reported {}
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
            if e.get_ref().is_some_and(|d| d.is::<Reported>()) {
                return ExitCode::FAILURE;
            }
            eprintln!("nc: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{combination, peer_label, ports, relay, service_name, Options, HELP};
    use std::{
        ffi::OsString,
        io::{Read, Write},
        net::{IpAddr, Ipv4Addr, TcpListener, TcpStream},
    };

    // -N closes the sending side at the end of the input, so a server that
    // answers after reading everything gets to answer (#4350).
    #[test]
    fn half_close_lets_the_server_answer() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            s.read_to_end(&mut got).unwrap();
            s.write_all(b"received\n").unwrap();
            got
        });
        let socket = TcpStream::connect(addr).unwrap();
        let dir = std::env::temp_dir().join(format!("nc-half-close-{}", std::process::id()));
        std::fs::write(&dir, b"hello\n").unwrap();
        let input = std::fs::File::open(&dir).unwrap();
        let mut out = Vec::new();
        let opt = Options {
            shutdown: true,
            ..Options::default()
        };
        relay(socket, &opt, input, &mut out).unwrap();
        std::fs::remove_file(&dir).unwrap();
        assert_eq!(out, b"received\n");
        assert_eq!(server.join().unwrap(), b"hello\n");
    }

    // Every port operand is checked before any connection, in the
    // reference's words (#4351).
    #[test]
    fn port_operands_are_checked_first() {
        let words = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        let services = b"http\t80/tcp\twww\n";
        assert_eq!(
            ports(&words(&["18080", "1", "2-4", "6-5"]), services).unwrap(),
            [18080, 1, 2, 3, 4, 5, 6]
        );
        assert_eq!(ports(&words(&["http"]), services).unwrap(), [80]);
        for (operand, text) in [
            ("0", "port number too small: 0"),
            ("70000", "port number too large: 70000"),
            ("1-70000", "port number too large: 70000"),
            ("18080-", "port number invalid: "),
            ("abc", "port number invalid: abc"),
        ] {
            let e = ports(&words(&["18080", operand]), services).unwrap_err();
            assert_eq!(e.to_string(), text, "{operand}");
        }
    }

    #[test]
    fn success_lines_name_the_host_and_service() {
        let services = b"# comment\nssh\t\t22/tcp\nhttp 80/udp\nhttp\t80/tcp www\n";
        assert_eq!(service_name(services, 80, b"tcp"), b"http");
        assert_eq!(service_name(services, 22, b"tcp"), b"ssh");
        assert_eq!(service_name(services, 18080, b"tcp"), b"*");
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        assert_eq!(peer_label(b"127.0.0.1", ip), b"127.0.0.1");
        assert_eq!(
            peer_label(b"local\xffhost", ip),
            b"local\xffhost (127.0.0.1)"
        );
    }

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
