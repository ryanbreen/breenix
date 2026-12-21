//! hostname(1). Query the UTS node independently of DNS and the NIS domain.
#![forbid(unsafe_code)]
mod domain;
mod lookup;
pub use domain::nis;

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: hostname [OPTION]... [NAME]
Print the current node name, or change it as root.
  -s, --short         Stop at the first dot
  -f, --fqdn, --long  Print the canonical name from the resolver
  -d, --domain        Print its domain suffix
  -a, --alias         Print aliases
  -i, --ip-address    Print addresses for the current name
  -F, --file FILE     Read a name from FILE
  -b, --boot          Supply a default if no name is set
  -v, --verbose       Describe the operation on standard error
  -V, --version       Print the release
  -h, --help          Show usage
  -I, --all-ip-addresses  List configured addresses without resolving names

Unavailable:
  -A, --all-fqdns         List names found by reverse lookup of interface addresses
";
const OPTIONS: &[Spec] = &[
    Spec::new("short", Some('s'), Arg::Flag),
    Spec::new("fqdn", Some('f'), Arg::Flag),
    Spec::new("long", None, Arg::Flag),
    Spec::new("domain", Some('d'), Arg::Flag),
    Spec::new("alias", Some('a'), Arg::Flag),
    Spec::new("ip-address", Some('i'), Arg::Flag),
    Spec::new("all-ip-addresses", Some('I'), Arg::Flag),
    Spec::new("all-fqdns", Some('A'), Arg::Flag),
    Spec::new("boot", Some('b'), Arg::Flag),
    Spec::new("file", Some('F'), Arg::Required),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
];

fn from_file(path: &OsStr, boot: bool) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if boot && e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        let name = line
            .split(|&b| b == b'#')
            .next()
            .unwrap_or_default()
            .trim_ascii();
        if !name.is_empty() {
            return Ok(Some(name.to_vec()));
        }
    }
    if boot {
        Ok(None)
    } else {
        Err(io::Error::other("empty hostname file"))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
use bu_sys::interface_addresses;

#[cfg(target_os = "breenix")]
fn interface_addresses() -> io::Result<Vec<std::net::IpAddr>> {
    use libbreenix::{
        error::Error,
        netdev::{self, InterfaceRequest},
        types::Fd,
    };
    use std::{
        net::{Ipv4Addr, UdpSocket},
        os::fd::AsRawFd,
    };

    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let fd = Fd::from_raw(socket.as_raw_fd() as u64);
    let os_error = |Error::Os(errno)| io::Error::from_raw_os_error(errno as i32);
    // SIOCGIFCONF lists every IPv4 alias. Leave a spare row beyond the
    // kernel's MAX_ADDRESSES so a full buffer cannot silently truncate it.
    let mut rows = [InterfaceRequest::new(""); 9];
    let count = netdev::configured(fd, &mut rows).map_err(os_error)?;
    if count >= rows.len() {
        return Err(io::Error::other("incomplete interface list"));
    }
    let mut addresses = Vec::new();
    for row in &mut rows[..count] {
        let ip = row.ip();
        netdev::interface(fd, netdev::SIOCGIFFLAGS, row).map_err(os_error)?;
        if row.half() & (netdev::IFF_UP | netdev::IFF_LOOPBACK) == netdev::IFF_UP {
            addresses.push(ip.into());
        }
    }
    Ok(addresses)
}

fn execute(
    field: &str,
    file: Option<&OsStr>,
    operand: Option<&OsStr>,
    boot: bool,
    verbose: bool,
) -> io::Result<()> {
    let mut name = match file {
        Some(path) => from_file(path, boot)?,
        None => operand.map(|s| s.as_bytes().to_vec()),
    };
    if boot && name.is_none() {
        let current = bu_sys::system_fields()?;
        if !current[1].is_empty() && current[1] != "(none)" {
            return Ok(());
        }
        // hostname(1) --boot fallback.
        name = Some(b"localhost".to_vec());
    }
    if let Some(value) = name {
        if value.len() > 64 {
            return Err(io::Error::other("name too long"));
        }
        if !value.split(|&b| b == b'.').all(|label| {
            !label.is_empty()
                && !label.starts_with(b"-")
                && !label.ends_with(b"-")
                && label
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        }) {
            return Err(io::Error::other("the specified hostname is invalid"));
        }
        if verbose {
            io::stderr()
                .lock()
                .write_all(&[b"Setting hostname to ", value.as_slice(), b"\n"].concat())?;
        }
        return bu_sys::set_hostname(&value);
    }
    let fields = bu_sys::system_fields()?;
    let node = fields[1].as_bytes();
    if verbose {
        io::stderr()
            .lock()
            .write_all(&[b"Current hostname is ", node, b"\n"].concat())?;
    }
    let result = match field {
        "" => node.to_vec(),
        "short" => node
            .split(|&b| b == b'.')
            .next()
            .unwrap_or_default()
            .to_vec(),
        // Debian's hostname ends each address with a space.
        "all-ip-addresses" => interface_addresses()?
            .iter()
            .flat_map(|address| format!("{address} ").into_bytes())
            .collect(),
        _ => lookup::query(node, field)?,
    };
    // hostname 3.25 prints nothing, not an empty line, for a name with no
    // domain suffix.
    if field == "domain" && result.is_empty() {
        return Ok(());
    }
    bu_diag::stdout(|out| {
        out.write_all(&result)?;
        out.write_all(b"\n")
    })
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("hostname", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut field = "";
    let mut file = None;
    let mut boot = false;
    let mut verbose = false;
    for opt in parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(version, 0),
            "file" => file = opt.value,
            "boot" => boot = true,
            "verbose" => verbose = true,
            other => field = other,
        }
    }
    // In bcapture --linux with hostname 3.25, -Is selects short, and
    // --all-fqdns -V prints the version. Check only the final query.
    if field == "all-fqdns" {
        return diag.error("-A needs network interface enumeration (K16)", 1);
    }
    let operand = parsed.operands.first().copied();
    if parsed.operands.len() > 1
        || (file.is_some() && operand.is_some())
        || (!field.is_empty() && (boot || file.is_some() || operand.is_some()))
    {
        return diag.usage("choose a query or a single name to set", 1);
    }
    match execute(field, file, operand, boot, verbose) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => diag.error(bu_diag::file_error(&e), 1),
    }
}
