//! DNS wire format (RFC 1035 §§3–4, RFC 3596, and RFC 6891).
#![forbid(unsafe_code)]
use std::{
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr},
    time::Duration,
};
type Result<T> = io::Result<T>;
fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid DNS message")
}
pub const TYPES: &[(u16, &str)] = &[
    (1, "A"),
    (2, "NS"),
    (5, "CNAME"),
    (6, "SOA"),
    (12, "PTR"),
    (15, "MX"),
    (16, "TXT"),
    (28, "AAAA"),
    (33, "SRV"),
    (41, "OPT"),
    (255, "ANY"),
];
pub fn typename(n: u16) -> String {
    TYPES
        .iter()
        .find(|t| t.0 == n)
        .map_or_else(|| format!("TYPE{n}"), |t| t.1.into())
}
pub fn kind(b: &[u8]) -> Option<u16> {
    TYPES
        .iter()
        .find(|t| b.eq_ignore_ascii_case(t.1.as_bytes()))
        .map(|t| t.0)
}
pub fn reverse(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(a) => {
            let [a, b, c, d] = a.octets();
            format!("{d}.{c}.{b}.{a}.in-addr.arpa.")
        }
        IpAddr::V6(a) => format!("{:032x}", a.to_bits())
            .chars()
            .rev()
            .flat_map(|c| [c, '.'])
            .chain("ip6.arpa.".chars())
            .collect(),
    }
    .into_bytes()
}
fn bare(n: &[u8]) -> &[u8] {
    n.strip_suffix(b".").unwrap_or(n)
}
pub fn query(id: u16, name: &[u8], ty: u16, rd: bool, edns: bool) -> Result<Vec<u8>> {
    let mut q = id.to_be_bytes().to_vec();
    q.extend([rd as u8, 0, 0, 1, 0, 0, 0, 0, 0, edns as u8]);
    if name != b"." {
        for label in bare(name).split(|b| *b == b'.') {
            if !(1..=63).contains(&label.len()) || q.len() + label.len() + 2 > 267 {
                return Err(malformed());
            }
            q.push(label.len() as u8);
            q.extend(label);
        }
    }
    q.push(0);
    q.extend(ty.to_be_bytes());
    q.extend([0, 1]);
    if edns {
        q.extend([0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0])
    }
    Ok(q)
}
struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let v = self.b.get(self.pos..self.pos + n).ok_or_else(malformed)?;
        self.pos += n;
        Ok(v)
    }
    fn word(&mut self) -> Result<u16> {
        let v = self.take(2)?;
        Ok(u16::from_be_bytes([v[0], v[1]]))
    }
    fn long(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn name(&mut self) -> Result<Vec<u8>> {
        let mut r = Reader {
            b: self.b,
            pos: self.pos,
        };
        let mut out = Vec::new();
        let mut jumped = false;
        let mut expanded = 0;
        // A pointer must go backwards. Bound total work even for pointer chains.
        for _ in 0..256 {
            let start = r.pos;
            let n = r.take(1)?[0];
            if n == 0 {
                if !jumped {
                    self.pos = r.pos
                }
                if out.is_empty() {
                    out.push(b'.')
                }
                return Ok(out);
            }
            if n >= 192 {
                let to = usize::from(n & 63) * 256 + usize::from(r.take(1)?[0]);
                if to < 12 || to >= start {
                    return Err(malformed());
                }
                if !jumped {
                    self.pos = r.pos;
                    jumped = true
                }
                r.pos = to;
            } else {
                expanded += n as usize + 1;
                if n > 63 || expanded > 254 {
                    return Err(malformed());
                }
                let label = r.take(n as usize)?;
                for &b in label {
                    if matches!(b, b'.' | b'\\') {
                        out.push(b'\\');
                    }
                    if b.is_ascii_graphic() {
                        out.push(b)
                    } else {
                        write!(out, "\\{b:03}")?
                    }
                }
                out.push(b'.')
            }
        }
        Err(malformed())
    }
    fn record(&mut self, section: u8) -> Result<Record> {
        let name = self.name()?;
        let ty = self.word()?;
        let class = self.word()?;
        let ttl = self.long()?;
        let len = self.word()? as usize;
        let end = self.pos + len;
        if end > self.b.len() || class != 1 && ty != 41 {
            return Err(malformed());
        }
        let mut data = Vec::new();
        match ty {
            1 | 28 => {
                let bytes = self.take(if ty == 1 { 4 } else { 16 })?;
                let ip = bu_inet::socket_from_octets(bytes, [0; 2]).unwrap().ip();
                data = bu_inet::presentation(ip).into_bytes()
            }
            2 | 5 | 12 => data = self.name()?,
            15 | 33 => {
                for _ in 0..if ty == 15 { 1 } else { 3 } {
                    write!(data, "{} ", self.word()?)?
                }
                data.extend(self.name()?)
            }
            6 => {
                data = self.name()?;
                data.push(b' ');
                data.extend(self.name()?);
                for _ in 0..5 {
                    write!(data, " {}", self.long()?)?
                }
            }
            16 => {
                while self.pos < end {
                    let n = self.take(1)?[0];
                    if !data.is_empty() {
                        data.push(b' ')
                    }
                    data.push(b'"');
                    for &b in self.take(n as usize)? {
                        if matches!(b, b'"' | b'\\') {
                            data.push(b'\\')
                        }
                        if b.is_ascii_graphic() || b == b' ' {
                            data.push(b)
                        } else {
                            write!(data, "\\{b:03}")?
                        }
                    }
                    data.push(b'"')
                }
            }
            _ => {
                write!(data, "\\# {len} ")?;
                for b in self.take(len)? {
                    write!(data, "{b:02X}")?
                }
            }
        }
        if self.pos != end {
            return Err(malformed());
        }
        Ok(Record {
            name,
            ty,
            ttl,
            data,
            section,
        })
    }
}
#[derive(Debug)]
pub struct Record {
    pub name: Vec<u8>,
    pub ty: u16,
    pub ttl: u32,
    pub data: Vec<u8>,
    pub section: u8,
}
#[derive(Debug)]
pub struct Message {
    pub id: u16,
    pub counts: [u16; 3],
    pub elapsed: Duration,
    pub flags: u16,
    pub records: Vec<Record>,
    pub size: usize,
}
pub fn decode(b: &[u8], id: u16, name: &[u8], ty: u16) -> Result<Message> {
    let mut r = Reader { b, pos: 0 };
    if r.word()? != id {
        return Err(malformed());
    }
    let flags = r.word()?;
    if flags & 0xf800 != 0x8000 || r.word()? != 1 {
        return Err(malformed());
    }
    let counts = [r.word()?, r.word()?, r.word()?];
    if !bare(&r.name()?).eq_ignore_ascii_case(bare(name)) || r.word()? != ty || r.word()? != 1 {
        return Err(malformed());
    }
    let mut records = Vec::new();
    for (section, n) in counts.into_iter().enumerate() {
        for _ in 0..n {
            records.push(r.record(section as u8)?)
        }
    }
    Ok(Message {
        id,
        counts,
        elapsed: Duration::ZERO,
        flags,
        records,
        size: b.len(),
    })
}
pub struct Client {
    pub server: SocketAddr,
    pub timeout: Duration,
    pub tcp: bool,
    pub edns: bool,
}
impl Client {
    pub fn ask_servers(
        &mut self,
        servers: &[SocketAddr],
        name: &[u8],
        ty: u16,
        rd: bool,
    ) -> Result<Message> {
        let mut last = io::Error::other("no delegation");
        for _ in 0..3 {
            for &server in servers {
                self.server = server;
                let start = std::time::Instant::now();
                match self.ask(name, ty, rd) {
                    Ok(mut m) => {
                        m.elapsed = start.elapsed();
                        return Ok(m);
                    }
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(e),
                    Err(e) => last = e,
                }
            }
        }
        if servers.is_empty() {
            return Err(last);
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, last))
    }
    pub fn ask(&self, name: &[u8], ty: u16, rd: bool) -> Result<Message> {
        use std::hash::{BuildHasher, RandomState};
        let id = RandomState::new().hash_one((name, ty)) as u16;
        let q = query(id, name, ty, rd, self.edns)?;
        let timeout = Some(self.timeout);
        if !self.tcp {
            let sock = bu_inet::udp(self.server, timeout)?;
            sock.connect(self.server)?;
            sock.send(&q)?;
            let mut buf = vec![0; 65535];
            let n = sock.recv(&mut buf)?;
            if n < 12 || buf[..2] != q[..2] || buf[2] & 0x80 == 0 {
                return Err(malformed());
            }
            if buf[2] & 2 == 0 {
                return decode(&buf[..n], id, name, ty);
            }
        }
        let mut s = bu_inet::connect(self.server, timeout)?;
        s.write_all(&(q.len() as u16).to_be_bytes())?;
        s.write_all(&q)?;
        let mut len = [0; 2];
        s.read_exact(&mut len)?;
        let mut buf = vec![0; u16::from_be_bytes(len) as usize];
        s.read_exact(&mut buf)?;
        decode(&buf, id, name, ty)
    }
}
/// The name of an address: /etc/hosts's, or the one its PTR record gives. Each
/// name server gets one question. A name that is not printable is none.
pub fn name_of(ip: IpAddr, timeout: Duration) -> Option<Vec<u8>> {
    let name = bu_inet::hosts_name(ip).or_else(|| {
        let question = reverse(ip);
        let answer = Resolver::load(53).servers.into_iter().find_map(|server| {
            Client { server, timeout, tcp: false, edns: false }.ask(&question, 12, true).ok()
        })?;
        let record = answer.records.into_iter().find(|record| record.section == 0 && record.ty == 12)?;
        Some(bare(&record.data).to_vec())
    })?;
    (!name.is_empty() && name.iter().all(u8::is_ascii_graphic)).then_some(name)
}
#[derive(Default)]
pub struct Resolver {
    pub servers: Vec<SocketAddr>,
    pub search: Vec<Vec<u8>>,
}
impl Resolver {
    pub fn load(port: u16) -> Self {
        let mut r = Self::default();
        for path in ["/etc/resolv.conf", "/proc/net/pnp"] {
            if let Ok(data) = bu_inet::config(path) {
                for line in data.split(|b| *b == 10) {
                    let mut f = bu_inet::fields(line);
                    match f.next() {
                        Some(b"nameserver") if r.servers.len() < 3 => {
                            if let Some(ip) = f.next().and_then(bu_inet::parse_ip) {
                                r.servers.push(SocketAddr::new(ip, port));
                            }
                        }
                        Some(b"search" | b"domain") => {
                            r.search = f.take(6).map(Vec::from).collect()
                        }
                        _ => {}
                    }
                }
            }
            if !r.servers.is_empty() {
                break;
            }
        }
        r
    }
}

pub mod cli;
