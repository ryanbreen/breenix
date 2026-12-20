use super::*;
use std::{
    fs,
    net::{IpAddr, Ipv6Addr},
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Service {
    pub address: SocketAddr,
    pub udp: bool,
    pub wait: bool,
    pub limit: usize,
    pub user: OsString,
    pub program: OsString,
    pub args: Vec<OsString>,
}

fn endpoints(host: &[u8], port: u16, ipv6: bool) -> io::Result<Vec<SocketAddr>> {
    if host.is_empty() || host == b"*" {
        let ip = if ipv6 {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        };
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let host = host
        .strip_prefix(b"[")
        .and_then(|s| s.strip_suffix(b"]"))
        .unwrap_or(host);
    let mut addresses = bu_inet::endpoints(host, port)?;
    addresses.retain(|a| a.is_ipv6() == ipv6);
    if addresses.is_empty() {
        return Err(bad("address family mismatch"));
    }
    Ok(addresses)
}
fn service_port(name: &[u8], udp: bool) -> io::Result<u16> {
    bu_inet::service(name, if udp { b"udp" } else { b"tcp" }).or_else(|e| {
        Ok(match (name, udp) {
            (b"echo", _) => 7,
            (b"discard", _) => 9,
            (b"daytime", _) => 13,
            (b"chargen", _) => 19,
            (b"time", _) => 37,
            (b"ftp", false) => 21,
            (b"telnet", false) => 23,
            (b"tftp", true) => 69,
            _ => return Err(e),
        })
    })
}
fn parse(file: &Path, data: &[u8], out: &mut Vec<Service>) -> io::Result<()> {
    if data.contains(&0) {
        return Err(bad("NUL in configuration"));
    }
    let mut default: &[u8] = b"*";
    let mut lines = data.split(|&b| b == 10).enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        let mut fields: Vec<_> = bu_inet::fields(line).collect();
        if fields.is_empty() {
            continue;
        }
        if fields.len() == 1 {
            if let Some(addr) = fields[0].strip_suffix(b":") {
                default = addr;
                continue;
            }
        }
        while let Some((_, next)) =
            lines.next_if(|(_, s)| s.first().is_some_and(u8::is_ascii_whitespace))
        {
            fields.extend(bu_inet::fields(next));
        }
        let before = out.len();
        if let Err(e) = entry(&fields, default, out) {
            out.truncate(before);
            let msg = format!(
                "{}:{}: {:?}: {e}",
                file.display(),
                index + 1,
                OsStr::from_bytes(fields[0])
            );
            report(&format!("{msg}, service ignored"));
        }
    }
    Ok(())
}

fn entry(fields: &[&[u8]], default: &[u8], out: &mut Vec<Service>) -> io::Result<()> {
    let [service, kind, protocol, mode, user, program, args @ ..] = fields else {
        return Err(bad("short service entry"));
    };
    let udp = match (*kind, *protocol) {
        (b"stream", b"tcp" | b"tcp4" | b"tcp6") => false,
        (b"dgram", b"udp" | b"udp4" | b"udp6") => true,
        _ => return Err(bad("expected stream tcp or dgram udp")),
    };
    let mut mode = mode.splitn(2, |&b| b == b'.');
    let wait = match mode.next() {
        Some(b"wait") => true,
        Some(b"nowait") if !udp => false,
        _ => return Err(bad("invalid wait mode")),
    };
    let limit = match mode.next() {
        None => 40,
        Some(s) => number(s)
            .filter(|n| *n > 0)
            .ok_or_else(|| bad("invalid service limit"))?,
    };
    let mut parts = service.rsplitn(2, |&b| b == b':');
    let port = service_port(parts.next().unwrap(), udp)?;
    if *program == b"internal" {
        if !matches!(port, 7 | 9 | 13 | 19 | 37) || !(args.is_empty() || args == [b"internal"]) {
            return Err(bad("unknown internal service"));
        }
    } else if args.is_empty() {
        return Err(bad("missing server argument zero"));
    }
    // inetd.conf(5). Check before binding, and resolve again in the child.
    worker::resolve(OsStr::from_bytes(user))?;
    for host in parts.next().unwrap_or(default).split(|&b| b == b',') {
        for address in endpoints(host, port, protocol.ends_with(b"6"))? {
            if out.len() >= 256 {
                return Err(bad("too many services"));
            }
            if out.iter().any(|s| s.address == address && s.udp == udp) {
                return Err(bad("duplicate service"));
            }
            out.push(Service {
                address,
                udp,
                wait,
                limit,
                user: OsStr::from_bytes(user).into(),
                program: OsStr::from_bytes(program).into(),
                args: args
                    .iter()
                    .map(|v| OsStr::from_bytes(v).to_owned())
                    .collect(),
            });
        }
    }
    Ok(())
}

pub fn load(paths: &[&OsStr]) -> io::Result<Vec<Service>> {
    let mut files = Vec::<PathBuf>::new();
    let defaults = [OsStr::new("/etc/inetd.conf"), OsStr::new("/etc/inetd.d")];
    for &name in if paths.is_empty() {
        &defaults[..]
    } else {
        paths
    } {
        let path = Path::new(name);
        if paths.is_empty() && !path.try_exists()? {
            continue;
        }
        if path.is_dir() {
            for entry in fs::read_dir(path)? {
                let file = entry?;
                if file.file_type()?.is_file() && !file.file_name().as_bytes().starts_with(b".") {
                    files.push(file.path());
                    if files.len() > 256 {
                        return Err(bad("too many configuration files"));
                    }
                }
            }
        } else {
            files.push(path.into())
        }
    }
    let mut left = 1024 * 1024;
    let mut services = Vec::new();
    for file in files {
        let mut data = Vec::new();
        fs::File::open(&file)?
            .take(left + 1)
            .read_to_end(&mut data)?;
        left = left
            .checked_sub(data.len() as u64)
            .ok_or_else(|| bad("configuration exceeds one MiB"))?;
        parse(&file, &data, &mut services)?;
    }
    Ok(services)
}
