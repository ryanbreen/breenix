//! Sockets, from sock_diag(7) or from the proc_pid_net(5) tables of a kernel
//! without it. The attribute numbers that sock_diag(7) does not list were
//! observed in a running kernel's answers.
use bu_netcfg::kernel::{word, Attrs, Netlink, Request, DUMP};
use bu_netcfg::{fields, hex, invalid, num, Net, Result};
use std::io::Read;
use std::net::IpAddr;

/// The kinds of socket, in the order they are listed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Netlink = 1,
    PacketRaw = 2,
    PacketDatagram = 4,
    UnixStream = 8,
    UnixDatagram = 16,
    UnixPacket = 32,
    Raw = 64,
    Udp = 128,
    Tcp = 256,
}
pub const PACKET: u16 = 2 | 4;
pub const UNIX: u16 = 8 | 16 | 32;
pub const INET: u16 = 64 | 128 | 256;
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Netlink => "nl",
            Kind::PacketRaw => "p_raw",
            Kind::PacketDatagram => "p_dgr",
            Kind::UnixStream => "u_str",
            Kind::UnixDatagram => "u_dgr",
            Kind::UnixPacket => "u_seq",
            Kind::Raw => "raw",
            Kind::Udp => "udp",
            Kind::Tcp => "tcp",
        }
    }
    fn unix(kind: u32) -> Option<Self> {
        match kind {
            1 => Some(Kind::UnixStream),
            2 => Some(Kind::UnixDatagram),
            5 => Some(Kind::UnixPacket),
            _ => None,
        }
    }
}

/// One end of a socket.
#[derive(Clone, Debug)]
pub enum End {
    Inet(IpAddr, u16),
    /// A path or an abstract name, which starts with a zero byte, and the
    /// inode of the socket.
    Unix(Vec<u8>, u32),
    /// An Ethernet protocol, and the interface it is bound to.
    Packet(u32, u32),
    /// A netlink(7) protocol and port.
    Netlink(u32, u32),
    None,
}

/// What the kernel says about one socket.
pub struct Socket {
    pub kind: Kind,
    pub state: u8,
    pub local: End,
    pub peer: End,
    pub received: u32,
    pub sent: u32,
    /// The timer's kind, the milliseconds left, and the retransmissions.
    pub timer: (u8, u32, u32),
    pub user: u32,
    pub inode: u32,
    pub cookie: Option<u64>,
    pub interface: u32,
    pub shutdown: Option<u8>,
    pub memory: Option<Vec<u8>>,
    pub info: Option<Vec<u8>>,
    pub control: Option<Vec<u8>>,
    pub tos: Option<u8>,
    pub class: Option<u8>,
    pub class_id: Option<u32>,
    pub mark: u32,
    pub only6: Option<u8>,
    pub cgroup: Option<u64>,
    pub options: Option<Vec<u8>>,
    /// The inode and device of a Unix socket's path.
    pub file: Option<(u32, u32)>,
    /// The sockets waiting to be accepted.
    pub waiting: Option<Vec<u32>>,
}
impl Socket {
    fn new(kind: Kind, state: u8, local: End, peer: End) -> Self {
        Self {
            kind,
            state,
            local,
            peer,
            received: 0,
            sent: 0,
            timer: (0, 0, 0),
            user: 0,
            inode: 0,
            cookie: None,
            interface: 0,
            shutdown: None,
            memory: None,
            info: None,
            control: None,
            tos: None,
            class: None,
            class_id: None,
            mark: 0,
            only6: None,
            cgroup: None,
            options: None,
            file: None,
            waiting: None,
        }
    }
}

/// Which sockets to read: their kinds, their states, and one IP version.
pub struct Wanted {
    pub kinds: u16,
    pub states: u16,
    pub version: Option<u8>,
    /// The inet_diag extensions to ask for, as bits.
    pub more: u8,
}

const BY_FAMILY: u16 = 20;
/// Every socket of the kinds and states asked for, a kind after a kind.
pub fn sockets(net: &mut Net, wanted: &Wanted) -> Result<Vec<Socket>> {
    let mut list = vec![];
    if wanted.kinds & Kind::Netlink as u16 != 0 {
        list.extend(netlink(net)?)
    }
    if wanted.kinds & PACKET != 0 {
        list.extend(packet(net)?)
    }
    if wanted.kinds & UNIX != 0 {
        let found = if net.netlink() {
            unix(net, wanted).ok()
        } else {
            None
        };
        list.extend(match found {
            Some(l) => l,
            None => unix_table(net)?,
        })
    }
    for (kind, protocol, table) in [
        (Kind::Raw, 255, "raw"),
        (Kind::Udp, 17, "udp"),
        (Kind::Tcp, 6, "tcp"),
    ] {
        for (version, family, suffix) in [(4, 2, ""), (6, 10, "6")] {
            if wanted.kinds & kind as u16 == 0 || wanted.version.is_some_and(|v| v != version) {
                continue;
            }
            let found = if net.netlink() && kind != Kind::Raw {
                inet(net, wanted, kind, family, protocol).ok()
            } else {
                None
            };
            list.extend(match found {
                Some(l) => l,
                None => inet_table(net, kind, &format!("{table}{suffix}"), version == 6)?,
            })
        }
    }
    list.retain(|s| wanted.kinds & s.kind as u16 != 0 && wanted.states & (1 << s.state) != 0);
    Ok(list)
}

/// inet_diag_req_v2 of sock_diag(7).
fn inet(
    net: &mut Net,
    wanted: &Wanted,
    kind: Kind,
    family: u8,
    protocol: u8,
) -> Result<Vec<Socket>> {
    let mut header = vec![family, protocol, wanted.more, 0];
    header.extend(u32::from(wanted.states).to_ne_bytes());
    header.extend([0; 48]);
    let answer = net.ask(Netlink::SockDiag, Request::new(BY_FAMILY, DUMP, &header))?;
    let mut list = vec![];
    for m in answer.check()? {
        let b = &m.body;
        if b.len() < 72 {
            return Err(invalid());
        }
        let port = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
        let ip = |i: usize| -> IpAddr {
            match family {
                2 => IpAddr::from([b[i], b[i + 1], b[i + 2], b[i + 3]]),
                _ => {
                    let mut a = [0u8; 16];
                    a.copy_from_slice(&b[i..i + 16]);
                    a.into()
                }
            }
        };
        let n = |i: usize| word(b, i).ok_or_else(invalid);
        let a = Attrs::parse(&b[72..])?;
        let own = |kind: u16| a.get(kind).map(Into::into);
        list.push(Socket {
            received: n(56)?,
            sent: n(60)?,
            timer: (b[2], n(52)?, b[3].into()),
            user: n(64)?,
            inode: n(68)?,
            cookie: Some(u64::from(n(44)?) | u64::from(n(48)?) << 32),
            interface: n(40)?,
            shutdown: a.u8(8),
            memory: own(7),
            info: own(2),
            control: a.text(4).map(Into::into),
            tos: a.u8(5),
            class: a.u8(6),
            class_id: a.u32(17),
            mark: a.u32(15).unwrap_or(0),
            only6: a.u8(11),
            cgroup: a
                .get(21)
                .and_then(|v| Some(u64::from_ne_bytes(v.try_into().ok()?))),
            options: own(22),
            ..Socket::new(
                kind,
                b[1].min(15),
                End::Inet(ip(8), port(4)),
                End::Inet(ip(24), port(6)),
            )
        })
    }
    Ok(list)
}
/// unix_diag_req of sock_diag(7).
fn unix(net: &mut Net, wanted: &Wanted) -> Result<Vec<Socket>> {
    const EVERYTHING: u32 = 0x7f;
    let mut header = vec![1, 0, 0, 0];
    for n in [u32::from(wanted.states), 0, EVERYTHING, u32::MAX, u32::MAX] {
        header.extend(n.to_ne_bytes())
    }
    let answer = net.ask(Netlink::SockDiag, Request::new(BY_FAMILY, DUMP, &header))?;
    let mut list = vec![];
    for m in answer.check()? {
        let b = &m.body;
        if b.len() < 16 {
            return Err(invalid());
        }
        let Some(kind) = Kind::unix(b[1].into()) else {
            continue;
        };
        let inode = word(b, 4).ok_or_else(invalid)?;
        let a = Attrs::parse(&b[16..])?;
        let pair = |kind: u16| a.get(kind).and_then(|v| Some((word(v, 0)?, word(v, 4)?)));
        let (received, sent) = pair(4).unwrap_or((0, 0));
        let mut name = a.get(0).unwrap_or_default().to_vec();
        if name.first() != Some(&0) && name.last() == Some(&0) {
            name.pop();
        }
        let peer = End::Unix(vec![], a.u32(2).unwrap_or(0));
        list.push(Socket {
            received,
            sent,
            inode,
            shutdown: a.u8(6),
            memory: a.get(5).map(Into::into),
            file: pair(1),
            waiting: a
                .get(3)
                .map(|v| (0..v.len() / 4).filter_map(|i| word(v, 4 * i)).collect()),
            ..Socket::new(kind, b[2].min(15), End::Unix(name, inode), peer)
        })
    }
    Ok(list)
}

/// A table under /proc/net. One that is missing has no sockets.
fn table(net: &Net, name: &str) -> Result<Vec<u8>> {
    const LIMIT: u64 = 64 << 20;
    let mut data = vec![];
    match std::fs::File::open(net.root.join("proc/net").join(name)) {
        Ok(f) => f.take(LIMIT + 1).read_to_end(&mut data)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        // The kernel may keep a table from an ordinary user.
        Err(e)
            if e.kind() == std::io::ErrorKind::PermissionDenied
                && !name.starts_with(['t', 'u']) =>
        {
            0
        }
        Err(e) => return Err(e),
    };
    if data.len() as u64 > LIMIT {
        return Err(std::io::Error::other("socket table exceeds 64 MiB"));
    }
    Ok(data)
}
fn rows(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    bu_netcfg::lines(data).skip(1)
}
fn end(text: &[u8]) -> Result<End> {
    let i = text.iter().position(|&b| b == b':');
    let i = i.filter(|i| [8, 32].contains(i)).ok_or_else(invalid)?;
    let port = u16::try_from(hex(&text[i + 1..])?).map_err(|_| invalid())?;
    let mut bytes = vec![];
    for word in text[..i].chunks(8) {
        bytes.extend(hex(word)?.to_ne_bytes())
    }
    let ip = if let Ok(a) = <[u8; 4]>::try_from(&bytes[..]) {
        a.into()
    } else {
        <[u8; 16]>::try_from(&bytes[..])
            .map_err(|_| invalid())?
            .into()
    };
    Ok(End::Inet(ip, port))
}
/// tcp, udp, or raw, whose rows share their first ten fields.
fn inet_table(net: &Net, kind: Kind, name: &str, optional: bool) -> Result<Vec<Socket>> {
    let data = table(net, name)?;
    if data.is_empty()
        && !optional
        && !net.root.join("proc/net").join(name).exists()
        && kind != Kind::Raw
    {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    let mut list = vec![];
    for row in rows(&data) {
        let f: Vec<_> = fields(row).collect();
        if f.len() < 10 {
            return Err(invalid());
        }
        let pair = |s: &[u8]| -> Result<(u32, u32)> {
            let i = s.iter().position(|&b| b == b':').ok_or_else(invalid)?;
            Ok((hex(&s[..i])?, hex(&s[i + 1..])?))
        };
        let (sent, received) = pair(f[4])?;
        // Hundredths of a second are left on the timer.
        let (timer, left) = pair(f[5])?;
        let state = hex(f[3])? as u8;
        list.push(Socket {
            received,
            sent,
            timer: (timer as u8, left.saturating_mul(10), hex(f[6])?),
            user: num(f[7])?,
            inode: num(f[9])?,
            ..Socket::new(kind, state.min(15), end(f[1])?, end(f[2])?)
        })
    }
    Ok(list)
}
/// How many sockets a table holds, in one state or outside TIME-WAIT.
pub fn count(net: &Net, kind: Kind, name: &str, state: Option<u8>) -> Result<u32> {
    let list = inet_table(net, kind, name, true)?;
    Ok(list
        .iter()
        .filter(|s| state.map_or(s.state != 6, |n| s.state == n))
        .count() as u32)
}
fn unix_table(net: &Net) -> Result<Vec<Socket>> {
    const LISTENING: u32 = 0x10000;
    let data = table(net, "unix")?;
    let mut list = vec![];
    for row in rows(&data) {
        let mut f = fields(row);
        let mut next = || f.next().ok_or_else(invalid);
        next()?;
        next()?;
        next()?;
        let flags = hex(next()?)?;
        let Some(kind) = Kind::unix(hex(next()?)?) else {
            continue;
        };
        let state = match hex(next()?)? {
            3 => 1,
            2 => 2,
            _ if flags & LISTENING != 0 => 10,
            _ => 7,
        };
        let inode = num(next()?)?;
        // A socket that no process has accepted has no inode yet.
        if inode == 0 {
            continue;
        }
        let mut name = f.next().unwrap_or_default().to_vec();
        if name.first() == Some(&b'@') {
            name[0] = 0
        }
        let mut s = Socket::new(kind, state, End::Unix(name, inode), End::Unix(vec![], 0));
        s.inode = inode;
        list.push(s)
    }
    Ok(list)
}
fn packet(net: &Net) -> Result<Vec<Socket>> {
    let data = table(net, "packet")?;
    let mut list = vec![];
    for row in rows(&data) {
        let f: Vec<_> = fields(row).collect();
        if f.len() < 9 {
            return Err(invalid());
        }
        let kind = if f[2] == b"3" {
            Kind::PacketRaw
        } else {
            Kind::PacketDatagram
        };
        let local = End::Packet(hex(f[3])?, num(f[4])?);
        list.push(Socket {
            received: num(f[6])?,
            user: num(f[7])?,
            inode: num(f[8])?,
            ..Socket::new(kind, 7, local, End::None)
        })
    }
    Ok(list)
}
fn netlink(net: &Net) -> Result<Vec<Socket>> {
    let data = table(net, "netlink")?;
    let mut list = vec![];
    for row in rows(&data) {
        let f: Vec<_> = fields(row).collect();
        if f.len() < 6 {
            return Err(invalid());
        }
        let local = End::Netlink(num(f[1])?, num(f[2])?);
        list.push(Socket {
            received: num(f[4])?,
            sent: num(f[5])?,
            inode: f.get(9).map_or(Ok(0), |i| num(i))?,
            ..Socket::new(Kind::Netlink, 7, local, End::None)
        })
    }
    Ok(list)
}

/// The names and indexes of the interfaces.
pub fn interfaces(net: &mut Net) -> Result<Vec<(u32, Vec<u8>)>> {
    const GET_LINK: u16 = 18;
    let mut list = vec![];
    if net.netlink() {
        for m in net
            .ask(Netlink::Route, Request::new(GET_LINK, DUMP, &[0; 16]))?
            .check()?
        {
            let index = word(&m.body, 4).ok_or_else(invalid)?;
            let attrs = Attrs::parse(m.body.get(16..).ok_or_else(invalid)?)?;
            list.push((index, attrs.text(3).unwrap_or_default().into()))
        }
    } else {
        for d in bu_netcfg::sorted_devices(&net.table("dev")?)? {
            // One that went away, or that the kernel says little about.
            if let Ok(link) = net.link(d.dev) {
                list.push((link.index, d.dev.into()))
            }
        }
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_addresses_are_words_in_host_order() {
        let Ok(End::Inet(ip, port)) = end(b"0100007F:0016") else {
            panic!()
        };
        assert_eq!((ip, port), ([127, 0, 0, 1].into(), 22));
        let Ok(End::Inet(ip, _)) = end(b"00000000000000000000000001000000:01BB") else {
            panic!()
        };
        assert_eq!(ip, std::net::Ipv6Addr::LOCALHOST);
        assert!(end(b"0100007F").is_err() && end(b"01:1").is_err());
    }
}
