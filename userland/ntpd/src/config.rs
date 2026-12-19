//! Client associations from ntp.conf. Only explicit unicast sources are used.
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    net::SocketAddr,
};

const LIMIT: usize = 64 * 1024;
const MAX_PEERS: usize = 16;

pub(super) struct Association {
    pub address: SocketAddr,
    pub iburst: bool,
    pub disabled: bool,
    pub poll: u8,
    pub skip: u8,
}

pub(super) fn load(path: &OsStr) -> io::Result<Vec<Association>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::other("configuration exceeds 64 KiB"));
    }
    parse(&bytes)
}

pub(super) fn parse(bytes: &[u8]) -> io::Result<Vec<Association>> {
    let mut peers = Vec::new();
    let mut sources = 0;
    let mut last = io::Error::other("no time servers configured");
    for (line, body) in bytes.split(|&b| b == b'\n').enumerate() {
        let mut fields = bu_inet::fields(body);
        let Some(kind) = fields.next() else { continue };
        let invalid =
            || io::Error::other(format!("invalid client configuration at line {}", line + 1));
        let pool = match kind {
            b"server" => false,
            b"pool" => true,
            _ => return Err(invalid()),
        };
        sources += 1;
        if sources > MAX_PEERS {
            return Err(io::Error::other("more than 16 time sources"));
        }
        let host = fields.next().ok_or_else(invalid)?;
        let mut port = 123;
        let mut iburst = false;
        while let Some(option) = fields.next() {
            match option {
                b"port" => {
                    port = fields
                        .next()
                        .and_then(|s| std::str::from_utf8(s).ok()?.parse::<u16>().ok())
                        .filter(|&n| n != 0)
                        .ok_or_else(invalid)?
                }
                b"iburst" => iburst = true,
                _ => return Err(invalid()),
            }
        }
        let addresses = match bu_inet::endpoints(host, port) {
            Ok(addresses) => addresses,
            Err(error) => {
                last = error;
                continue;
            }
        };
        for address in addresses {
            if address.ip().is_unspecified()
                || address.ip().is_multicast()
                || matches!(address.ip(),std::net::IpAddr::V4(ip) if ip.is_broadcast())
            {
                return Err(invalid());
            }
            if !peers
                .iter()
                .any(|p: &Association| p.address.ip() == address.ip())
            {
                if peers.len() == MAX_PEERS {
                    return Err(io::Error::other("more than 16 time server addresses"));
                }
                peers.push(Association {
                    address,
                    iburst,
                    disabled: false,
                    poll: 6,
                    skip: 0,
                });
            }
            if !pool {
                break;
            }
        }
    }
    if peers.is_empty() {
        Err(last)
    } else {
        Ok(peers)
    }
}
