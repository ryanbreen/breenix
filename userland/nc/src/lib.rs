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
checks that the TCP port accepts a connection. Addresses are never looked
up by name, so -n changes nothing.";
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
    port: Option<u16>,
    timeout: Option<Duration>,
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
                b'n' => {}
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
    if o.keep && !o.listen {
        return Err(io::Error::other("must use -l with -k"));
    }
    let port = if let Some(p) = o.port.filter(|_| o.listen) {
        p
    } else {
        let operand = operands.pop().ok_or_else(usage)?;
        bu_inet::service(
            operand.as_encoded_bytes(),
            if o.udp { b"udp" } else { b"tcp" },
        )?
    };
    let addresses = match operands.as_slice() {
        [] if o.listen => vec![SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port)],
        [host] => bu_inet::endpoints(host.as_encoded_bytes(), port)?,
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
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nc: {e}");
            ExitCode::FAILURE
        }
    }
}
