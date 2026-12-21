//! File and DNS lookups from getent(1). Keys and names are byte strings.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const DATABASES: &[&str] = &[
    "passwd",
    "group",
    "shadow",
    "gshadow",
    "hosts",
    "services",
    "protocols",
    "networks",
    "ethers",
];
const HINT: &str = "Try \x60getent --help' or \x60getent --usage' for more information.";
fn number(s: &[u8]) -> Option<u32> {
    if !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}
fn mac(s: &[u8]) -> Option<[u8; 6]> {
    let mut addr = [0; 6];
    let mut parts = s.split(|b| *b == b':');
    for byte in &mut addr {
        let part = parts.next()?;
        if part.len() > 2 || !part.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        *byte = u8::from_str_radix(std::str::from_utf8(part).ok()?, 16).ok()?;
    }
    parts.next().is_none().then_some(addr)
}
fn network(s: &[u8]) -> Option<std::net::Ipv4Addr> {
    let mut bytes = [0; 4];
    for (i, p) in s.split(|b| *b == b'.').enumerate() {
        *bytes.get_mut(i)? = number(p)?.try_into().ok()?;
    }
    Some(bytes.into())
}

fn print_record(
    db: &str,
    line: &[u8],
    key: Option<&[u8]>,
    out: &mut impl Write,
) -> io::Result<bool> {
    if line.is_empty() || line.starts_with(b"#") {
        return Ok(false);
    }
    let count = match db {
        "passwd" => 7,
        "group" | "gshadow" => 4,
        "shadow" => 9,
        _ => 0,
    };
    if count > 0 {
        let parts: Vec<_> = line.split(|b| *b == b':').collect();
        if parts.len() != count || parts[0].is_empty() {
            return Ok(false);
        }
        let ids = matches!(db, "passwd" | "group");
        if ids && (number(parts[2]).is_none() || db == "passwd" && number(parts[3]).is_none()) {
            return Ok(false);
        }
        if let Some(k) = key {
            let found = match (ids, number(k)) {
                (true, Some(n)) => number(parts[2]) == Some(n),
                _ => k == parts[0],
            };
            if !found {
                return Ok(false);
            }
        }
        out.write_all(line)?;
    } else {
        let fields: Vec<_> = bu_inet::fields(line).collect();
        let [a, b, aliases @ ..] = fields.as_slice() else {
            return Ok(false);
        };
        let (a, b) = (*a, *b);
        let mut first = a.to_vec();
        let mut second = b.to_vec();
        let matches_name = |k: &[u8]| a == k || aliases.contains(&k);
        let found = match db {
            "hosts" => {
                let Some(ip) = bu_inet::parse_ip(a) else {
                    return Ok(false);
                };
                first = ip.to_string().into_bytes();
                key.is_none_or(|k| {
                    bu_inet::parse_ip(k).map_or_else(
                        || fields[1..].iter().any(|s| s.eq_ignore_ascii_case(k)),
                        |v| v == ip,
                    )
                })
            }
            "ethers" => {
                let Some(addr) = mac(a) else { return Ok(false) };
                first = addr.map(|v| format!("{v:x}")).join(":").into_bytes();
                key.is_some_and(|k| mac(k).map_or_else(|| k.eq_ignore_ascii_case(b), |v| v == addr))
            }
            "services" => {
                let mut parts = b.splitn(2, |b| *b == b'/');
                let Some(port) = parts.next().and_then(number).filter(|p| *p <= 65535) else {
                    return Ok(false);
                };
                let Some(proto) = parts.next() else {
                    return Ok(false);
                };
                key.is_none_or(|k| {
                    let mut parts = k.splitn(2, |b| *b == b'/');
                    let name = parts.next().unwrap();
                    parts.next().is_none_or(|p| p == proto)
                        && number(name).map_or_else(|| matches_name(name), |n| n == port)
                })
            }
            "protocols" => number(b).is_some_and(|n| {
                key.is_none_or(|k| number(k).map_or_else(|| matches_name(k), |v| v == n))
            }),
            "networks" => {
                let Some(net) = network(b) else {
                    return Ok(false);
                };
                second = net.to_string().into_bytes();
                key.is_none_or(|k| network(k).map_or_else(|| matches_name(k), |v| v == net))
            }
            _ => false,
        };
        if !found {
            return Ok(false);
        }
        let width: usize = match db {
            "hosts" => 16,
            "ethers" => 0,
            _ => 22,
        };
        out.write_all(&first)?;
        out.write_all(&[b' '; 22][..width.saturating_sub(first.len()).max(1)])?;
        out.write_all(&second)?;
        for alias in aliases {
            out.write_all(b" ")?;
            out.write_all(alias)?;
        }
    }
    out.write_all(b"\n")?;
    Ok(true)
}
fn lookup(db: &str, data: &[u8], keys: &[&[u8]], out: &mut impl Write) -> io::Result<u8> {
    lookup_with_dns(db, data, keys, out, &[])
}
fn dns_host(
    key: &[u8],
    servers: &[std::net::SocketAddr],
    out: &mut impl Write,
) -> io::Result<bool> {
    let Some(&server) = servers.first() else {
        return Ok(false);
    };
    let mut client = bu_dns::Client {
        server,
        timeout: std::time::Duration::from_secs(2),
        tcp: false,
        edns: false,
    };
    let ip = bu_inet::parse_ip(key);
    let name = ip.map(bu_dns::reverse).unwrap_or_else(|| key.to_vec());
    let types: &[u16] = if ip.is_some() { &[12] } else { &[28, 1] };
    for &ty in types {
        let Ok(reply) = client.ask_servers(servers, &name, ty, true) else {
            continue;
        };
        if reply.flags & 15 != 0 {
            continue;
        }
        let mut found = false;
        let mut owner = name.strip_suffix(b".").unwrap_or(&name);
        for record in reply.records.iter().filter(|r| r.section == 0) {
            if !record
                .name
                .strip_suffix(b".")
                .unwrap_or(&record.name)
                .eq_ignore_ascii_case(owner)
            {
                continue;
            }
            let value = record.data.strip_suffix(b".").unwrap_or(&record.data);
            if record.ty == 5 {
                owner = value;
            } else if record.ty == ty {
                let address = ip.map(|v| v.to_string());
                let (addr, host) = match &address {
                    Some(a) => (a.as_bytes(), value),
                    None => (value, owner),
                };
                let row = [addr, b" ", host].concat();
                found |= print_record("hosts", &row, None, out)?;
            }
        }
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

fn lookup_with_dns(
    db: &str,
    data: &[u8],
    keys: &[&[u8]],
    out: &mut impl Write,
    servers: &[std::net::SocketAddr],
) -> io::Result<u8> {
    let lines = data.split(|b| *b == 10);
    if keys.is_empty() {
        for line in lines {
            print_record(db, line, None, out)?;
        }
        return Ok(0);
    }
    let mut status = 0;
    for &key in keys {
        let mut found = false;
        // A hosts name keeps scanning after a match; a hosts address and the
        // keys of the other databases stop at the first matching line.
        let every = db == "hosts" && bu_inet::parse_ip(key).is_none();
        for line in lines.clone() {
            if print_record(db, line, Some(key), out)? {
                found = true;
                if !every {
                    break;
                }
            }
        }
        if !found && db == "hosts" {
            found = dns_host(key, servers, out)?;
        }
        if !found {
            status = 2
        }
    }
    Ok(status)
}
fn run(args: &[OsString], etc: &std::path::Path, out: &mut impl Write) -> io::Result<u8> {
    let opts = bu_opt::getopt_native(
        &[
            Spec::new("service", Some('s'), Required),
            Spec::new("no-idn", Some('i'), Flag),
            Spec::new("help", Some('?'), Flag),
            Spec::new("usage", None, Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        args,
    );
    let opts = match opts {
        Ok(o) => o,
        Err(msg) => {
            io::stderr().write_all(b"getent: ")?;
            io::stderr().write_all(msg.as_bytes())?;
            eprintln!("\n{HINT}");
            return Ok(1);
        }
    };
    let mut service = None;
    for o in opts.options {
        match o.name {
            "version" => {
                println!(
                    "{}",
                    bu_diag::version_line("getent", env!("CARGO_PKG_VERSION"))
                );
                return Ok(0);
            }
            "help" | "usage" => {
                println!("Usage: getent [-i] [-s [DATABASE:]SERVICE] DATABASE [KEY ...]\nPrint records in file or key order. Names are read literally.\nDatabases: {}",DATABASES.join(" "));
                return Ok(0);
            }
            "service" => {
                let value = o.value.unwrap().as_bytes();
                let mut p = value.splitn(2, |b| *b == b':');
                let name = p.next().unwrap();
                match p.next() {
                    None => service = Some(name),
                    Some(s) if opts.operands.first().is_some_and(|d| d.as_bytes() == name) => {
                        service = Some(s)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let Some((db, keys)) = opts.operands.split_first() else {
        eprintln!("getent: wrong number of arguments\n{HINT}");
        return Ok(1);
    };
    let Some(db) = db.to_str().filter(|s| DATABASES.contains(s)) else {
        io::stderr().write_all(b"Unknown database: ")?;
        io::stderr().write_all(db.as_bytes())?;
        eprintln!();
        println!("{HINT}");
        return Ok(1);
    };
    if db == "ethers" && keys.is_empty() {
        eprintln!("Enumeration not supported on ethers");
        return Ok(3);
    }
    let data = if service.is_none_or(|s| s == b"files") {
        std::fs::read(etc.join(db)).unwrap_or_default()
    } else {
        Vec::new()
    };
    let keys: Vec<_> = keys.iter().map(|s| s.as_bytes()).collect();
    if db == "hosts" && !keys.is_empty() && service.is_none_or(|s| s == b"dns") {
        let resolver = bu_dns::Resolver::load(53);
        lookup_with_dns(db, &data, &keys, out, &resolver.servers)
    } else {
        lookup(db, &data, &keys, out)
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    ExitCode::from(
        run(
            &argv.skip(1).collect::<Vec<_>>(),
            std::path::Path::new("/etc"),
            &mut io::stdout().lock(),
        )
        .unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hosts_misses_use_address_and_pointer_queries() {
        use std::net::{Ipv4Addr, UdpSocket};
        let ip = Ipv4Addr::LOCALHOST;
        let socket = UdpSocket::bind((ip, 0)).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let server = socket.local_addr().unwrap();
        let peer = std::thread::spawn(move || {
            for ty in [28, 1, 12] {
                let mut packet = [0; 512];
                let (len, addr) = socket.recv_from(&mut packet).unwrap();
                assert_eq!(packet[len - 3], ty);
                let mut response = packet[..len].to_vec();
                response[2] = 0x81;
                if ty != 28 {
                    response[7] = 1;
                    response.extend([192, 12, 0, ty, 0, 1, 0, 0, 0, 1, 0, 4]);
                    response.extend(if ty == 1 {
                        ip.octets()
                    } else {
                        [2, b'n', b's', 0]
                    });
                }
                socket.send_to(&response, addr).unwrap();
            }
        });
        let mut out = Vec::new();
        let addr = ip.to_string();
        assert_eq!(
            lookup_with_dns("hosts", b"", &[b"ns", addr.as_bytes()], &mut out, &[server]).unwrap(),
            0
        );
        peer.join().unwrap();
        assert_eq!(out, format!("{addr:<16}ns\n").repeat(2).as_bytes());
    }
    #[test]
    fn database_specific_keys_and_aliases() {
        for (db, row, key, expected) in [
            ("group", "staff:x:25:a,b", "25", "staff:x:25:a,b\n"),
            ("shadow", "u:!:1:0:3:2:::", "u", "u:!:1:0:3:2:::\n"),
            ("gshadow", "g:!:a:b", "g", "g:!:a:b\n"),
            (
                "services",
                "demo 5/udp alias # unused",
                "alias/udp",
                "demo                  5/udp alias\n",
            ),
            (
                "protocols",
                "tcp 6 TCP",
                "6",
                "tcp                   6 TCP\n",
            ),
            ("ethers", "00:01:02:03:04:05 n", "n", "0:1:2:3:4:5 n\n"),
        ] {
            let mut out = Vec::new();
            assert_eq!(
                lookup(db, row.as_bytes(), &[key.as_bytes()], &mut out).unwrap(),
                0
            );
            assert_eq!(out, expected.as_bytes());
        }
        let address = std::net::Ipv4Addr::LOCALHOST;
        let mut out = Vec::new();
        let row = format!("{address} n alias");
        assert_eq!(
            lookup("hosts", row.as_bytes(), &[b"ALIAS"], &mut out).unwrap(),
            0
        );
        assert_eq!(out, format!("{address:<16}n alias\n").as_bytes());
        out.clear();
        let row = format!("net {address} alias");
        assert_eq!(
            lookup(
                "networks",
                row.as_bytes(),
                &[address.to_string().as_bytes()],
                &mut out
            )
            .unwrap(),
            0
        );
        assert_eq!(
            out,
            format!("net                   {address} alias\n").as_bytes()
        );
    }
    #[test]
    fn host_addresses_stop_at_the_first_line_and_names_collect_all() {
        let data = b"127.0.0.1 localhost\n127.0.0.2 a\n127.0.0.1 other\n127.0.0.3 a\n";
        let mut out = Vec::new();
        assert_eq!(lookup("hosts", data, &[b"127.0.0.1"], &mut out).unwrap(), 0);
        assert_eq!(out, b"127.0.0.1       localhost\n");
        out.clear();
        assert_eq!(lookup("hosts", data, &[b"a"], &mut out).unwrap(), 0);
        assert_eq!(out, b"127.0.0.2       a\n127.0.0.3       a\n");
    }
    #[test]
    fn keys_in_order_including_misses_and_raw_bytes() {
        let mut out = Vec::new();
        let data = b"n\xff:x:3:4::/:/\nother:x:2:4::/:/\n";
        assert_eq!(
            lookup("passwd", data, &[b"2", b"absent", b"n\xff"], &mut out).unwrap(),
            2
        );
        assert_eq!(out, b"other:x:2:4::/:/\nn\xff:x:3:4::/:/\n");
    }
}

#[cfg(test)]
#[path = "../suite/records.rs"]
mod records;
