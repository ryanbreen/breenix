//! TFTP command mode and interactive transfers.
#![forbid(unsafe_code)]
use bu_tftp::Refused;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, IsTerminal, Read, Write},
    net::SocketAddr,
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const HELP: &str = "Usage: tftp [-m binary|ascii] [HOST [PORT]] [-c COMMAND ...]
Commands: connect HOST [PORT], get REMOTE [LOCAL], put LOCAL [REMOTE],
binary, ascii, mode MODE, status, and quit. Interactive lines are limited to 4096 bytes.";
fn usage() -> io::Error {
    io::Error::other(HELP)
}
fn mode(name: &[u8]) -> io::Result<bool> {
    match name {
        b"binary" | b"octet" | b"image" => Ok(true),
        b"ascii" | b"netascii" => Ok(false),
        _ => Err(usage()),
    }
}
#[derive(Default)]
struct Client {
    remote: Vec<SocketAddr>,
    binary: bool,
}
impl Client {
    fn connect(&mut self, args: &[&[u8]]) -> io::Result<()> {
        if !(1..=2).contains(&args.len()) {
            return Err(usage());
        }
        let port = args
            .get(1)
            .map_or(Ok(69), |b| bu_inet::service(b, b"udp"))?;
        self.remote = bu_inet::endpoints(args[0], port)?;
        Ok(())
    }
    fn execute(&mut self, args: &[&[u8]]) -> io::Result<bool> {
        match args {
            [] => {}
            [b"quit" | b"q"] => return Ok(false),
            [b"binary"] => self.binary = true,
            [b"ascii"] => self.binary = false,
            [b"mode", m] => self.binary = mode(m)?,
            [b"connect", rest @ ..] => self.connect(rest)?,
            [b"status"] => println!(
                "Peer: {:?}\nMode: {}",
                self.remote.first(),
                if self.binary { "octet" } else { "netascii" }
            ),
            [b"?" | b"help"] => println!("{HELP}"),
            [verb @ (b"get" | b"put"), src, rest @ ..] if rest.len() <= 1 => {
                let dest = rest
                    .first()
                    .copied()
                    .unwrap_or_else(|| src.rsplit(|b| *b == b'/').next().unwrap_or_default());
                if self.remote.is_empty() {
                    return Err(io::Error::other("not connected"));
                }
                // The local file is opened first, so a get the server
                // refuses still leaves it created and emptied, as the
                // reference does. Neither a refusal nor a local file error
                // changes the exit status.
                let (local, file) = if *verb == b"get" {
                    (dest, File::create(OsStr::from_bytes(dest)))
                } else {
                    (*src, File::open(OsStr::from_bytes(src)))
                };
                let file = match file {
                    Ok(file) => file,
                    Err(e) => {
                        let reason = bu_diag::file_error(&e);
                        let line = [b"tftp: ", local, b": ", reason.as_bytes(), b"\n"].concat();
                        io::stderr().write_all(&line)?;
                        return Ok(true);
                    }
                };
                let result = if *verb == b"get" {
                    bu_tftp::get(&self.remote, src, self.binary, file)
                } else {
                    bu_tftp::put(&self.remote, dest, self.binary, file)
                };
                if let Err(e) = result {
                    let Some(refused) = e.get_ref().and_then(|d| d.downcast_ref::<Refused>())
                    else {
                        return Err(e);
                    };
                    let code = refused.code.to_string();
                    let line = [b"Error code ", code.as_bytes(), b": ", &refused.message, b"\n"];
                    let mut out = io::stdout().lock();
                    out.write_all(&line.concat())?;
                    out.flush()?;
                }
            }
            _ => return Err(usage()),
        }
        Ok(true)
    }
}
fn run(args: &[OsString]) -> io::Result<()> {
    let mut client = Client::default();
    let mut peer = Vec::new();
    let mut a = args.iter().map(|s| s.as_encoded_bytes());
    while let Some(b) = a.next() {
        match b {
            b"--version" => {
                return writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("tftp", env!("CARGO_PKG_VERSION"))
                )
            }
            b"--help" => {
                println!("{HELP}");
                return Ok(());
            }
            b"-m" => {
                let name = a.next().ok_or_else(usage)?;
                client.binary = mode(name).map_err(|_| io::Error::other(BadMode(name.to_vec())))?
            }
            b"-c" => {
                if !peer.is_empty() {
                    client.connect(&peer)?
                }
                let cmd = a.collect::<Vec<_>>();
                if cmd.is_empty() {
                    return Err(usage());
                }
                client.execute(&cmd)?;
                return Ok(());
            }
            [b'-', ..] => return Err(usage()),
            _ => peer.push(b),
        }
    }
    if !peer.is_empty() {
        client.connect(&peer)?
    }
    let mut input = io::stdin().lock();
    loop {
        if input.is_terminal() {
            print!("tftp> ");
            io::stdout().flush()?
        }
        let mut buf = Vec::new();
        let n = input.by_ref().take(4097).read_until(10, &mut buf)?;
        if n == 0 {
            break;
        }
        if n > 4096 {
            return Err(io::Error::other("command too long"));
        }
        let fields = buf
            .split(u8::is_ascii_whitespace)
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>();
        match client.execute(&fields) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => eprintln!("tftp: {e}"),
        }
    }
    Ok(())
}
/// An unknown transfer mode named by -m: a usage error with status 64.
#[derive(Debug)]
struct BadMode(Vec<u8>);
impl std::fmt::Display for BadMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid mode: {}", self.0.escape_ascii())
    }
}
impl std::error::Error for BadMode {}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(BadMode(name)) = e.get_ref().and_then(|d| d.downcast_ref()) {
                // The mode's bytes reach stderr unchanged.
                let _ = io::stderr().write_all(&[b"tftp: invalid mode: ", &name[..], b"\n"].concat());
                return ExitCode::from(64);
            }
            eprintln!("tftp: {e}");
            ExitCode::FAILURE
        }
    }
}
