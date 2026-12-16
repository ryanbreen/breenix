use bu_holds::{
    escaped,
    net::{Endpoint, Inet, Names, Protocol, Socket},
};
use std::{net::Ipv4Addr, ops::RangeInclusive};

// lsof(8) -i: one address per option. Ports within an address are alternatives.
#[derive(Default)]
pub struct Filter {
    protocol: Option<Protocol>,
    hosts: Vec<Ipv4Addr>,
    ports: Vec<(Protocol, RangeInclusive<u16>)>,
}
fn split(raw: &[u8], sep: u8) -> (&[u8], Option<&[u8]>) {
    match raw.iter().position(|&b| b == sep) {
        Some(i) => (&raw[..i], Some(&raw[i + 1..])),
        None => (raw, None),
    }
}
impl Filter {
    pub fn parse(raw: &[u8], names: &Names) -> Result<Self, &'static str> {
        let mut filter = Self::default();
        let addr = raw.strip_prefix(b"4").unwrap_or(raw);
        let (addr, ports) = split(addr, b':');
        let (protocol, host) = split(addr, b'@');
        if !protocol.is_empty() {
            filter.protocol = Some(if protocol.eq_ignore_ascii_case(b"tcp") {
                Protocol::Tcp
            } else if protocol.eq_ignore_ascii_case(b"udp") {
                Protocol::Udp
            } else {
                return Err("unknown protocol name");
            });
        }
        if let Some(host) = host {
            filter.hosts = names.addresses(host);
            if filter.hosts.is_empty() {
                return Err("unknown host name");
            }
        }
        if let Some(ports) = ports {
            for item in ports.split(|&b| b == b',') {
                // A service name may itself contain a hyphen.
                let (start, end) = if item.first().is_some_and(u8::is_ascii_digit) {
                    split(item, b'-')
                } else {
                    (item, None)
                };
                let before = filter.ports.len();
                for proto in [Protocol::Tcp, Protocol::Udp] {
                    if filter.protocol.is_some_and(|p| p != proto) {
                        continue;
                    }
                    let Some(low) = names.port(proto, start) else {
                        continue;
                    };
                    let high = if let Some(end) = end {
                        let Some(n) = names.port(proto, end) else {
                            continue;
                        };
                        n
                    } else {
                        low
                    };
                    if low > high {
                        return Err("invalid port range");
                    }
                    filter.ports.push((proto, low..=high));
                }
                if before == filter.ports.len() {
                    return Err("unknown service or invalid port");
                }
            }
        }
        Ok(filter)
    }

    pub fn accepts(&self, proto: Protocol) -> bool {
        self.protocol.is_none_or(|p| p == proto)
    }

    pub fn matches(&self, s: &Inet) -> bool {
        let endpoint = |(addr, port): Endpoint| {
            (self.hosts.is_empty() || self.hosts.contains(&addr))
                && (self.ports.is_empty()
                    || self
                        .ports
                        .iter()
                        .any(|(proto, range)| *proto == s.protocol && range.contains(&port)))
        };
        self.accepts(s.protocol) && (endpoint(s.local) || s.peer.is_some_and(endpoint))
    }
}

#[derive(Default)]
pub struct Display {
    pub names: Names,
    pub numeric_hosts: bool,
    pub numeric_ports: bool,
}
impl Display {
    fn endpoint(&self, out: &mut Vec<u8>, proto: Protocol, (ip, port): Endpoint) {
        if ip.is_unspecified() {
            out.push(b'*');
        } else if let Some(name) = self.names.host(ip).filter(|_| !self.numeric_hosts) {
            out.extend(escaped(name));
        } else {
            out.extend(ip.to_string().bytes());
        }
        out.push(b':');
        if port == 0 {
            out.push(b'*');
        } else if let Some(name) = self
            .names
            .service(proto, port)
            .filter(|_| !self.numeric_ports)
        {
            out.extend(escaped(name));
        } else {
            out.extend(port.to_string().bytes());
        }
    }

    // TYPE through NAME, as in lsof(8) OUTPUT and bcapture --linux 4.99.4.
    pub fn columns(&self, socket: &Socket, inode: u64) -> [Vec<u8>; 5] {
        let ino = inode.to_string().into_bytes();
        match socket {
            Socket::Inet(s) => {
                let mut name = Vec::new();
                self.endpoint(&mut name, s.protocol, s.local);
                if let Some(peer) = s.peer {
                    name.extend(b"->");
                    self.endpoint(&mut name, s.protocol, peer);
                }
                name.push(b' ');
                if s.protocol == Protocol::Tcp {
                    // K23 state values in kernel/src/net/tcp.rs::proc_net_tcp.
                    let state = match s.state {
                        1 => "ESTABLISHED",
                        2 => "SYN_SENT",
                        3 => "SYN_RECV",
                        4 => "FIN_WAIT1",
                        5 => "FIN_WAIT2",
                        6 => "TIME_WAIT",
                        8 => "CLOSE_WAIT",
                        9 => "LAST_ACK",
                        10 => "LISTEN",
                        11 => "CLOSING",
                        _ => "UNKNOWN",
                    };
                    name.extend(format!("({state})").bytes());
                }
                [
                    b"IPv4".to_vec(),
                    ino,
                    b"0t0".to_vec(),
                    s.protocol.name().to_ascii_uppercase().into_bytes(),
                    name,
                ]
            }
            Socket::Unix {
                path,
                kind,
                listening,
            } => {
                let mut name = escaped(path);
                if !name.is_empty() {
                    name.push(b' ');
                }
                // K23 kinds from kernel/src/socket/unix.rs.
                name.extend(
                    match kind {
                        1 => "type=STREAM",
                        2 => "type=DGRAM",
                        5 => "type=SEQPACKET",
                        _ => "type=UNKNOWN",
                    }
                    .bytes(),
                );
                if *listening {
                    name.extend(b" (LISTEN)");
                }
                // K23's Num field is a slot, not a kernel address.
                [b"unix".to_vec(), b"-".to_vec(), b"0t0".to_vec(), ino, name]
            }
        }
    }
}
