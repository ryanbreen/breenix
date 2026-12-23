//! nameif(8): name network interfaces after their hardware addresses.
//!
//! nameif takes pairs of an interface name and a MAC address from its
//! operands, or from a configuration file (/etc/mactab by default), one pair
//! per line with `#` starting a comment. It lists the interfaces in
//! /proc/net/dev, reads each one's hardware address with SIOCGIFHWADDR, and
//! renames each whose address matches a pair with SIOCSIFNAME
//! (netdevice(7)). The kernel renames only an interface that is down.
//!
//! The parsing, the matching, and the messages follow the reference as
//! observed (see the suite's README): its diagnostics carry no program name.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "nameif";
const USAGE: &str = "usage: nameif [-c configurationfile] [-s] {ifname macaddress}\n";
const MACTAB: &str = "/etc/mactab";
/// netdevice(7): an interface name holds at most 15 bytes and a NUL.
const IFNAMSIZ: usize = 16;
const SIOCSIFNAME: u32 = 0x8923;
const SIOCGIFHWADDR: u32 = 0x8927;

/// What nameif asks of the system.
pub trait System {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// The hardware address of an interface (SIOCGIFHWADDR's sa_data).
    fn hardware_address(&mut self, name: &[u8]) -> io::Result<[u8; 14]>;
    fn rename(&mut self, old: &[u8], new: &[u8]) -> io::Result<()>;
    /// Report through syslog(3), for -s.
    fn syslog(&mut self, message: &str);
}

pub struct Host;

fn ifreq(name: &[u8]) -> [u8; bu_sys::netcfg::IFREQ] {
    let mut buffer = [0; bu_sys::netcfg::IFREQ];
    let length = name.len().min(IFNAMSIZ - 1);
    buffer[..length].copy_from_slice(&name[..length]);
    buffer
}

impl System for Host {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn hardware_address(&mut self, name: &[u8]) -> io::Result<[u8; 14]> {
        let mut request = ifreq(name);
        bu_sys::netcfg::interface(SIOCGIFHWADDR, &mut request)?;
        // The sockaddr's family is at 16, its data at 18.
        Ok(request[18..32].try_into().expect("fourteen bytes"))
    }
    fn rename(&mut self, old: &[u8], new: &[u8]) -> io::Result<()> {
        let mut request = ifreq(old);
        let length = new.len().min(IFNAMSIZ - 1);
        request[IFNAMSIZ..IFNAMSIZ + length].copy_from_slice(&new[..length]);
        bu_sys::netcfg::interface(SIOCSIFNAME, &mut request)
    }
    fn syslog(&mut self, message: &str) {
        // daemon.err
        let _ = bu_syslog::local(3 * 8 + 3, NAME.as_bytes(), message.as_bytes());
    }
}

/// Where diagnostics go: standard error, or syslog with -s.
struct Report<'a> {
    syslog: bool,
    err: &'a mut dyn Write,
}

impl Report<'_> {
    fn say(&mut self, system: &mut dyn System, message: &str) {
        if self.syslog {
            system.syslog(message.trim_end_matches('\n'));
        } else {
            let _ = self.err.write_all(message.as_bytes());
        }
    }
}

/// A MAC address as the reference reads one: up to six numbers in
/// hexadecimal, each at most 255 and as strtoul(3) reads it (leading blanks,
/// a sign, and a 0x prefix allowed), each followed by any one separator.
/// Only the bytes given are compared.
fn parse_mac(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut at = 0;
    while bytes.len() < 6 {
        let mut i = at;
        while text.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
        let negative = text.get(i) == Some(&b'-');
        if matches!(text.get(i), Some(b'-' | b'+')) {
            i += 1;
        }
        if text.get(i) == Some(&b'0')
            && matches!(text.get(i + 1), Some(b'x' | b'X'))
            && text.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            i += 2;
        }
        let start = i;
        let mut value: u64 = 0;
        while let Some(digit) = text.get(i).and_then(|&b| (b as char).to_digit(16)) {
            value = value.saturating_mul(16).saturating_add(u64::from(digit));
            i += 1;
        }
        // A negative number wraps far above 255.
        if i == start || value > 255 || (negative && value != 0) {
            return None;
        }
        bytes.push(value as u8);
        if i >= text.len() {
            break;
        }
        at = i + 1;
    }
    Some(bytes)
}

/// One name and the address it belongs to.
struct Entry {
    name: Vec<u8>,
    mac: Vec<u8>,
    found: bool,
}

/// The configuration file's entries, or the message that stops nameif.
fn configuration(text: &[u8]) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    // The reference numbers entry lines only: blank and comment lines
    // do not count.
    let mut number = 0;
    for raw in text.split_inclusive(|&b| b == b'\n') {
        let line = raw.split(|&b| b == b'#').next().unwrap_or_default();
        let mut words = line.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty());
        let Some(name) = words.next() else { continue };
        number += 1;
        if name.len() >= IFNAMSIZ {
            return Err(format!("interface name too long at {}\n", String::from_utf8_lossy(raw)));
        }
        let mac = words.next().and_then(parse_mac);
        let Some(mac) = mac else {
            return Err(format!("cannot parse MAC `' at line {number}\n"));
        };
        entries.push(Entry { name: name.to_vec(), mac, found: false });
    }
    Ok(entries)
}

/// The interfaces /proc/net/dev lists, in its order.
fn interfaces(text: &[u8]) -> Vec<Vec<u8>> {
    text.split(|&b| b == b'\n')
        .skip(2)
        .filter_map(|line| {
            let colon = line.iter().position(|&b| b == b':')?;
            let name = line[..colon].trim_ascii();
            (!name.is_empty()).then(|| name.to_vec())
        })
        .collect()
}

pub fn run(args: &[OsString], system: &mut dyn System, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    // The conventions' long forms, which the reference lacks, come before
    // getopt(3)'s reading of the rest: help on standard output, and the
    // version, each with status 0.
    let mut words = args.iter().map(|a| a.as_bytes());
    while let Some(arg) = words.next() {
        if arg == b"--" {
            break;
        }
        // A word that ends with -c's letter takes the next as the file.
        if arg.len() > 1 && arg[0] == b'-' && arg[1] != b'-' {
            if arg[1..].iter().position(|&b| b == b'c') == Some(arg.len() - 2) {
                words.next();
            }
            continue;
        }
        if arg == b"--help" {
            let _ = out.write_all(USAGE.as_bytes());
            return 0;
        }
        if arg == b"--version" {
            let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
            return 0;
        }
    }
    // getopt(3) with "c:s": options may follow operands, and -- ends them.
    let (mut file, mut syslog, mut operands) = (None::<PathBuf>, false, Vec::new());
    let mut iter = args.iter();
    let mut options = true;
    while let Some(arg) = iter.next() {
        let bytes = arg.as_bytes();
        if !options || bytes.len() < 2 || bytes[0] != b'-' {
            operands.push(arg.clone());
            continue;
        }
        if bytes == b"--" {
            options = false;
            continue;
        }
        for (at, &letter) in bytes[1..].iter().enumerate() {
            match letter {
                b's' => syslog = true,
                b'c' => {
                    let rest = &bytes[2 + at..];
                    let value = if rest.is_empty() {
                        match iter.next() {
                            Some(value) => value.clone(),
                            None => {
                                let _ = write!(err, "{NAME}: option requires an argument -- 'c'\n{USAGE}");
                                return 0;
                            }
                        }
                    } else {
                        OsString::from(std::ffi::OsStr::from_bytes(rest))
                    };
                    file = Some(PathBuf::from(value));
                    break;
                }
                other => {
                    let _ = write!(err, "{NAME}: invalid option -- '{}'\n{USAGE}", other as char);
                    return 0;
                }
            }
        }
    }
    if operands.len() % 2 == 1 {
        let _ = err.write_all(USAGE.as_bytes());
        return 0;
    }
    let mut report = Report { syslog, err };
    let mut entries = Vec::new();
    // getopt(3) moves the options first, so an operand's argument number
    // counts every option word before it.
    let first = args.len() - operands.len() + 1;
    for (pair, at) in operands.chunks(2).zip((first..).step_by(2)) {
        let (name, index, mac) = (pair[0].as_bytes(), at + 1, pair[1].as_bytes());
        if name.len() >= IFNAMSIZ {
            let message = format!("interface name `{}' too long\n", String::from_utf8_lossy(name));
            report.say(system, &message);
            return 1;
        }
        let Some(address) = parse_mac(mac) else {
            let shown = mac.split(|&b| b == b':').next().unwrap_or_default();
            let message = format!("cannot parse MAC `{}' at argument {index}\n", String::from_utf8_lossy(shown));
            report.say(system, &message);
            return 1;
        };
        entries.push(Entry { name: name.to_vec(), mac: address, found: false });
    }
    if file.is_some() || entries.is_empty() {
        let path = file.unwrap_or_else(|| PathBuf::from(MACTAB));
        let parsed = system.read(&path).map_err(|e| {
            format!("opening configuration file {}: {}\n", path.display(), bu_diag::file_error(&e))
        });
        match parsed.and_then(|text| configuration(&text)) {
            Ok(more) => entries.extend(more),
            Err(message) => {
                report.say(system, &message);
                return 1;
            }
        }
    }
    // The reference keeps its entries last first: a later entry for the same
    // address wins, and unmatched entries are reported last first.
    entries.reverse();
    let list = system.read(Path::new("/proc/net/dev")).unwrap_or_default();
    for interface in interfaces(&list) {
        let Ok(address) = system.hardware_address(&interface) else { continue };
        let Some(entry) = entries.iter_mut().find(|e| address.starts_with(&e.mac)) else { continue };
        entry.found = true;
        if entry.name == interface {
            continue;
        }
        if let Err(e) = system.rename(&interface, &entry.name) {
            let message = format!(
                "cannot change name of {} to {}: {}\n",
                String::from_utf8_lossy(&interface),
                String::from_utf8_lossy(&entry.name),
                bu_diag::file_error(&e)
            );
            report.say(system, &message);
            return 1;
        }
    }
    let mut status = 0;
    for entry in entries.iter().filter(|e| !e.found) {
        let message = format!("interface '{}' not found\n", String::from_utf8_lossy(&entry.name));
        report.say(system, &message);
        status = 1;
    }
    status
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
