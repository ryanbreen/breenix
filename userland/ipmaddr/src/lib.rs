//! ipmaddr(8): show and change an interface's multicast addresses.
//!
//! `show` reads the kernel's tables: /proc/net/dev_mcast for link-layer
//! groups, /proc/net/igmp for IPv4 groups, and /proc/net/igmp6 for IPv6
//! groups (proc(5)); a table the kernel lacks is skipped. `add` and `del`
//! send SIOCADDMULTI and SIOCDELMULTI (netdevice(7)) with a link-layer
//! address.
//!
//! The grammar, the output, and the diagnostics follow the reference as
//! observed (see the suite's README): its errors carry no program name, and
//! a usage mistake exits with status 3.
#![forbid(unsafe_code)]
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const NAME: &str = "ipmaddr";
const USAGE: &str = "Usage: ipmaddr [ add | del ] MULTIADDR dev STRING
       ipmaddr show [ dev STRING ] [ ipv4 | ipv6 | link | all ]
       ipmaddr -V | -version
";
const USAGE_STATUS: u8 = 3;
/// netdevice(7): an interface name holds at most 15 bytes and a NUL.
const IFNAMSIZ: usize = 16;
const SIOCADDMULTI: u32 = 0x8931;
const SIOCDELMULTI: u32 = 0x8932;

/// What ipmaddr asks of the system.
pub trait System {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// Join (`add`) or leave a link-layer group on an interface.
    fn multicast(&mut self, add: bool, interface: &[u8], address: &[u8]) -> io::Result<()>;
}

pub struct Host;

impl System for Host {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn multicast(&mut self, add: bool, interface: &[u8], address: &[u8]) -> io::Result<()> {
        let mut request = [0; bu_sys::netcfg::IFREQ];
        let length = interface.len().min(IFNAMSIZ - 1);
        request[..length].copy_from_slice(&interface[..length]);
        // The sockaddr at 16 has family 0 (AF_UNSPEC) and 14 bytes of data.
        let length = address.len().min(14);
        request[18..18 + length].copy_from_slice(&address[..length]);
        bu_sys::netcfg::interface(if add { SIOCADDMULTI } else { SIOCDELMULTI }, &mut request)
    }
}

/// `word` is a prefix of `whole`, as the reference matches its keywords.
fn matches(word: &[u8], whole: &str) -> bool {
    whole.as_bytes().starts_with(word)
}

/// A link-layer address as the reference reads one: pairs of hexadecimal
/// digits, colons anywhere skipped. A pair's first character must be a
/// digit; a lone digit at the end is a mistake.
fn parse_address(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut at = 0;
    while at < text.len() {
        if text[at] == b':' {
            at += 1;
            continue;
        }
        let high = (text[at] as char).to_digit(16)?;
        let low = (*text.get(at + 1)? as char).to_digit(16);
        bytes.push(match low {
            Some(low) => (high * 16 + low) as u8,
            None => high as u8,
        });
        at += 2;
    }
    Some(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    All,
    Link,
    Inet,
    Inet6,
}

/// A reader of one of the kernel's tables.
type Parser = fn(&[u8], &mut Groups);

/// The groups of each interface, by index and name, in table order.
type Groups = BTreeMap<(i64, Vec<u8>), Vec<String>>;

fn suffix(users: i64, fixed: bool) -> String {
    let mut text = String::new();
    if users > 1 {
        text.push_str(&format!(" users {users}"));
    }
    if fixed {
        text.push_str(" static");
    }
    text
}

fn decimal(word: &[u8]) -> Option<i64> {
    std::str::from_utf8(word).ok()?.parse().ok()
}

/// /proc/net/dev_mcast: index, name, users, static, address in hexadecimal.
fn link_groups(text: &[u8], groups: &mut Groups) {
    for line in text.split(|&b| b == b'\n') {
        let words: Vec<&[u8]> = line.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).collect();
        let [index, name, users, fixed, address, ..] = words[..] else { continue };
        let (Some(index), Some(users), Some(fixed)) = (decimal(index), decimal(users), decimal(fixed)) else { continue };
        let pairs: Vec<String> = address
            .chunks(2)
            .map(|pair| String::from_utf8_lossy(pair).to_ascii_lowercase())
            .collect();
        let entry = format!("\tlink  {}{}", pairs.join(":"), suffix(users, fixed != 0));
        groups.entry((index, name.to_vec())).or_default().push(entry);
    }
}

/// /proc/net/igmp: an interface line ("index name : count querier"), then
/// its groups, each indented, as a 32-bit word in the kernel's byte order
/// followed by the users.
fn inet_groups(text: &[u8], groups: &mut Groups) {
    let mut current = None;
    for line in text.split(|&b| b == b'\n').skip(1) {
        let words: Vec<&[u8]> = line.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).collect();
        if words.is_empty() {
            continue;
        }
        if !line[0].is_ascii_whitespace() {
            current = decimal(words[0]).zip(words.get(1).map(|n| n.to_vec()));
            continue;
        }
        let (Some(key), [group, users, ..]) = (&current, &words[..]) else { continue };
        let Some(word) = std::str::from_utf8(group).ok().and_then(|g| u32::from_str_radix(g, 16).ok()) else {
            continue;
        };
        let address = std::net::Ipv4Addr::from(word.to_ne_bytes());
        let entry = format!("\tinet  {address}{}", suffix(decimal(users).unwrap_or(0), false));
        groups.entry(key.clone()).or_default().push(entry);
    }
}

/// /proc/net/igmp6: index, name, address in 32 hexadecimal digits, users.
fn inet6_groups(text: &[u8], groups: &mut Groups) {
    for line in text.split(|&b| b == b'\n') {
        let words: Vec<&[u8]> = line.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).collect();
        let [index, name, address, users, ..] = words[..] else { continue };
        let Some(index) = decimal(index) else { continue };
        let Some(value) = std::str::from_utf8(address).ok().filter(|a| a.len() == 32).and_then(|a| u128::from_str_radix(a, 16).ok())
        else {
            continue;
        };
        let address = std::net::Ipv6Addr::from(value);
        let entry = format!("\tinet6 {address}{}", suffix(decimal(users).unwrap_or(0), false));
        groups.entry((index, name.to_vec())).or_default().push(entry);
    }
}

fn show(words: &[OsString], system: &dyn System, out: &mut dyn Write) -> Result<(), ()> {
    let (mut family, mut device) = (Family::All, None::<Vec<u8>>);
    let mut words = words.iter().map(|w| w.as_bytes());
    while let Some(word) = words.next() {
        let name = match word {
            b"dev" => words.next().ok_or(())?,
            b"ipv4" => {
                family = Family::Inet;
                continue;
            }
            b"ipv6" => {
                family = Family::Inet6;
                continue;
            }
            b"link" => {
                family = Family::Link;
                continue;
            }
            b"all" => {
                family = Family::All;
                continue;
            }
            other => other,
        };
        if name.len() >= IFNAMSIZ {
            return Err(());
        }
        device = Some(name.to_vec());
    }
    let mut groups = Groups::new();
    let tables: [(Family, &str, Parser); 3] = [
        (Family::Link, "/proc/net/dev_mcast", link_groups),
        (Family::Inet, "/proc/net/igmp", inet_groups),
        (Family::Inet6, "/proc/net/igmp6", inet6_groups),
    ];
    for (kind, path, parse) in tables {
        if family == Family::All || family == kind {
            if let Ok(text) = system.read(Path::new(path)) {
                parse(&text, &mut groups);
            }
        }
    }
    for ((index, name), entries) in groups {
        if device.as_ref().is_some_and(|d| *d != name) {
            continue;
        }
        let _ = write!(out, "{index}:\t");
        let _ = out.write_all(&name);
        let _ = out.write_all(b"\n");
        for entry in entries {
            let _ = writeln!(out, "{entry}");
        }
    }
    Ok(())
}

pub fn run(args: &[OsString], system: &mut dyn System, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let usage = |err: &mut dyn Write| {
        let _ = err.write_all(USAGE.as_bytes());
        USAGE_STATUS
    };
    let mut args = args;
    while let Some(option) = args.first().map(|a| a.as_bytes()).filter(|a| a.len() > 1 && a[0] == b'-') {
        if matches(option, "-V") || matches(option, "--version") {
            let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
            return 0;
        }
        if matches(option, "-h") || matches(option, "--help") {
            let _ = out.write_all(USAGE.as_bytes());
            return 0;
        }
        // -stats: the reference takes it and shows nothing more.
        if !matches(option, "-stats") {
            return usage(err);
        }
        args = &args[1..];
    }
    let Some((command, rest)) = args.split_first() else {
        let _ = show(&[], system, out);
        return 0;
    };
    let command = command.as_bytes();
    let add = matches(command, "add");
    if add || matches(command, "delete") {
        let [address, dev, interface] = rest else { return usage(err) };
        if dev.as_bytes() != b"dev" {
            return usage(err);
        }
        let Some(address) = parse_address(address.as_bytes()) else { return usage(err) };
        return match system.multicast(add, interface.as_bytes(), &address) {
            Ok(()) => 0,
            Err(e) => {
                let _ = writeln!(err, "ioctl: {}", bu_diag::file_error(&e));
                1
            }
        };
    }
    if matches(command, "show") || matches(command, "lst") || matches(command, "list") {
        return match show(rest, system, out) {
            Ok(()) => 0,
            Err(()) => usage(err),
        };
    }
    usage(err)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut Host, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
