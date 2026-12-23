//! iptunnel(8): add, change, delete, and show IPv4 tunnels.
//!
//! A tunnel is an interface that wraps packets in IPv4: ipip (IP in IP), gre
//! (RFC 2784 and RFC 2890), or sit (IPv6 in IPv4). Each driver has a base
//! device (tunl0, gre0, or sit0), which takes the request for a new tunnel.
//! The words, the output, and the messages are net-tools 2.10's, observed as
//! a black box (tools/bcapture/linux.Dockerfile). As there, a message carries
//! no program name.
#![forbid(unsafe_code)]
use bu_sys::tunnel::{Change, Tunnel, CHECKSUM, KEY, SEQUENCE};
use std::{
    ffi::OsString,
    io::{self, Write},
    net::Ipv4Addr,
    process::ExitCode,
};

const NAME: &str = "iptunnel";

const USAGE: &str = "\
Usage: iptunnel { add | change | del | show } [ NAME ]
          [ mode { ipip | gre | sit } ] [ remote ADDR ] [ local ADDR ]
          [ [i|o]seq ] [ [i|o]key KEY ] [ [i|o]csum ]
          [ ttl TTL ] [ tos TOS ] [ nopmtudisc ] [ dev PHYS_DEV ]
       iptunnel -V | --version

Where: NAME := STRING
       ADDR := { IP_ADDRESS | any }
       TOS  := { NUMBER | inherit }
       TTL  := { 1..255 | inherit }
       KEY  := { DOTTED_QUAD | NUMBER }
";

/// The exit statuses: a usage error, a refused address, and any other failure.
const BAD_USAGE: u8 = 3;
const BAD_ADDRESS: u8 = 1;
const FAILED: u8 = 255;

/// A mode with its IP protocol number, its base device, and the text `show`
/// prints for it.
struct Mode {
    name: &'static str,
    protocol: u8,
    base: &'static str,
    shown: &'static str,
}
const GRE: u8 = 47;
const MODES: [Mode; 3] = [
    Mode { name: "ipip", protocol: 4, base: "tunl0", shown: "ip" },
    Mode { name: "gre", protocol: GRE, base: "gre0", shown: "gre" },
    Mode { name: "sit", protocol: 41, base: "sit0", shown: "ipv6" },
];

/// What the command asks of the kernel.
pub trait Kernel {
    /// The table of interfaces and their counters: /proc/net/dev.
    fn interfaces(&mut self) -> io::Result<Vec<u8>>;
    /// An interface's hardware type: SIOCGIFHWADDR.
    fn kind(&mut self, name: &str) -> io::Result<u16>;
    fn index(&mut self, name: &str) -> io::Result<u32>;
    fn name(&mut self, index: u32) -> io::Result<String>;
    fn get(&mut self, device: &str) -> io::Result<Tunnel>;
    fn change(&mut self, device: &str, tunnel: &Tunnel, change: Change) -> io::Result<()>;
}

struct System;

/// One netdevice(7) request that names an interface.
fn interface(name: &str, request: u32) -> io::Result<[u8; bu_sys::netcfg::IFREQ]> {
    let mut record = [0; bu_sys::netcfg::IFREQ];
    let len = name.len().min(LONGEST_NAME);
    record[..len].copy_from_slice(&name.as_bytes()[..len]);
    bu_sys::netcfg::interface(request, &mut record)?;
    Ok(record)
}

impl Kernel for System {
    fn interfaces(&mut self) -> io::Result<Vec<u8>> {
        std::fs::read("/proc/net/dev")
    }
    fn kind(&mut self, name: &str) -> io::Result<u16> {
        const SIOCGIFHWADDR: u32 = 0x8927;
        interface(name, SIOCGIFHWADDR).map(|record| u16::from_ne_bytes([record[16], record[17]]))
    }
    fn index(&mut self, name: &str) -> io::Result<u32> {
        const SIOCGIFINDEX: u32 = 0x8933;
        interface(name, SIOCGIFINDEX).map(|r| u32::from_ne_bytes([r[16], r[17], r[18], r[19]]))
    }
    fn name(&mut self, index: u32) -> io::Result<String> {
        const SIOCGIFNAME: u32 = 0x8910;
        let mut record = [0; bu_sys::netcfg::IFREQ];
        record[16..20].copy_from_slice(&index.to_ne_bytes());
        bu_sys::netcfg::interface(SIOCGIFNAME, &mut record)?;
        let end = record[..16].iter().position(|&b| b == 0).unwrap_or(16);
        Ok(String::from_utf8_lossy(&record[..end]).into_owned())
    }
    fn get(&mut self, device: &str) -> io::Result<Tunnel> {
        bu_sys::tunnel::get(device)
    }
    fn change(&mut self, device: &str, tunnel: &Tunnel, change: Change) -> io::Result<()> {
        bu_sys::tunnel::change(device, tunnel, change)
    }
}

/// netdevice(7): an interface name holds at most 15 bytes and a NUL.
const LONGEST_NAME: usize = 15;

enum Failure {
    Usage,
    /// A message and the exit status after it.
    Message(String, u8),
}
impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Message(format!("ioctl: {}", reason(&error)), FAILED)
    }
}

/// EOPNOTSUPP reads as Linux's C library has it on every host.
fn reason(error: &io::Error) -> String {
    bu_diag::file_error(error)
}

fn message<T>(text: &str) -> Result<T, Failure> {
    Err(Failure::Message(text.into(), FAILED))
}

/// A number as strtoul(3) reads one in base 0, up to `max`.
fn number(text: &str, max: u32) -> Result<u32, Failure> {
    let (digits, radix) = match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => (&text[2..], 16),
        [b'0', _, ..] => (&text[1..], 8),
        _ => (text, 10),
    };
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Failure::Usage);
    }
    u32::from_str_radix(digits, radix).ok().filter(|n| *n <= max).ok_or(Failure::Usage)
}

/// An IPv4 address, or `any`. Fewer than four parts fill it from the left, so
/// 127.1 is 127.1.0.0.
fn address(text: &str) -> Result<Ipv4Addr, Failure> {
    let bad = || Failure::Message(format!("ip: {text} is invalid IPv4 address"), BAD_ADDRESS);
    if text == "any" {
        return Ok(Ipv4Addr::UNSPECIFIED);
    }
    let mut octets = [0; 4];
    let mut places = octets.iter_mut();
    for part in text.split('.') {
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        let value = part.parse::<u8>().ok().filter(|_| digits);
        *places.next().ok_or_else(bad)? = value.ok_or_else(bad)?;
    }
    Ok(octets.into())
}

/// A GRE key: a number, or four bytes written as an address.
fn key(text: &str) -> Result<u32, Failure> {
    if text.contains('.') {
        return address(text).map(u32::from);
    }
    number(text, u32::MAX)
}

/// The settings a command line gives. Each is absent until it is given.
#[derive(Default)]
struct Settings {
    name: Option<String>,
    mode: Option<&'static Mode>,
    remote: Option<Ipv4Addr>,
    local: Option<Ipv4Addr>,
    device: Option<String>,
    in_key: Option<u32>,
    out_key: Option<u32>,
    in_flags: u16,
    out_flags: u16,
    ttl: Option<u8>,
    tos: Option<u8>,
    no_discovery: bool,
}

impl Settings {
    fn parse(words: &[String]) -> Result<Self, Failure> {
        let mut given = Self::default();
        let mut words = words.iter();
        while let Some(word) = words.next() {
            let mut value = || words.next().map(String::as_str).ok_or(Failure::Usage);
            match word.as_str() {
                // A second mode is an error, but any other word may repeat.
                "mode" if given.mode.is_some() => return Err(Failure::Usage),
                "mode" => {
                    let name = value()?;
                    given.mode = Some(MODES.iter().find(|mode| mode.name == name).ok_or(Failure::Usage)?);
                }
                "remote" => given.remote = Some(address(value()?)?),
                "local" => given.local = Some(address(value()?)?),
                "dev" => given.device = Some(value()?.into()),
                "key" => {
                    let key = key(value()?)?;
                    (given.in_key, given.out_key) = (Some(key), Some(key));
                }
                "ikey" => given.in_key = Some(key(value()?)?),
                "okey" => given.out_key = Some(key(value()?)?),
                "seq" => {
                    given.in_flags |= SEQUENCE;
                    given.out_flags |= SEQUENCE;
                }
                "iseq" => given.in_flags |= SEQUENCE,
                "oseq" => given.out_flags |= SEQUENCE,
                "csum" => {
                    given.in_flags |= CHECKSUM;
                    given.out_flags |= CHECKSUM;
                }
                "icsum" => given.in_flags |= CHECKSUM,
                "ocsum" => given.out_flags |= CHECKSUM,
                "ttl" => {
                    let value = value()?;
                    given.ttl = Some(if value == "inherit" { 0 } else { number(value, 255)? as u8 });
                }
                "tos" => {
                    let value = value()?;
                    given.tos = Some(if value == "inherit" { INHERIT } else { number(value, 255)? as u8 });
                }
                "nopmtudisc" => given.no_discovery = true,
                _ if given.name.is_none() => given.name = Some(word.clone()),
                _ => return Err(Failure::Usage),
            }
        }
        // A tunnel named for its mode needs no mode word.
        if given.mode.is_none() {
            let name = given.name.as_deref().unwrap_or_default();
            given.mode = MODES.iter().find(|mode| name.starts_with(mode.name));
        }
        Ok(given)
    }

    /// The interface a request about an existing tunnel goes to.
    fn target(&self) -> &str {
        match (&self.name, self.mode) {
            (Some(name), _) => name,
            (None, Some(mode)) => mode.base,
            (None, None) => "",
        }
    }

    /// Put the settings that were given into `tunnel`.
    fn apply(&self, tunnel: &mut Tunnel, kernel: &mut dyn Kernel) -> Result<(), Failure> {
        if let Some(key) = self.in_key {
            tunnel.in_key = key;
            tunnel.in_flags |= KEY;
        }
        if let Some(key) = self.out_key {
            tunnel.out_key = key;
            tunnel.out_flags |= KEY;
        }
        tunnel.in_flags |= self.in_flags;
        tunnel.out_flags |= self.out_flags;
        tunnel.remote = self.remote.unwrap_or(tunnel.remote);
        tunnel.local = self.local.unwrap_or(tunnel.local);
        tunnel.tos = self.tos.unwrap_or(tunnel.tos);
        tunnel.ttl = self.ttl.unwrap_or(tunnel.ttl);
        if (tunnel.in_flags | tunnel.out_flags) & KEY != 0 && tunnel.protocol != GRE {
            return message("Keys are not allowed with ipip and sit.");
        }
        if let Some(device) = &self.device {
            tunnel.link = kernel.index(device)?;
        }
        if tunnel.remote.is_multicast() {
            if tunnel.protocol == GRE {
                // A multicast tunnel without a key uses its group as the key.
                let group = u32::from(tunnel.remote);
                if tunnel.in_flags & KEY == 0 {
                    (tunnel.in_key, tunnel.in_flags) = (group, tunnel.in_flags | KEY);
                }
                if tunnel.out_flags & KEY == 0 {
                    (tunnel.out_key, tunnel.out_flags) = (group, tunnel.out_flags | KEY);
                }
            }
            if tunnel.local.is_unspecified() {
                return message("Broadcast tunnel requires a source address.");
            }
        }
        if self.no_discovery {
            if tunnel.ttl != 0 {
                return message("ttl != 0 and noptmudisc are incompatible");
            }
            tunnel.dont_fragment = false;
        } else if self.ttl.is_some_and(|ttl| ttl != 0) {
            tunnel.dont_fragment = true;
        }
        Ok(())
    }
}

/// A type of service of 1 stands for the one of the packet inside.
const INHERIT: u8 = 1;

/// Refuse an interface that is no tunnel: its driver may give the private
/// requests another meaning.
fn require_tunnel(kernel: &mut dyn Kernel, device: &str) -> Result<(), Failure> {
    if is_tunnel(kernel.kind(device)?) {
        Ok(())
    } else {
        // EOPNOTSUPP, as Linux answers for such an interface.
        message("ioctl: Operation not supported")
    }
}

/// ARPHRD_TUNNEL, ARPHRD_SIT, and ARPHRD_IPGRE of the rust-lang libc crate.
fn is_tunnel(kind: u16) -> bool {
    matches!(kind, 768 | 776 | 778)
}

fn add(given: &Settings, kernel: &mut dyn Kernel) -> Result<(), Failure> {
    let mode = known_mode(given)?;
    let name = given.name.as_deref().unwrap_or_default();
    if name.len() > LONGEST_NAME {
        return message(&format!("{name}: a tunnel name has at most {LONGEST_NAME} bytes"));
    }
    let mut tunnel = Tunnel { dont_fragment: true, ..Tunnel::new(name, mode.protocol) };
    given.apply(&mut tunnel, kernel)?;
    kernel.change(mode.base, &tunnel, Change::Add)?;
    Ok(())
}

/// Change the tunnel of this name, keeping what is not given.
fn change(given: &Settings, kernel: &mut dyn Kernel) -> Result<(), Failure> {
    let mode = known_mode(given)?;
    let device = given.target();
    require_tunnel(kernel, device)?;
    let mut tunnel = kernel.get(device)?;
    tunnel.protocol = mode.protocol;
    given.apply(&mut tunnel, kernel)?;
    kernel.change(device, &tunnel, Change::Change)?;
    Ok(())
}

fn known_mode(given: &Settings) -> Result<&'static Mode, Failure> {
    match given.mode {
        Some(mode) => Ok(mode),
        None => message("cannot determine tunnel mode (ipip, gre or sit)"),
    }
}

fn delete(given: &Settings, kernel: &mut dyn Kernel) -> Result<(), Failure> {
    let device = given.target();
    require_tunnel(kernel, device)?;
    let mut tunnel = Tunnel::new(device, given.mode.map_or(0, |mode| mode.protocol));
    given.apply(&mut tunnel, kernel)?;
    kernel.change(device, &tunnel, Change::Delete)?;
    Ok(())
}

/// Show one tunnel, or every one that has the addresses, device, and keys
/// given. The other settings select nothing. As in the reference, a mode picks
/// one tunnel, the named one or else the mode's base device, and nothing else
/// given then selects. A device that is given must exist all the same.
fn show(given: &Settings, counters: bool, kernel: &mut dyn Kernel, out: &mut dyn Write) -> Result<(), Failure> {
    let link = given.device.as_deref().map(|device| kernel.index(device)).transpose()?;
    if given.mode.is_some() {
        let device = given.target();
        require_tunnel(kernel, device)?;
        let tunnel = kernel.get(device)?;
        let text = describe(&tunnel, kernel);
        let table = if counters { kernel.interfaces()? } else { Vec::new() };
        let row = rows(&table).find(|(name, _)| *name == device).map(|(_, fields)| fields);
        return print(out, &text, row.as_deref());
    }
    let table = kernel.interfaces()?;
    let any = Ipv4Addr::UNSPECIFIED;
    for (name, fields) in rows(&table) {
        if given.name.as_deref().is_some_and(|wanted| wanted != name) || !kernel.kind(name).is_ok_and(is_tunnel) {
            continue;
        }
        // An interface can go away between the table and the request.
        let Ok(tunnel) = kernel.get(name) else { continue };
        let matches = given.remote.is_none_or(|address| address == any || address == tunnel.remote)
            && given.local.is_none_or(|address| address == any || address == tunnel.local)
            && link.is_none_or(|link| link == tunnel.link)
            && given.in_key.is_none_or(|key| tunnel.in_flags & KEY != 0 && key == tunnel.in_key)
            && given.out_key.is_none_or(|key| tunnel.out_flags & KEY != 0 && key == tunnel.out_key);
        if matches {
            let text = describe(&tunnel, kernel);
            print(out, &text, counters.then_some(fields.as_slice()))?;
        }
    }
    Ok(())
}

/// The interfaces of /proc/net/dev with their counters (proc_pid_net(5)):
/// two heading lines, then `NAME: ` and sixteen numbers on each line.
fn rows(table: &[u8]) -> impl Iterator<Item = (&str, Vec<u64>)> {
    table.split(|&b| b == b'\n').skip(2).filter_map(|line| {
        let (name, rest) = std::str::from_utf8(line).ok()?.split_once(':')?;
        Some((name.trim(), rest.split_whitespace().map(|field| field.parse().unwrap_or(0)).collect()))
    })
}

/// The lines `show` prints for a tunnel.
fn describe(tunnel: &Tunnel, kernel: &mut dyn Kernel) -> String {
    let shown = MODES.iter().find(|mode| mode.protocol == tunnel.protocol).map_or("unknown", |mode| mode.shown);
    let address = |address: Ipv4Addr| if address.is_unspecified() { "any".into() } else { address.to_string() };
    let mut text =
        format!("{}: {shown}/ip  remote {}  local {} ", tunnel.name, address(tunnel.remote), address(tunnel.local));
    if tunnel.link != 0 {
        let device = kernel.name(tunnel.link).unwrap_or_else(|_| format!("if{}", tunnel.link));
        text += &format!(" dev {device} ");
    }
    text += &match tunnel.ttl {
        0 => " ttl inherit ".into(),
        ttl => format!(" ttl {ttl} "),
    };
    if tunnel.tos != 0 {
        text += " tos";
        if tunnel.tos & INHERIT != 0 {
            text += " inherit";
        }
        let rest = tunnel.tos & !INHERIT;
        if rest != 0 {
            text += &format!("{}{rest:02x} ", if tunnel.tos & INHERIT != 0 { "/" } else { " " });
        }
    }
    if !tunnel.dont_fragment {
        text += " nopmtudisc";
    }
    let quad = |key: u32| Ipv4Addr::from(key);
    let both = tunnel.in_flags & tunnel.out_flags & KEY != 0;
    if both && tunnel.in_key == tunnel.out_key {
        text += &format!(" key {}", quad(tunnel.in_key));
    } else {
        for (flags, key, name) in [(tunnel.in_flags, tunnel.in_key, "ikey"), (tunnel.out_flags, tunnel.out_key, "okey")] {
            if flags & KEY != 0 {
                text += &format!(" {name} {} ", quad(key));
            }
        }
    }
    text.push('\n');
    for (flags, flag, line) in [
        (tunnel.in_flags, SEQUENCE, "  Drop packets out of sequence.\n"),
        (tunnel.in_flags, CHECKSUM, "  Checksum in received packet is required.\n"),
        (tunnel.out_flags, SEQUENCE, "  Sequence packets on output.\n"),
        (tunnel.out_flags, CHECKSUM, "  Checksum output packets.\n"),
    ] {
        if flags & flag != 0 {
            text += line;
        }
    }
    text
}

fn print(out: &mut dyn Write, text: &str, counters: Option<&[u64]>) -> Result<(), Failure> {
    let mut text = text.to_owned();
    if let Some(fields) = counters {
        // The receiving half is bytes, packets, errors, drops, fifo, frame,
        // compressed, and multicast; the sending half has collisions and
        // carrier in the last places. GRE counts packets out of sequence
        // under fifo, and local loops under collisions.
        let at = |i: usize| fields.get(i).copied().unwrap_or(0);
        text += "RX: Packets    Bytes        Errors CsumErrs OutOfSeq Mcasts\n";
        text += &format!(
            "    {:<10} {:<12} {:<6} {:<8} {:<8} {:<8}\n",
            at(1), at(0), at(2), at(5), at(4), at(7)
        );
        text += "TX: Packets    Bytes        Errors DeadLoop NoRoute  NoBufs\n";
        text += &format!(
            "    {:<10} {:<12} {:<6} {:<8} {:<8} {:<6}\n\n",
            at(9), at(8), at(10), at(13), at(14), at(11)
        );
    }
    out.write_all(text.as_bytes())
        .map_err(|e| Failure::Message(format!("write error: {}", bu_diag::file_error(&e)), BAD_ADDRESS))
}

/// Whether `word` is the start of one of these command names.
fn starts(word: &str, names: &[&str]) -> bool {
    !word.is_empty() && names.iter().any(|name| name.starts_with(word))
}

fn act(args: &[String], kernel: &mut dyn Kernel, out: &mut dyn Write) -> Result<(), Failure> {
    let mut counters = false;
    let mut args = args;
    while let Some((option, rest)) = args.split_first().filter(|(word, _)| word.starts_with('-')) {
        args = rest;
        match option.as_str() {
            "-h" | "--help" => {
                let _ = out.write_all(USAGE.as_bytes());
                return Ok(());
            }
            "-V" | "--version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return Ok(());
            }
            "--" => break,
            word if starts(&word[1..], &["statistics"]) => counters = true,
            // Addresses always print as numbers, and every tunnel is IPv4.
            word if starts(&word[1..], &["resolve"]) => {}
            word if starts(&word[1..], &["family"]) => args = args.split_first().ok_or(Failure::Usage)?.1,
            _ => return Err(Failure::Usage),
        }
    }
    let (command, words) = match args.split_first() {
        Some((command, words)) => (command.as_str(), words),
        None => ("show", args),
    };
    // Look the command up first: with a wrong one, nothing after it matters.
    if starts(command, &["add"]) {
        add(&Settings::parse(words)?, kernel)
    } else if starts(command, &["change"]) {
        change(&Settings::parse(words)?, kernel)
    } else if starts(command, &["del"]) {
        delete(&Settings::parse(words)?, kernel)
    } else if starts(command, &["show", "list", "lst"]) {
        show(&Settings::parse(words)?, counters, kernel, out)
    } else {
        Err(Failure::Usage)
    }
}

/// Run iptunnel with `args`, its arguments after its name.
pub fn run(args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
    match act(&args, kernel, out) {
        Ok(()) => 0,
        Err(Failure::Usage) => {
            let _ = err.write_all(USAGE.as_bytes());
            BAD_USAGE
        }
        Err(Failure::Message(text, status)) => {
            let _ = writeln!(err, "{text}");
            status
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
