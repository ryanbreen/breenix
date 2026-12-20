//! FTP control and data channels (RFC 959, 2428, and 3659).
#![forbid(unsafe_code)]
use std::{
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    net::{IpAddr, TcpListener, TcpStream},
    time::Duration,
};

#[test]
fn control_quotes_adjacent_iac_bytes() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(b"220 test\r\n").unwrap();
        let mut line = Vec::new();
        BufReader::new(&stream).read_until(b'\n', &mut line).unwrap();
        stream.write_all(b"257 x\xff\xff\xff\xff\r\n").unwrap();
        line
    });
    let mut ftp = Session::open(client, false, true).unwrap();
    let reply = ftp.command(b"MKD", Some(b"x\xff\xff")).unwrap();
    assert_eq!(server.join().unwrap(), b"MKD x\xff\xff\xff\xff\r\n");
    assert_eq!(reply, b"257 x\xff\xff");
}

const TIME: Duration = Duration::from_secs(60);

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid FTP reply")
}

/// RFC 959 section 4.2. Stream intermediate lines, retaining only the final
/// line. A multiline greeting cannot consume more than 64 KiB.
pub fn reply(mut input: impl BufRead, mut display: impl Write) -> io::Result<Vec<u8>> {
    let mut first = None;
    let mut line = Vec::new();
    let mut budget = 65536;
    loop {
        line.clear();
        budget -= input.by_ref().take(budget).read_until(b'\n', &mut line)? as u64;
        if line.pop() != Some(b'\n') {
            return Err(invalid());
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        // RFC 3659 §2.2. Count wire bytes above, then unquote IAC
        // before displaying or parsing a pathname.
        let mut quoted = false;
        line.retain(|&b| {
            quoted = b == 255 && !quoted;
            b != 255 || quoted
        });
        display.write_all(&line)?;
        display.write_all(b"\n")?;
        match first {
            None => {
                if line.len() < 3
                    || !line[..3].iter().all(u8::is_ascii_digit)
                    || !(b'1'..=b'5').contains(&line[0])
                {
                    return Err(invalid());
                }
                match line.get(3) {
                    None | Some(b' ') => return Ok(line),
                    Some(b'-') => first = Some([line[0], line[1], line[2], b' ']),
                    _ => return Err(invalid()),
                }
            }
            Some(prefix) if line.starts_with(&prefix) => return Ok(line),
            _ => {}
        }
    }
}

/// The control peer determines the destination, even for a 227 reply.
pub fn passive_port(line: &[u8]) -> io::Result<u16> {
    let port = if line.starts_with(b"229 ") {
        let start = line.iter().position(|b| *b == b'(').ok_or_else(invalid)? + 1;
        let end = line[start..]
            .iter()
            .position(|b| *b == b')')
            .ok_or_else(invalid)?;
        let data = &line[start..start + end];
        if data.len() < 5 || data[..3] != [data[0]; 3] || data.last() != data.first() {
            return Err(invalid());
        }
        let digits = &data[3..data.len() - 1];
        if !digits.iter().all(u8::is_ascii_digit) {
            return Err(invalid());
        }
        std::str::from_utf8(digits)
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(invalid)?
    } else if line.starts_with(b"227 ") {
        let text = &line[4..];
        let start = text
            .iter()
            .position(u8::is_ascii_digit)
            .ok_or_else(invalid)?;
        let data = text[start..]
            .split(|b| !b.is_ascii_digit() && *b != b',')
            .next()
            .unwrap();
        let mut fields = data.split(|b| *b == b',');
        let mut parts = [0; 6];
        for part in &mut parts {
            *part = fields
                .next()
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|s| s.parse::<u8>().ok())
                .ok_or_else(invalid)?;
        }
        if fields.next().is_some() {
            return Err(invalid());
        }
        u16::from_be_bytes([parts[4], parts[5]])
    } else {
        return Err(invalid());
    };
    if port == 0 {
        Err(invalid())
    } else {
        Ok(port)
    }
}

/// Translate between local LF and NVT ASCII, including an isolated CR.
pub fn ascii(input: impl Read, output: impl Write, sending: bool) -> io::Result<u64> {
    let mut bytes = 0;
    let mut out = BufWriter::new(output);
    let mut cr = false;
    for byte in BufReader::new(input).bytes() {
        let b = byte?;
        bytes += if sending && matches!(b, 10 | 13) {
            2
        } else {
            1
        };
        if sending {
            match b {
                b'\r' => out.write_all(b"\r\0")?,
                b'\n' => out.write_all(b"\r\n")?,
                _ => out.write_all(&[b])?,
            }
        } else {
            if cr {
                cr = false;
                if b != b'\n' {
                    out.write_all(b"\r")?;
                }
                if b == 0 {
                    continue;
                }
            }
            cr = b == b'\r';
            if !cr {
                out.write_all(&[b])?;
            }
        }
    }
    if cr {
        out.write_all(b"\r")?;
    }
    out.flush()?;
    Ok(bytes)
}

pub struct Session {
    control: BufReader<TcpStream>,
    pub verbose: bool,
    pub passive: bool,
    pub binary: bool,
}
impl Session {
    pub fn open(stream: TcpStream, verbose: bool, passive: bool) -> io::Result<Self> {
        stream.set_read_timeout(Some(TIME))?;
        stream.set_write_timeout(Some(TIME))?;
        let mut session = Self {
            control: BufReader::new(stream),
            verbose,
            passive,
            binary: false,
        };
        let mut line = session.receive()?;
        if line.starts_with(b"120") {
            line = session.receive()?;
        }
        if !line.starts_with(b"220") {
            return Err(invalid());
        }
        Ok(session)
    }
    fn receive(&mut self) -> io::Result<Vec<u8>> {
        if self.verbose {
            reply(&mut self.control, io::stdout().lock())
        } else {
            reply(&mut self.control, io::sink())
        }
    }
    pub fn command(&mut self, verb: &[u8], arg: Option<&[u8]>) -> io::Result<Vec<u8>> {
        let mut line = verb.to_vec();
        if let Some(value) = arg {
            line.push(b' ');
            line.extend(value);
        }
        if line.iter().any(|b| matches!(b, 0 | 10 | 13)) {
            return Err(io::Error::other("invalid FTP command"));
        }
        if line.contains(&255) {
            let mut wire = Vec::with_capacity(line.len() + 2);
            for b in line {
                wire.push(b);
                if b == 255 {
                    wire.push(b);
                }
            }
            line = wire;
        }
        line.extend(b"\r\n");
        self.control.get_mut().write_all(&line)?;
        self.receive()
    }
    pub fn expect(&mut self, verb: &[u8], arg: Option<&[u8]>, class: u8) -> io::Result<Vec<u8>> {
        let line = self.command(verb, arg)?;
        if line[0] != class {
            if !self.verbose {
                io::stdout().write_all(&line)?;
                println!();
            }
            return Err(io::Error::other("FTP command refused"));
        }
        Ok(line)
    }
    pub fn set_type(&mut self, binary: bool) -> io::Result<()> {
        self.expect(b"TYPE", Some(if binary { b"I" } else { b"A" }), b'2')?;
        self.binary = binary;
        Ok(())
    }
    fn listen(&mut self) -> io::Result<TcpListener> {
        let listener = TcpListener::bind((self.control.get_ref().local_addr()?.ip(), 0))?;
        let local = listener.local_addr()?;
        let port = local.port();
        match local.ip() {
            IpAddr::V4(ip) => {
                let value = format!(
                    "{},{},{}",
                    ip.to_string().replace('.', ","),
                    port >> 8,
                    port & 255
                );
                self.expect(b"PORT", Some(value.as_bytes()), b'2')?;
            }
            IpAddr::V6(ip) => {
                let value = format!("|2|{ip}|{port}|");
                self.expect(b"EPRT", Some(value.as_bytes()), b'2')?;
            }
        }
        Ok(listener)
    }
    pub fn transfer<T>(
        &mut self,
        verb: &[u8],
        arg: Option<&[u8]>,
        action: impl FnOnce(TcpStream) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut peer = self.control.get_ref().peer_addr()?;
        let data = if self.passive {
            let mut line = self.command(b"EPSV", None)?;
            if line[0] == b'5' && peer.is_ipv4() {
                line = self.expect(b"PASV", None, b'2')?;
            }
            peer.set_port(passive_port(&line)?);
            Ok(bu_inet::connect(peer, Some(TIME))?)
        } else {
            Err(self.listen()?)
        };
        self.expect(verb, arg, b'1')?;
        let result = (|| {
            let stream = match data {
                Ok(s) => s,
                Err(listener) => {
                    if !bu_inet::ready(&listener, false, Some(TIME))?.0 {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    let (s, source) = listener.accept()?;
                    if source.ip() != peer.ip() {
                        return Err(invalid());
                    }
                    s.set_read_timeout(Some(TIME))?;
                    s.set_write_timeout(Some(TIME))?;
                    s
                }
            };
            action(stream)
        })();
        // Drop the data socket before reading completion, including on local I/O error.
        let completion = self.receive();
        let value = result?;
        if completion?[0] != b'2' {
            return Err(io::Error::other("FTP transfer failed"));
        }
        Ok(value)
    }
}
