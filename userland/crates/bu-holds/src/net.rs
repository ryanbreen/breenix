//! proc_pid_net(5) and proc_pid_fd(5). The tables are system-wide.
//! A readable descriptor links a row to a process. The UID can be shared.
//! macOS has no such tables, and its descriptors carry their own addresses.
use super::{number, split, File};
use bu_proc::Proc;
use std::{collections::HashMap, fs, io, net::Ipv4Addr};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}
impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

pub type Endpoint = (Ipv4Addr, u16);
pub struct Inet {
    pub protocol: Protocol,
    pub local: Endpoint,
    pub peer: Option<Endpoint>,
    pub state: u8,
}
pub enum Socket {
    Inet(Inet),
    Unix {
        kind: u16,
        listening: bool,
        path: Vec<u8>,
    },
}

impl From<bu_proc::Internet> for Socket {
    fn from(s: bu_proc::Internet) -> Self {
        let endpoint = |addr: std::net::SocketAddrV4| (*addr.ip(), addr.port());
        Self::Inet(Inet {
            protocol: if s.tcp { Protocol::Tcp } else { Protocol::Udp },
            local: endpoint(s.local),
            peer: s.peer.map(endpoint),
            state: s.state,
        })
    }
}

#[derive(Default)]
pub struct Sockets(HashMap<u64, Socket>);

// K23 (kernel/src/net/socket_rows.rs and tools/bcapture/socket-tables.txt)
// prints IPv4 octets as a little-endian word and ports in host order.
fn endpoint(field: &[u8]) -> Option<Endpoint> {
    let (addr, port) = split(field, b':')?;
    if addr.len() != 8 || port.len() != 4 {
        return None;
    }
    let addr = u32::try_from(number(addr, 16)?).ok()?;
    Some((
        addr.to_le_bytes().into(),
        number(port, 16)?.try_into().ok()?,
    ))
}
fn inet(line: &[u8], protocol: Protocol) -> Option<(u64, Socket)> {
    let mut fields = line
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty());
    fields.next()?; // sl
    let local = endpoint(fields.next()?)?;
    let remote = endpoint(fields.next()?)?;
    let state = number(fields.next()?, 16)?.try_into().ok()?;
    // Skip queues, timer, retransmits, UID and timeout.
    let inode = number(fields.nth(5)?, 10)?;
    let peer = (!remote.0.is_unspecified() || remote.1 != 0).then_some(remote);
    Some((
        inode,
        Socket::Inet(Inet {
            protocol,
            local,
            peer,
            state,
        }),
    ))
}
fn unix(mut line: &[u8]) -> Option<(u64, Socket)> {
    // K23 inserts one separator after Inode. Preserve the remaining name
    // bytes after it, including spaces and the abstract namespace marker.
    let mut field = || {
        line = line.trim_ascii_start();
        let end = line
            .iter()
            .position(u8::is_ascii_whitespace)
            .unwrap_or(line.len());
        let word = &line[..end];
        line = line.get(end + 1..).unwrap_or_default();
        word
    };
    field(); // Num
    field(); // RefCount
    field(); // Protocol
    let flags = number(field(), 16)?;
    let kind = number(field(), 16)?.try_into().ok()?;
    field(); // St
    let inode = number(field(), 10)?;
    let path = line.to_vec();
    // K23 unix_row and the listener capture in tools/bcapture/socket-tables.txt.
    Some((
        inode,
        Socket::Unix {
            kind,
            listening: flags & 0x10000 != 0,
            path,
        },
    ))
}
impl Sockets {
    pub fn load_inet(&mut self, p: &Proc, proto: Protocol) -> io::Result<()> {
        if p.native() {
            return Ok(());
        }
        let data = p.read(format!("net/{}", proto.name()))?;
        self.0.extend(
            data.split(|&b| b == b'\n')
                .filter_map(|line| inet(line, proto)),
        );
        // Half-open and orphaned connections have no descriptor.
        self.0.remove(&0);
        Ok(())
    }
    pub fn load_unix(&mut self, p: &Proc) -> io::Result<()> {
        let data = p.read("net/unix")?;
        self.0.extend(data.split(|&b| b == b'\n').filter_map(unix));
        Ok(())
    }

    pub fn lookup<'a>(&'a self, file: &'a File) -> Option<&'a Socket> {
        if file.socket.is_some() {
            return file.socket.as_ref();
        }
        if !file.fd.as_bytes().first()?.is_ascii_digit() {
            return None;
        }
        let raw = file.path.as_os_str().as_encoded_bytes();
        let digits = raw.strip_prefix(b"socket:[")?.strip_suffix(b"]")?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let ino = number(digits, 10)?;
        // A reused fd may have changed between readlink and fdinfo.
        if ino == 0 || file.inode != Some(ino) {
            return None;
        }
        self.0.get(&ino)
    }
}

// hosts(5), services(5). Resolve aliases on input, emit the first name on
// output. Keeping the original bytes also handles non-UTF-8 local names.
#[derive(Default)]
pub struct Names {
    hosts: Vec<(Ipv4Addr, Vec<u8>)>,
    services: Vec<(Protocol, u16, Vec<u8>)>,
}
fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(|&b| b == b'#')
        .next()
        .unwrap_or_default()
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty())
}
fn ipv4(bytes: &[u8]) -> Option<Ipv4Addr> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}
impl Names {
    pub fn read(p: &Proc) -> Self {
        let etc = p.procfs().with_file_name("etc");
        let mut names = Self::default();
        for line in fs::read(etc.join("hosts"))
            .unwrap_or_default()
            .split(|&b| b == b'\n')
        {
            let mut fields = words(line);
            if let Some(addr) = fields.next().and_then(ipv4) {
                names.hosts.extend(fields.map(|name| (addr, name.to_vec())));
            }
        }
        for line in fs::read(etc.join("services"))
            .unwrap_or_default()
            .split(|&b| b == b'\n')
        {
            let mut fields = words(line);
            let Some(name) = fields.next() else { continue };
            let Some((port, proto)) = fields.next().and_then(|s| split(s, b'/')) else {
                continue;
            };
            let Some(port) = number(port, 10).and_then(|n| n.try_into().ok()) else {
                continue;
            };
            let protocol = match proto {
                b"tcp" => Protocol::Tcp,
                b"udp" => Protocol::Udp,
                _ => continue,
            };
            names.services.extend(
                std::iter::once(name)
                    .chain(fields)
                    .map(|s| (protocol, port, s.to_vec())),
            );
        }
        names
    }
    pub fn addresses(&self, name: &[u8]) -> Vec<Ipv4Addr> {
        if let Some(ip) = ipv4(name) {
            return vec![ip];
        }
        self.hosts
            .iter()
            .filter_map(|(ip, n)| n.eq_ignore_ascii_case(name).then_some(*ip))
            .collect()
    }
    pub fn host(&self, addr: Ipv4Addr) -> Option<&[u8]> {
        self.hosts
            .iter()
            .find(|(ip, _)| *ip == addr)
            .map(|(_, name)| name.as_slice())
    }
    pub fn port(&self, proto: Protocol, name: &[u8]) -> Option<u16> {
        if name.iter().all(u8::is_ascii_digit) {
            return number(name, 10)?.try_into().ok();
        }
        self.services
            .iter()
            .find(|(p, _, n)| *p == proto && n == name)
            .map(|(_, port, _)| *port)
    }
    pub fn service(&self, proto: Protocol, port: u16) -> Option<&[u8]> {
        self.services
            .iter()
            .find(|(p, n, _)| *p == proto && *n == port)
            .map(|(_, _, name)| name.as_slice())
    }
}
