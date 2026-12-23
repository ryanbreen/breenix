//! The state and address filters of ss(8).
use crate::sock::{End, Kind, Socket, PACKET, UNIX};
use bu_netcfg::{glob, refuse, Net, Result};
use std::net::IpAddr;

/// The names of the states, by the number the kernel gives each.
pub const STATES: [&str; 13] = [
    "UNKNOWN",
    "ESTAB",
    "SYN-SENT",
    "SYN-RECV",
    "FIN-WAIT-1",
    "FIN-WAIT-2",
    "TIME-WAIT",
    "UNCONN",
    "CLOSE-WAIT",
    "LAST-ACK",
    "LISTEN",
    "CLOSING",
    "SYN-RECV",
];
pub const ALL: u16 = 0x1ffe;
pub const ESTABLISHED: u16 = 1 << 1;
pub const CLOSED: u16 = 1 << 7;
pub const LISTENING: u16 = 1 << 10;
const SYN_SENT: u16 = 1 << 2;
const SYN_RECEIVED: u16 = 1 << 3 | 1 << 12;
const TIME_WAIT: u16 = 1 << 6;
/// What a list shows when no option or filter names a state.
pub const OPEN: u16 = ALL & !(LISTENING | CLOSED | TIME_WAIT | SYN_RECEIVED);

/// The states of one word of a state filter.
pub fn states(name: &[u8]) -> Result<u16> {
    Ok(match name {
        b"established" => ESTABLISHED,
        b"syn-sent" => SYN_SENT,
        b"syn-recv" => SYN_RECEIVED,
        b"fin-wait-1" => 1 << 4,
        b"fin-wait-2" => 1 << 5,
        b"time-wait" => TIME_WAIT,
        b"closed" | b"unconnected" => CLOSED,
        b"close-wait" => 1 << 8,
        b"last-ack" => 1 << 9,
        b"listening" => LISTENING,
        b"closing" => 1 << 11,
        b"all" => ALL,
        b"connected" => ALL & !(LISTENING | CLOSED),
        b"synchronized" => ALL & !(LISTENING | CLOSED | SYN_SENT),
        b"bucket" => SYN_RECEIVED | TIME_WAIT,
        b"big" => ALL & !(SYN_RECEIVED | TIME_WAIT),
        _ => {
            // Earlier releases took the column labels; keep them.
            let same = |s: &&str| s.as_bytes().eq_ignore_ascii_case(name);
            match STATES[1..12].iter().position(same) {
                Some(i) => 1 << (i + 1),
                None => {
                    return Err(refuse(
                        [b"ss: wrong state name: ", name, b"\n"].concat(),
                        255,
                    ))
                }
            }
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Local,
    Peer,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Compare {
    Equal,
    Unequal,
    Less,
    More,
    AtMost,
    AtLeast,
}
impl Compare {
    fn read(word: &[u8]) -> Option<Self> {
        Some(match word {
            b"=" | b"==" | b"eq" => Compare::Equal,
            b"!=" | b"ne" | b"neq" => Compare::Unequal,
            b"<" | b"lt" => Compare::Less,
            b">" | b"gt" => Compare::More,
            b"<=" | b"le" | b"leq" => Compare::AtMost,
            b">=" | b"ge" | b"geq" => Compare::AtLeast,
            _ => return None,
        })
    }
    fn holds(self, a: u32, b: u32) -> bool {
        match self {
            Compare::Equal => a == b,
            Compare::Unequal => a != b,
            Compare::Less => a < b,
            Compare::More => a > b,
            Compare::AtMost => a <= b,
            Compare::AtLeast => a >= b,
        }
    }
}
/// An address pattern. None in a field admits every value.
#[derive(Debug)]
pub enum Host {
    /// Of either IP version, or of one.
    Inet {
        version: Option<u8>,
        prefix: Option<(IpAddr, u8)>,
        port: Option<u32>,
    },
    Unix(Vec<u8>),
    Packet {
        protocol: Option<u32>,
        interface: Option<u32>,
    },
    Netlink {
        protocol: Option<u32>,
        port: Option<u32>,
    },
}
#[derive(Debug)]
pub enum Filter {
    Every,
    Not(Box<Filter>),
    And(Box<Filter>, Box<Filter>),
    Or(Box<Filter>, Box<Filter>),
    Host(Side, Host),
    Port(Side, Compare, u32),
    Device(Compare, u32),
    Mark(Compare, u32, u32),
}
impl Filter {
    pub fn admits(&self, s: &Socket) -> bool {
        let end = |side: Side| {
            if side == Side::Local {
                &s.local
            } else {
                &s.peer
            }
        };
        match self {
            Filter::Every => true,
            Filter::Not(f) => !f.admits(s),
            Filter::And(a, b) => a.admits(s) && b.admits(s),
            Filter::Or(a, b) => a.admits(s) || b.admits(s),
            Filter::Host(side, host) => host.admits(end(*side)),
            Filter::Port(side, how, n) => {
                let port = match end(*side) {
                    End::Inet(_, p) => u32::from(*p),
                    End::Unix(_, n) | End::Packet(_, n) | End::Netlink(_, n) => *n,
                    End::None => 0,
                };
                how.holds(port, *n)
            }
            Filter::Device(how, n) => how.holds(s.interface, *n),
            Filter::Mark(how, n, mask) => how.holds(s.mark & mask, *n),
        }
    }
}
impl Host {
    fn admits(&self, end: &End) -> bool {
        match (self, end) {
            (
                Host::Inet {
                    version,
                    prefix,
                    port,
                },
                End::Inet(ip, p),
            ) => {
                version.is_none_or(|v| (v == 4) == ip.is_ipv4())
                    && port.is_none_or(|n| n == u32::from(*p))
                    && prefix.is_none_or(|q| within(&q, *ip, *version))
            }
            (Host::Unix(pattern), End::Unix(name, _)) => {
                let mut shown = name.clone();
                if shown.first() == Some(&0) {
                    shown[0] = b'@'
                }
                glob(pattern, &shown)
            }
            (
                Host::Packet {
                    protocol,
                    interface,
                },
                End::Packet(p, i),
            ) => protocol.is_none_or(|n| n == *p) && interface.is_none_or(|n| n == *i),
            (Host::Netlink { protocol, port }, End::Netlink(p, i)) => {
                protocol.is_none_or(|n| n == *p) && port.is_none_or(|n| n == *i)
            }
            // A bare `*` is an address of any family.
            (
                Host::Inet {
                    version: None,
                    prefix: None,
                    port: None,
                },
                _,
            ) => true,
            _ => false,
        }
    }
}
/// Whether an address is in a prefix. An IPv4 prefix also holds the IPv6
/// form of its addresses, unless one version was asked for.
fn within((prefix, len): &(IpAddr, u8), ip: IpAddr, version: Option<u8>) -> bool {
    let bits = |ip: IpAddr| match ip {
        IpAddr::V4(a) => (32u32, u128::from(u32::from(a))),
        IpAddr::V6(a) => (128, u128::from(a)),
    };
    let ip = match ip {
        IpAddr::V6(a) if prefix.is_ipv4() && version.is_none() => {
            a.to_ipv4_mapped().map_or(ip, IpAddr::V4)
        }
        _ => ip,
    };
    let ((size, a), (other, b)) = (bits(*prefix), bits(ip));
    size == other && (a ^ b).checked_shr(size - u32::from(*len)).unwrap_or(0) == 0
}
/// The words of a filter. Blanks set every one apart, operators and
/// parentheses too, which may be escaped as they are for a shell.
fn split(text: &[u8]) -> Vec<Vec<u8>> {
    let words = text.split(u8::is_ascii_whitespace);
    let words = words.filter(|w| !w.is_empty());
    words
        .map(|w| {
            if matches!(w, b"\\(" | b"\\)") {
                &w[1..]
            } else {
                w
            }
            .into()
        })
        .collect()
}

fn syntax() -> std::io::Error {
    refuse(
        format!(
            "ss: bison bellows (while parsing filter): \"syntax error!\" Sorry.\n{}\n",
            crate::HELP
        ),
        255,
    )
}
fn no_address(word: &[u8], family: &str) -> std::io::Error {
    let text = [
        b"Error: ",
        family.as_bytes(),
        b" prefix is expected rather than \"",
        word,
        b"\".\nCannot parse dst/src address.\n",
    ];
    refuse(text.concat(), 1)
}

pub struct Parser<'a> {
    pub net: &'a mut Net,
    pub kinds: u16,
    /// The IP version that an option chose.
    version: Option<u8>,
    pub interfaces: &'a [(u32, Vec<u8>)],
    words: std::iter::Peekable<std::vec::IntoIter<Vec<u8>>>,
    /// Whether the last test was of a port, so that a stray word is taken for
    /// another.
    ports: bool,
}
impl<'a> Parser<'a> {
    pub fn new(
        net: &'a mut Net,
        kinds: u16,
        version: Option<u8>,
        interfaces: &'a [(u32, Vec<u8>)],
        text: &[u8],
    ) -> Self {
        let words = split(text).into_iter().peekable();
        Self {
            net,
            kinds,
            version,
            interfaces,
            words,
            ports: false,
        }
    }
    /// Whether a filter names an interface, so that their names are needed.
    pub fn needs_interfaces(text: &[u8]) -> bool {
        split(text)
            .iter()
            .any(|w| w == b"dev" || w.starts_with(b"link:"))
    }
    pub fn parse(mut self) -> Result<Filter> {
        if self.words.peek().is_none() {
            return Ok(Filter::Every);
        }
        let f = self.list()?;
        match self.words.next() {
            None => Ok(f),
            Some(_) => Err(syntax()),
        }
    }
    fn take(&mut self, any: &[&[u8]]) -> bool {
        self.words.next_if(|w| any.contains(&&w[..])).is_some()
    }
    /// Tests joined from left to right: `and` binds no closer than `or`. Tests
    /// side by side must both hold, as with `and` between them.
    fn list(&mut self) -> Result<Filter> {
        let mut f = self.one()?;
        loop {
            if self.take(&[b"or", b"|", b"||"]) {
                f = Filter::Or(f.into(), self.one()?.into())
            } else if self.take(&[b"and", b"&", b"&&"])
                || self.words.peek().is_some_and(|w| w != b")")
            {
                f = Filter::And(f.into(), self.one()?.into())
            } else {
                return Ok(f);
            }
        }
    }
    fn one(&mut self) -> Result<Filter> {
        let word = self.words.next().ok_or_else(syntax)?;
        let side = if matches!(word[..], [b's', ..]) {
            Side::Local
        } else {
            Side::Peer
        };
        match &word[..] {
            b"not" | b"!" => Ok(Filter::Not(self.one()?.into())),
            b"(" => {
                let f = self.list()?;
                if self.take(&[b")"]) {
                    Ok(f)
                } else {
                    Err(syntax())
                }
            }
            b"src" | b"dst" => {
                if self.compare().is_some_and(|c| c != Compare::Equal) {
                    return Err(syntax());
                }
                let word = self.words.next().ok_or_else(syntax)?;
                self.ports = false;
                Ok(Filter::Host(side, self.host(&word)?))
            }
            b"sport" | b"dport" => {
                let how = self.compare().unwrap_or(Compare::Equal);
                let word = self.words.next().ok_or_else(syntax)?;
                self.ports = true;
                Ok(Filter::Port(side, how, self.port(&word)?))
            }
            b"dev" => {
                let how = self.equality()?;
                let word = self.words.next().ok_or_else(syntax)?;
                let index = self.interface(&word);
                let index = index.ok_or_else(|| refuse("Cannot parse device.\n", 1))?;
                Ok(Filter::Device(how, index))
            }
            b"fwmark" => {
                let how = self.equality()?;
                let word = self.words.next().ok_or_else(syntax)?;
                let mut parts = word.splitn(2, |&b| b == b'/').map(number);
                let bad = || refuse([b"Cannot parse mark ", &word[..], b".\n"].concat(), 1);
                let mark = parts.next().flatten().ok_or_else(bad)?;
                let mask = parts.next().map_or(Ok(u32::MAX), |m| m.ok_or_else(bad))?;
                Ok(Filter::Mark(how, mark, mask))
            }
            // A word that is no test must at least be a value.
            other => {
                if self.ports {
                    self.port(other)?;
                } else {
                    self.host(other)?;
                }
                Err(syntax())
            }
        }
    }
    fn compare(&mut self) -> Option<Compare> {
        let how = Compare::read(self.words.peek()?)?;
        self.words.next();
        Some(how)
    }
    fn equality(&mut self) -> Result<Compare> {
        match self.compare().unwrap_or(Compare::Equal) {
            how @ (Compare::Equal | Compare::Unequal) => Ok(how),
            _ => Err(syntax()),
        }
    }
    fn interface(&self, name: &[u8]) -> Option<u32> {
        self.interfaces.iter().find(|i| i.1 == name).map(|i| i.0)
    }
    /// A port number, or a services(5) name of a selected transport, with or
    /// without the leading colon.
    fn port(&mut self, word: &[u8]) -> Result<u32> {
        let name = word.strip_prefix(b":").unwrap_or(word);
        let protocols = [(Kind::Tcp, "tcp"), (Kind::Udp, "udp")];
        let selected = protocols.iter().filter(|p| self.kinds & p.0 as u16 != 0);
        let found = number(name).or_else(|| {
            selected
                .into_iter()
                .find_map(|p| crate::services(self.net).port(name, p.1))
        });
        found.ok_or_else(|| {
            let text = [
                b"Error: \"",
                name,
                b"\" does not look like a port.\nCannot parse dst/src address.\n",
            ];
            refuse(text.concat(), 1)
        })
    }
    fn host(&mut self, word: &[u8]) -> Result<Host> {
        let only = |kinds: u16| self.kinds & !kinds == 0 && self.kinds != 0;
        let (family, text) = [&b"unix:"[..], b"link:", b"netlink:", b"inet:", b"inet6:"]
            .iter()
            .find_map(|f| Some((&f[..f.len() - 1], word.strip_prefix(*f)?)))
            .unwrap_or(match word.first() {
                _ if only(UNIX) => (b"unix", word),
                _ if only(PACKET) => (b"link", word),
                _ if only(Kind::Netlink as u16) => (b"netlink", word),
                Some(b'/' | b'@') if self.kinds & UNIX != 0 => (b"unix", word),
                _ => (b"", word),
            });
        let any = |s: &[u8]| s.is_empty() || s == b"*";
        // NAME[:PORT], where a port follows the last colon.
        let split = |s: &[u8]| match s.iter().rposition(|&b| b == b':') {
            Some(i) => (s[..i].to_vec(), Some(s[i + 1..].to_vec())),
            None => (s.to_vec(), None),
        };
        match family {
            b"unix" => return Ok(Host::Unix(text.into())),
            b"link" => {
                let (name, port) = split(text);
                let bad = || no_address(&name, "a link");
                let known = |n: &[u8]| crate::ethernet_number(n).or_else(|| number(n));
                return Ok(Host::Packet {
                    protocol: if any(&name) {
                        None
                    } else {
                        Some(known(&name).ok_or_else(bad)?)
                    },
                    interface: match port.filter(|p| !any(p)) {
                        Some(p) => Some(self.interface(&p).ok_or_else(bad)?),
                        None => None,
                    },
                });
            }
            b"netlink" => {
                let (name, port) = split(text);
                let bad = || no_address(&name, "a netlink");
                let known = |n: &[u8]| crate::netlink_number(n).or_else(|| number(n));
                return Ok(Host::Netlink {
                    protocol: if any(&name) {
                        None
                    } else {
                        Some(known(&name).ok_or_else(bad)?)
                    },
                    port: match port.filter(|p| !any(p)) {
                        Some(p) if p == b"kernel" => Some(0),
                        Some(p) => Some(number(&p).ok_or_else(bad)?),
                        None => None,
                    },
                });
            }
            _ => (),
        }
        let (host, port) = match text.strip_prefix(b"[") {
            Some(rest) => match rest.iter().position(|&b| b == b']') {
                Some(i) => {
                    let port = &rest[i + 1..];
                    (
                        rest[..i].to_vec(),
                        Some(port.to_vec()).filter(|p| !p.is_empty()),
                    )
                }
                None => return Err(no_address(text, "an inet")),
            },
            None => split(text),
        };
        let version = match family {
            b"inet" => Some(4),
            b"inet6" => Some(6),
            _ => None,
        };
        let prefix = if any(&host) {
            None
        } else {
            Some(self.prefix(&host, version.or(self.version))?)
        };
        let port = match port.filter(|p| !any(p.strip_prefix(b":").unwrap_or(p))) {
            Some(p) => Some(self.port(&p)?),
            None => None,
        };
        Ok(Host::Inet {
            version,
            prefix,
            port,
        })
    }
    /// ADDRESS[/LENGTH], or the address of a host name: the first of the IP
    /// version asked for. Without one, an IPv4 address goes before any other.
    fn prefix(&self, host: &[u8], version: Option<u8>) -> Result<(IpAddr, u8)> {
        let bad = || no_address(host, "an inet");
        let mut parts = host.splitn(2, |&b| b == b'/');
        let text = parts.next().unwrap_or_default();
        let length = parts
            .next()
            .map(|n| number(n).ok_or_else(bad))
            .transpose()?;
        let ip = bu_inet::parse_ip(text).or_else(|| {
            // 127/8 leaves out the zero octets, which a length makes clear.
            length?;
            let mut octets = [0u8; 4];
            for (i, part) in text.split(|&b| b == b'.').enumerate() {
                *octets.get_mut(i)? = u8::try_from(number(part)?).ok()?
            }
            Some(octets.into())
        });
        let list = match ip {
            Some(ip) => vec![ip],
            None if length.is_none() => self.net.host_addresses(host),
            None => vec![],
        };
        let ip = match version {
            Some(v) => list.iter().find(|ip| (v == 4) == ip.is_ipv4()),
            None => list.iter().find(|ip| ip.is_ipv4()).or(list.first()),
        };
        let ip = *ip.ok_or_else(bad)?;
        let most = if ip.is_ipv4() { 32 } else { 128 };
        let len = length.unwrap_or(most);
        if len > most {
            return Err(bad());
        }
        Ok((ip, len as u8))
    }
}
/// A number in decimal, or in hexadecimal after 0x.
fn number(word: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(word).ok()?;
    let digits = |s: &str| s.starts_with(|c: char| c.is_ascii_hexdigit());
    match text.strip_prefix("0x") {
        Some(h) if digits(h) => u32::from_str_radix(h, 16).ok(),
        _ if digits(text) => text.parse().ok(),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_split_at_blanks() {
        let words = |s: &str| -> Vec<String> {
            split(s.as_bytes())
                .into_iter()
                .map(|w| String::from_utf8(w).unwrap())
                .collect()
        };
        assert_eq!(words("( src /a(b=c&d \n) "), ["(", "src", "/a(b=c&d", ")"]);
    }
    #[test]
    fn prefixes_hold_mapped_addresses() {
        let p = (IpAddr::from([127, 0, 0, 0]), 8);
        let mapped = "::ffff:127.0.0.1".parse().unwrap();
        assert!(within(&p, mapped, None) && !within(&p, mapped, Some(4)));
        assert!(within(&(p.0, 0), "255.0.0.1".parse().unwrap(), None));
        assert!(!within(&p, "::1".parse().unwrap(), None));
    }
}
