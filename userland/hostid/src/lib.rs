//! hostid(1) — display the numeric host identifier.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: hostid [OPTION]
Print the local identifier as eight hexadecimal digits. Use the native
four-byte value in /etc/hostid when available, then the IPv4 address of
the local node. An unresolved node has identifier zero.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("hostid");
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

    if let Some(s) = parsed.operands.first() {
        return diag.usage(format_args!("extra operand {}", bu_quote::locale(s)), 1);
    }
    diag.finish(
        bu_io::stdout(|out| writeln!(out, "{:08x}", identifier())),
        0,
    )
}
use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, ToSocketAddrs},
    os::unix::ffi::OsStrExt,
};

fn local_address(hosts: &[u8], node: &[u8]) -> Option<Ipv4Addr> {
    hosts.split(|&b| b == b'\n').find_map(|line| {
        let mut fields = line
            .split(|&b| b == b'#')
            .next()?
            .split(u8::is_ascii_whitespace)
            .filter(|s| !s.is_empty());
        let address = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        fields
            .any(|f| f.eq_ignore_ascii_case(node))
            .then_some(address)
    })
}

fn ipv4_id(ip: Ipv4Addr) -> u32 {
    u32::from_ne_bytes(ip.octets()).rotate_left(16)
}

fn identifier() -> u32 {
    let mut bytes = [0; 4];
    if std::fs::File::open("/etc/hostid")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok()
    {
        return u32::from_ne_bytes(bytes);
    }
    let Ok(fields) = bu_sys::system_fields() else {
        return 0;
    };
    if let Ok(hosts) = std::fs::read("/etc/hosts") {
        if let Some(ip) = local_address(&hosts, fields[1].as_bytes()) {
            return ipv4_id(ip);
        }
    }
    // Without resolver configuration a lookup can wait for a default
    // nameserver even on an isolated machine with no DNS service.
    if std::fs::File::open("/etc/resolv.conf").is_err() {
        return 0;
    }
    let Some(name) = fields[1].to_str() else {
        return 0;
    };
    let Ok(mut addresses) = (name, 0).to_socket_addrs() else {
        return 0;
    };
    addresses
        .find_map(|a| match a.ip() {
            IpAddr::V4(ip) => Some(ipv4_id(ip)),
            IpAddr::V6(_) => None,
        })
        .unwrap_or_default()
}

#[test]
fn address_halves_are_swapped() {
    let ip = Ipv4Addr::from([1, 2, 3, 4]);
    assert_eq!(ipv4_id(ip).to_ne_bytes(), [3, 4, 1, 2]);
}
