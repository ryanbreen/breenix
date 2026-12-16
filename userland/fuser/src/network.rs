use bu_holds::{
    escaped,
    net::{Names, Protocol, Socket},
};
use std::{
    io::{self, Write},
    net::Ipv4Addr,
};

pub fn namespace(s: &[u8]) -> io::Result<Option<Protocol>> {
    match s {
        b"file" => Ok(None),
        b"tcp" => Ok(Some(Protocol::Tcp)),
        b"udp" => Ok(Some(Protocol::Udp)),
        _ => Err(io::Error::other("unknown namespace")),
    }
}

// fuser(1): [local port][,[remote host][,[remote port]]].
pub struct Query {
    protocol: Protocol,
    local: Option<u16>,
    hosts: Vec<Ipv4Addr>,
    remote: Option<u16>,
}
impl Query {
    pub fn parse(
        protocol: Protocol,
        s: &[u8],
        names: &Names,
        err: &mut dyn Write,
    ) -> io::Result<Option<Self>> {
        let mut fields = s.split(|&b| b == b',');
        let local = fields.next().unwrap_or_default();
        let host = fields.next().unwrap_or_default();
        let remote = fields.next().unwrap_or_default();
        if fields.next().is_some() || s.is_empty() {
            return Err(io::Error::other("invalid socket specification"));
        }
        let local_port = names.port(protocol, local);
        let remote_port = names.port(protocol, remote);
        for (word, port, side) in [
            (local, local_port, "local"),
            (remote, remote_port, "remote"),
        ] {
            if !word.is_empty() && port.is_none() {
                write!(err, "Cannot resolve {side} port ")?;
                err.write_all(&escaped(word))?;
                writeln!(err, ": Servname not supported for ai_socktype")?;
                return Ok(None);
            }
        }
        let hosts = names.addresses(host);
        if !host.is_empty() && hosts.is_empty() {
            write!(err, "Cannot resolve remote host ")?;
            err.write_all(&escaped(host))?;
            writeln!(err, ": Name or service not known")?;
            return Ok(None);
        }
        Ok(Some(Self {
            protocol,
            local: local_port,
            hosts,
            remote: remote_port,
        }))
    }
    pub fn matches(&self, socket: &Socket) -> bool {
        let Socket::Inet(s) = socket else {
            return false;
        };
        s.protocol == self.protocol
            && self.local.is_none_or(|port| port == s.local.1)
            && (self.hosts.is_empty() || s.peer.is_some_and(|(addr, _)| self.hosts.contains(&addr)))
            && self
                .remote
                .is_none_or(|port| s.peer.is_some_and(|(_, p)| p == port))
    }
}
