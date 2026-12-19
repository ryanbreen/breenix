#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: ipcalc [OPTION]... ADDRESS[/PREFIX] [MASK]
Calculate network fields for a numeric Internet address.
  -n, --network             Print the network address.
  -b, --broadcast           Print the IPv4 broadcast address.
  -p, --prefix              Print the number of mask bits.
  -m, --netmask             Print the mask in address notation.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("network", Some('n'), Arg::Flag),
    Spec::new("broadcast", Some('b'), Arg::Flag),
    Spec::new("prefix", Some('p'), Arg::Flag),
    Spec::new("netmask", Some('m'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("ipcalc");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => ExitCode::from(status),
        Err(e) => diag.error(e, 1),
    }
}

use bu_inet::{parse_ip, Cidr};
use std::{
    ffi::OsStr,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::unix::ffi::OsStrExt,
};

fn parse(input: &[u8], mask: Option<&&OsStr>) -> Option<Cidr> {
    let mut fields = input.splitn(2, |&b| b == b'/');
    let address = parse_ip(fields.next()?)?;
    let inline = fields.next();
    if inline.is_some() && mask.is_some() {
        return None;
    }
    let Some(bits) = inline.or_else(|| mask.map(|s| s.as_bytes())) else {
        return Cidr::new(address, if address.is_ipv4() { 32 } else { 128 });
    };
    if let (IpAddr::V4(ip), Some(IpAddr::V4(m))) = (address, parse_ip(bits)) {
        return Cidr::from_netmask(ip, m);
    }
    if !bits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Cidr::new(address, std::str::from_utf8(bits).ok()?.parse().ok()?)
}

fn space(ip: IpAddr) -> &'static str {
    match ip {
        IpAddr::V4(v) if v.is_unspecified() => "This host on this network",
        IpAddr::V4(v) if v.is_private() => "Private Use",
        IpAddr::V4(v) if v.is_link_local() => "Link Local",
        IpAddr::V4(v) if v.is_loopback() => "Loopback",
        IpAddr::V4(v) if v.is_documentation() => match v.octets()[0] {
            192 => "Documentation (TEST-NET-1)",
            198 => "Documentation (TEST-NET-2)",
            _ => "Documentation (TEST-NET-3)",
        },
        IpAddr::V4(v) if matches!(v.octets(), [100, 64..=127, ..]) => "Shared Address Space",
        IpAddr::V6(v) if v.is_loopback() => "Loopback Address",
        IpAddr::V6(v) if v.is_unicast_link_local() => "Link-Scoped Unicast",
        IpAddr::V6(v) if v.is_unique_local() => "Unique Local Unicast",
        IpAddr::V6(v) if matches!(v.segments(), [0x2001, 0xdb8, ..]) => "Documentation",
        v if v.is_multicast() => "Multicast",
        _ => "Internet",
    }
}

fn full(v: Ipv6Addr) -> String {
    v.segments().map(|s| format!("{s:04x}")).join(":")
}

// A point-to-point link has two usable endpoints. The utility reports
// limited broadcast for it, while Cidr::broadcast gives the high end.
fn broadcast(net: Cidr) -> Option<Ipv4Addr> {
    net.broadcast().map(|b| {
        if net.prefix_len() == 31 {
            Ipv4Addr::BROADCAST
        } else {
            b
        }
    })
}

fn summary(out: &mut impl Write, net: Cidr) -> io::Result<()> {
    let ip = net.address();
    let base = net.network();
    let prefix = net.prefix_len();
    let bits = if ip.is_ipv4() { 32 } else { 128 };
    if ip != base || prefix == bits {
        if let IpAddr::V6(v) = ip {
            writeln!(out, "Full Address:\t{}", full(v))?
        }
        writeln!(out, "Address:\t{ip}")?;
    }
    if prefix == bits {
        return writeln!(out, "Address space:\t{}", space(ip));
    }
    if let IpAddr::V6(v) = base {
        writeln!(out, "Full Network:\t{}/{prefix}", full(v))?
    }
    writeln!(out, "Network:\t{base}/{prefix}")?;
    writeln!(out, "Netmask:\t{} = {prefix}", net.netmask())?;
    if let Some(b) = broadcast(net) {
        writeln!(out, "Broadcast:\t{b}")?
    }
    writeln!(out, "\nAddress space:\t{}", space(ip))?;
    match base {
        IpAddr::V4(v) => {
            let omit = u32::from(prefix < 31);
            let low = v.to_bits() + omit;
            let high = net.broadcast().unwrap().to_bits() - omit;
            writeln!(out, "HostMin:\t{}", Ipv4Addr::from_bits(low))?;
            writeln!(out, "HostMax:\t{}", Ipv4Addr::from_bits(high))?;
            let hosts = if prefix == 0 {
                u32::MAX
            } else {
                high - low + 1
            };
            writeln!(out, "Hosts/Net:\t{hosts}")
        }
        IpAddr::V6(v) => {
            let power = 128 - prefix;
            let high = v.to_bits() | (u128::MAX >> prefix);
            writeln!(out, "HostMin:\t{v}")?;
            writeln!(out, "HostMax:\t{}", Ipv6Addr::from_bits(high))?;
            let size = 1u128
                .checked_shl(power.into())
                .map(|n| n.to_string())
                .unwrap_or_else(|| "340282366920938463463374607431768211456".into());
            writeln!(out, "Hosts/Net:\t2^({power}) = {size}")
        }
    }
}

fn run(p: Parsed) -> io::Result<u8> {
    if !(1..=2).contains(&p.operands.len()) {
        return Err(io::Error::other("expected an address and optional mask"));
    }
    let input = p.operands[0].as_bytes();
    let Some(net) = parse(input, p.operands.get(1)) else {
        let mut err = io::stderr().lock();
        let mut fields = input.splitn(2, |&b| b == b'/');
        let addr = fields.next().unwrap();
        let prefix = fields
            .next()
            .or_else(|| p.operands.get(1).map(|v| v.as_bytes()));
        let (field, value) = match (parse_ip(addr), prefix) {
            (Some(_), Some(bits)) => ("prefix", bits),
            _ => ("address", addr),
        };
        write!(
            err,
            "ipcalc: bad IPv{} {field}: ",
            if addr.contains(&b':') { 6 } else { 4 }
        )?;
        err.write_all(value)?;
        writeln!(err)?;
        return Ok(1);
    };
    let mut out = io::stdout().lock();
    let has = |name| p.options.iter().any(|o| o.name == name);
    if p.options.is_empty() {
        summary(&mut out, net)?;
    }
    if has("netmask") {
        writeln!(out, "NETMASK={}", net.netmask())?
    }
    if has("prefix") {
        writeln!(out, "PREFIX={}", net.prefix_len())?
    }
    if has("broadcast") {
        if let Some(b) = broadcast(net) {
            writeln!(out, "BROADCAST={b}")?
        }
    }
    if has("network") {
        writeln!(out, "NETWORK={}", net.network())?
    }
    Ok(0)
}
