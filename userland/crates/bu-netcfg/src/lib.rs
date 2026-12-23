//! IPv4 configuration for the K16 interface. A fixture root replaces all
//! kernel I/O. No failed replay ever falls through to a socket operation.
//! Each file is limited to 1 MiB and each table to 4096 rows.
#![forbid(unsafe_code)]
mod control;
pub mod kernel;
mod routes;
pub use routes::*;
mod wire;
use bu_inet::Cidr;
pub use control::*;
use std::{
    io::{self, Read, Write},
    net::Ipv4Addr as Ip,
    path::Path,
    str::FromStr,
};
pub use wire::ack;

pub type Result<T> = io::Result<T>;
pub type Args<'a> = &'a [&'a [u8]];
pub fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid network record or argument",
    )
}
/// A diagnostic in the reference's own words, which entry prints as these
/// bytes with no `cmd: ` prefix, then exits with this status.
#[derive(Debug)]
pub struct Refusal {
    pub text: Vec<u8>,
    pub status: u8,
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Only entry prints a refusal; this form escapes any byte that is
        // not printable ASCII instead of replacing it.
        write!(f, "{}", self.text.trim_ascii_end().escape_ascii())
    }
}
impl std::error::Error for Refusal {}
/// Refuse with `text`, a complete line or lines, and exit `status`.
pub fn refuse(text: impl Into<Vec<u8>>, status: u8) -> io::Error {
    io::Error::other(Refusal {
        text: text.into(),
        status,
    })
}
/// The address families route(8) and netstat(8) name after -A. Only inet
/// is implemented; the others are refused as unsupported.
pub fn family(word: &[u8]) -> Result<()> {
    const KNOWN: [&[u8]; 8] = [
        b"inet6", b"ax25", b"netrom", b"rose", b"ipx", b"ddp", b"x25", b"unix",
    ];
    match word {
        b"inet" => Ok(()),
        _ if KNOWN.contains(&word) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "only the inet address family is supported",
        )),
        _ => Err(refuse(
            [b"Unknown address family `", word, b"'.\n"].concat(),
            1,
        )),
    }
}
pub fn read(p: impl AsRef<Path>) -> Result<Vec<u8>> {
    let mut v = vec![];
    std::fs::File::open(p)?
        .take(1_048_577)
        .read_to_end(&mut v)?;
    if v.len() > 1_048_576 {
        return Err(io::Error::other("network input exceeds 1 MiB"));
    }
    Ok(v)
}
pub fn optional(p: impl AsRef<Path>) -> Result<Vec<u8>> {
    match read(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        v => v,
    }
}
pub fn lines(v: &[u8]) -> impl Iterator<Item = &[u8]> {
    v.split(|&x| x == 10)
        .map(<[u8]>::trim_ascii)
        .filter(|l| !l.is_empty())
}
pub fn fields(v: &[u8]) -> impl Iterator<Item = &[u8]> {
    v.split(u8::is_ascii_whitespace).filter(|l| !l.is_empty())
}
pub fn num<T: FromStr>(s: &[u8]) -> Result<T> {
    std::str::from_utf8(s)
        .ok()
        .and_then(|n| n.parse().ok())
        .ok_or_else(invalid)
}
pub fn hex(s: &[u8]) -> Result<u32> {
    u32::from_str_radix(
        std::str::from_utf8(s)
            .map_err(|_| invalid())?
            .trim_start_matches("0x"),
        16,
    )
    .map_err(|_| invalid())
}
pub fn ipv4(s: &[u8]) -> Result<Ip> {
    match bu_inet::parse_ip(s) {
        Some(std::net::IpAddr::V4(a)) => Ok(a),
        _ => Err(invalid()),
    }
}
pub fn prefix(s: &[u8]) -> Result<Cidr> {
    let c = if s == b"default" {
        Cidr::new(Ip::UNSPECIFIED.into(), 0)
    } else if s.contains(&b'/') {
        Cidr::parse(s)
    } else {
        Cidr::new(ipv4(s)?.into(), 32)
    };
    c.filter(|c| c.address().is_ipv4()).ok_or_else(invalid)
}
pub fn name(s: &[u8]) -> Result<&[u8]> {
    if s.is_empty()
        || s.len() >= 16
        || s.iter()
            .any(|&x| x == 0 || x == b'/' || x.is_ascii_whitespace())
    {
        return Err(invalid());
    }
    Ok(s)
}
pub fn padded(w: &mut dyn Write, s: &[u8], width: usize) -> Result<()> {
    w.write_all(s)?;
    write!(w, "{:width$}", "", width = width.saturating_sub(s.len()))
}
/// Run a network command. `version` is the command's own; ip, netstat and
/// route also take -V for it, as their manuals do, and ip takes -Version.
pub fn entry(
    cmd: &str,
    version: &str,
    help: &str,
    args: impl Iterator<Item = std::ffi::OsString>,
    run: impl FnOnce(&mut Net, Args, &mut dyn Write) -> Result<()>,
) -> std::process::ExitCode {
    let args: Vec<_> = args.skip(1).collect();
    let argv: Vec<_> = args.iter().map(|a| a.as_encoded_bytes()).collect();
    let mut out = io::stdout().lock();
    let short: &[&[u8]] = match cmd {
        "ip" => &[b"-V", b"-Version"],
        "netstat" | "route" => &[b"-V"],
        _ => &[],
    };
    let result = if argv == [b"--help"] {
        writeln!(out, "{help}")
    } else if argv == [b"--version"] || argv.len() == 1 && short.contains(&argv[0]) {
        writeln!(out, "{}", bu_diag::version_line(cmd, version))
    } else {
        Net::open().and_then(|mut n| {
            run(&mut n, &argv, &mut out)?;
            n.finish()
        })
    }
    .and_then(|_| out.flush());
    if let Err(e) = result {
        if let Some(r) = e.get_ref().and_then(|x| x.downcast_ref::<Refusal>()) {
            let _ = io::stderr().lock().write_all(&r.text);
            return std::process::ExitCode::from(r.status);
        }
        eprintln!("{cmd}: {e}");
        return std::process::ExitCode::from(if cmd == "ip" && e.raw_os_error().is_some() {
            2
        } else {
            1
        });
    }
    std::process::ExitCode::SUCCESS
}

pub struct Device<'a> {
    pub dev: &'a [u8],
    pub counters: [u64; 16],
}
pub fn sorted_devices(data: &[u8]) -> Result<Vec<Device<'_>>> {
    let mut devices = lines(data)
        .skip(2)
        .map(Device::parse)
        .collect::<Result<Vec<_>>>()?;
    devices.sort_by_key(|d| d.dev);
    Ok(devices)
}
impl<'a> Device<'a> {
    pub fn parse(row: &'a [u8]) -> Result<Self> {
        let i = row.iter().rposition(|&b| b == b':').ok_or_else(invalid)?;
        let dev = name(row[..i].trim_ascii())?;
        let mut f = fields(&row[i + 1..]);
        let mut counters = [0; 16];
        for c in &mut counters {
            *c = num(f.next().ok_or_else(invalid)?)?;
        }
        Ok(Self { dev, counters })
    }
}
pub struct Route<'a> {
    pub dev: &'a [u8],
    pub dest: Cidr,
    pub gateway: Ip,
    pub flags: u32,
    pub refs: u64,
    pub uses: u64,
    pub metric: u32,
    pub mtu: u32,
    pub window: u32,
    pub irtt: u32,
}
impl<'a> Route<'a> {
    pub fn parse(row: &'a [u8]) -> Result<Self> {
        let mut f = fields(row);
        let mut next = || f.next().ok_or_else(invalid);
        let ip = |v| hex(v).map(|i| Ip::from(i.to_ne_bytes()));
        let dev = name(next()?)?;
        let dst = ip(next()?)?;
        let gateway = ip(next()?)?;
        let flags = hex(next()?)?;
        let refs = num(next()?)?;
        let uses = num(next()?)?;
        let metric = num(next()?)?;
        let dest = Cidr::from_netmask(dst, ip(next()?)?).ok_or_else(invalid)?;
        Ok(Self {
            dev,
            dest,
            gateway,
            flags,
            refs,
            uses,
            metric,
            mtu: num(next()?)?,
            window: num(next()?)?,
            irtt: num(next()?)?,
        })
    }
}
pub struct Neighbor<'a> {
    pub dev: &'a [u8],
    pub ip: Ip,
    pub flags: u32,
    pub mac: &'a [u8],
}
impl<'a> Neighbor<'a> {
    pub fn parse(row: &'a [u8]) -> Result<Self> {
        let mut f = fields(row);
        let mut next = || f.next().ok_or_else(invalid);
        let ip = ipv4(next()?)?;
        hex(next()?)?;
        let flags = hex(next()?)?;
        let mac = next()?;
        next()?;
        Ok(Self {
            ip,
            flags,
            mac,
            dev: name(next()?)?,
        })
    }
}
pub fn flag_names(flags: u32, ip: bool) -> Vec<&'static str> {
    let mut v = vec![];
    if !ip && flags & 1 != 0 {
        v.push("UP")
    }
    for (bit, s) in [
        (8, "LOOPBACK"),
        (2, "BROADCAST"),
        (16, "POINTOPOINT"),
        (64, "RUNNING"),
        (128, "NOARP"),
        (256, "PROMISC"),
        (512, "ALLMULTI"),
        (4096, "MULTICAST"),
    ] {
        if flags & bit != 0 && !(ip && bit == 64) {
            v.push(s)
        }
    }
    if ip {
        if flags & 1 != 0 {
            v.push("UP")
        }
        if flags & 0x10040 != 0 {
            v.push("LOWER_UP")
        }
    }
    v
}
/// Match a shell pattern: `*`, `?`, and `[...]`. ip-address(8) and ss(8).
pub fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|i| glob(rest, &text[i..])),
        Some((b'?', rest)) => !text.is_empty() && glob(rest, &text[1..]),
        Some((b'[', rest)) => match rest.iter().skip(1).position(|&b| b == b']') {
            Some(end) if !text.is_empty() => {
                let (mut set, after) = (&rest[..end + 1], &rest[end + 2..]);
                let negated = matches!(set.first(), Some(b'!' | b'^'));
                if negated {
                    set = &set[1..]
                }
                let mut found = false;
                while let [first, more @ ..] = set {
                    if let [b'-', last, more @ ..] = more {
                        found |= (*first..=*last).contains(&text[0]);
                        set = more
                    } else {
                        found |= *first == text[0];
                        set = more
                    }
                }
                found != negated && glob(after, &text[1..])
            }
            _ => false,
        },
        Some((&b, rest)) => text.first() == Some(&b) && glob(rest, &text[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::glob;

    #[test]
    fn label_patterns() {
        for (pattern, text, matches) in [
            ("test0:*", "test0:a", true),
            ("test0:*", "test0", false),
            ("t[!a-d]st?", "test0", true),
            ("t[a-d]st?", "test0", false),
            ("*0", "test0", true),
            ("t[e", "te", false),
            ("[]]", "]", true),
        ] {
            assert_eq!(
                glob(pattern.as_bytes(), text.as_bytes()),
                matches,
                "{pattern} {text}"
            );
        }
    }
}
