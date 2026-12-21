//! One synchronous SMTP submission (RFC 5321 sections 3, 4.1, and 4.5).
#![forbid(unsafe_code)]
mod message;
use message::{addresses, invalid};
use std::{
    ffi::OsString,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    net::{Ipv4Addr, TcpStream},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    time::Duration,
};

const HELP: &str = "Usage: sendmail [-t] [-f ADDRESS] [-i | -oi] [RECIPIENT ...]
Submit standard input to SMTPHOST on SMTPPORT (default local relay, port 25).
  -t     include recipients from To, Cc, and Bcc fields
  -f     select the return address for the envelope
  -i, -oi  read through EOF, even across a single-dot line
Blind addresses are removed from the message. Body lines split at 998 bytes,
headers up to 64 KiB, and the envelope up to 1024 recipients.";

struct Relay(BufReader<TcpStream>);
impl Relay {
    fn reply(&mut self) -> io::Result<u16> {
        let mut first = None;
        for _ in 0..128 {
            let mut line = Vec::new();
            self.0.by_ref().take(513).read_until(10, &mut line)?;
            if line.len() < 5
                || line.len() > 512
                || !line.ends_with(b"\r\n")
                || !line[..3].iter().all(u8::is_ascii_digit)
            {
                break;
            }
            let code = std::str::from_utf8(&line[..3])
                .unwrap()
                .parse::<u16>()
                .unwrap();
            if *first.get_or_insert(code) != code {
                break;
            }
            if line.len() == 5 || line[3] == b' ' {
                return Ok(code);
            }
            if line[3] != b'-' {
                break;
            }
        }
        Err(io::Error::other("invalid SMTP reply"))
    }
    fn expect(&mut self, allowed: &[u16]) -> io::Result<()> {
        let code = self.reply()?;
        if allowed.contains(&code) {
            Ok(())
        } else {
            let kind = if (400..500).contains(&code) {
                io::ErrorKind::WouldBlock
            } else {
                io::ErrorKind::Other
            };
            Err(io::Error::new(kind, format!("relay returned {code}")))
        }
    }
    fn path(&mut self, verb: &[u8], address: &[u8]) -> io::Result<()> {
        let out = self.0.get_mut();
        out.write_all(&[verb, address, b">\r\n"].concat())
    }
}

fn data_line(out: &mut impl Write, line: &[u8]) -> io::Result<()> {
    if line.starts_with(b".") {
        out.write_all(b".")?
    }
    out.write_all(line)?;
    out.write_all(b"\r\n")
}

fn submit(
    input: &mut impl BufRead,
    message: message::Message,
    from: &[u8],
    ignore_dot: bool,
) -> io::Result<()> {
    let host =
        std::env::var_os("SMTPHOST").unwrap_or_else(|| Ipv4Addr::LOCALHOST.to_string().into());
    let port =
        std::env::var_os("SMTPPORT").map_or(Ok(25), |s| bu_inet::service(s.as_bytes(), b"tcp"))?;
    let stream = bu_inet::try_addresses(&bu_inet::endpoints(host.as_bytes(), port)?, |a| {
        bu_inet::connect(a, Some(Duration::from_secs(300)))
    })?;
    let identity = match stream.local_addr()?.ip() {
        std::net::IpAddr::V4(ip) => format!("[{ip}]"),
        std::net::IpAddr::V6(ip) => format!("[IPv6:{ip}]"),
    };
    let mut relay = Relay(BufReader::new(stream));
    relay.expect(&[220])?;
    write!(relay.0.get_mut(), "EHLO {identity}\r\n")?;
    match relay.reply()? {
        250 => {}
        500 | 502 | 504 => {
            write!(relay.0.get_mut(), "HELO {identity}\r\n")?;
            relay.expect(&[250])?;
        }
        code => return Err(io::Error::other(format!("relay returned {code}"))),
    }
    relay.path(b"MAIL FROM:<", from)?;
    relay.expect(&[250])?;
    for address in message.recipients {
        relay.path(b"RCPT TO:<", &address)?;
        relay.expect(&[250, 251, 252])?;
    }
    relay.0.get_mut().write_all(b"DATA\r\n")?;
    relay.expect(&[354])?;
    {
        let mut out = BufWriter::new(relay.0.get_mut());
        for header in message.headers {
            data_line(&mut out, &header)?;
        }
        data_line(&mut out, b"")?;
        if let Some(first) = message.first {
            for chunk in first.chunks(998) {
                data_line(&mut out, chunk)?;
            }
        }
        if !message.done {
            let mut continued = message.continued;
            while let Some(bytes) = message::line(input, ignore_dot, &mut continued, 998)? {
                data_line(&mut out, &bytes)?;
            }
        }
        out.write_all(b".\r\n")?;
        out.flush()?;
    }
    relay.expect(&[250])?;
    // Acceptance is final. A failed QUIT must not induce duplicate delivery.
    if relay.0.get_mut().write_all(b"QUIT\r\n").is_ok() {
        let _ = relay.expect(&[221]);
    }
    Ok(())
}

fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut extract = false;
    let mut ignore_dot = false;
    let mut options = true;
    let mut sender = None;
    let mut recipients = Vec::new();
    while let Some(word) = args.next() {
        let bytes = word.as_bytes();
        if options && bytes.starts_with(b"-") {
            match bytes {
                b"--version" => {
                    return writeln!(
                        io::stdout(),
                        "{}",
                        bu_diag::version_line("sendmail", env!("CARGO_PKG_VERSION"))
                    )
                }
                b"--help" => {
                    println!("{HELP}");
                    return Ok(());
                }
                b"--" => options = false,
                b"-oi" => ignore_dot = true,
                _ => {
                    for (i, flag) in bytes.iter().enumerate().skip(1) {
                        match flag {
                            b't' => extract = true,
                            b'i' => ignore_dot = true,
                            b'f' => {
                                sender = Some(if i + 1 == bytes.len() {
                                    args.next()
                                        .ok_or_else(|| {
                                            io::Error::new(
                                                io::ErrorKind::InvalidInput,
                                                "option requires an argument -- f",
                                            )
                                        })?
                                        .as_bytes()
                                        .to_vec()
                                } else {
                                    bytes[i + 1..].to_vec()
                                });
                                break;
                            }
                            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, HELP)),
                        }
                    }
                }
            }
        } else {
            addresses(bytes, &mut recipients)?;
        }
    }
    let sender = match sender {
        Some(address) => address,
        None => {
            let account = bu_sys::owner_name(bu_sys::user_ids().0).ok_or_else(invalid)?;
            let host = bu_sys::system_fields()?;
            let name = host[1].as_bytes();
            if account.is_empty() || name.is_empty() {
                return Err(invalid());
            }
            [account.as_bytes(), b"@", name].concat()
        }
    };
    let mut paths = Vec::new();
    addresses(&sender, &mut paths)?;
    if paths.len() != 1 && !sender.is_empty() && sender != b"<>" {
        return Err(invalid());
    }
    let mut input = io::stdin().lock();
    let message = message::parse(&mut input, recipients, extract, ignore_dot)?;
    submit(
        &mut input,
        message,
        &paths.pop().unwrap_or_default(),
        ignore_dot,
    )
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv.skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sendmail: {e}");
            ExitCode::from(match e.kind() {
                io::ErrorKind::InvalidInput => 64,
                io::ErrorKind::Other => 69,
                _ => 75,
            })
        }
    }
}
