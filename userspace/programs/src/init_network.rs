//! The boot step that brings back the network settings Preferences saves
//! (docs/users/design.md, "Preferences"). It runs after /etc is reconciled
//! and before the services start, in each of PID 1's four boot paths
//! (tests/init_desktop_boot_test.py and its neighbours): the host name from
//! /etc/hostname (`hostname -F`), then the interfaces /etc/network/interfaces
//! marks `auto` (`ifup -a`). A file that is not there is a setting nobody
//! made, and its step is skipped. The kernel configured the network at boot
//! (its own DHCP or fixed address); this step replaces that only where the
//! file says so. A port that the file gives a fixed address has its DHCP client
//! ended before that (`fixed_address.rs`), and a bond that it describes is made.
//! What the file says is what ifquery(8) prints, which reads the files that it
//! names with `source` too.
//!
//! The keymap of the consoles, which /etc/vconsole.conf names, comes first.
//!
//! `init network-settings` runs the same step as a child, so a case can
//! check what a boot would do without rebooting the machine.
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Output};

#[path = "fixed_address.rs"]
mod fixed_address;

const KEYMAP_FILE: &str = "/etc/vconsole.conf";
const HOSTNAME_FILE: &str = "/etc/hostname";
const INTERFACES_FILE: &str = "/etc/network/interfaces";
const HOSTNAME: &str = "/bin/hostname";
const IFUP: &str = "/usr/sbin/ifup";
const IFQUERY: &str = "/usr/sbin/ifquery";
const IP: &str = "/usr/bin/ip";
/// Where the kernel has a file for each bond.
const BONDS: &str = "/proc/net/bonding";
/// The kernel's DHCP clients, one section for each port.
const DHCP: &str = "/proc/breenix/dhcp";

/// The key of this machine's private IPv6 addresses (RFC 7217), which are the
/// same at each boot because this file is, and where the kernel takes it.
const IPV6_SECRET_FILE: &str = "/var/lib/ipv6/stable_secret";
const IPV6_SECRET: &str = "/proc/sys/net/ipv6/conf/default/stable_secret";

/// Give the kernel the key in `file`, making one the first time, or when the
/// file holds none: a machine that lost its power soon after an older init
/// made the file has zeros there, or nothing. A key that /etc/sysctl.conf set stays.
fn keep_ipv6_secret(file: &Path) -> io::Result<()> {
    if fs::read(IPV6_SECRET).is_ok() || !Path::new(IPV6_SECRET).exists() {
        return Ok(());
    }
    let kept = match fs::read(file) {
        Ok(text) => std::str::from_utf8(&text).ok().and_then(|text| text.trim().parse().ok()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let key = match kept {
        Some(key) => key,
        None => {
            let key = Ipv6Addr::from(drawn()?);
            save(file, format!("{key}\n").as_bytes())?;
            key
        }
    };
    fs::write(IPV6_SECRET, format!("{key}\n"))
}

/// Put `bytes` in `file`, which has its name only once they are on the disk. The
/// name is on the disk too when this returns.
fn save(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
    DirBuilder::new().recursive(true).mode(0o755).create(dir)?;
    let new = file.with_extension("new");
    if let Err(error) = fs::remove_file(&new) {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error);
        }
    }
    let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    out.write_all(bytes)?;
    out.sync_all()?;
    fs::rename(&new, file)?;
    File::open(dir)?.sync_all()
}

/// 16 bytes of the kernel's random pool. EAGAIN before it is ready: the boot
/// does not wait, and the next one makes the key.
fn drawn() -> io::Result<[u8; 16]> {
    use libbreenix::syscall::{nr, raw};
    const GRND_NONBLOCK: u64 = 1;
    let mut bytes = [0; 16];
    let into = bytes.as_mut_ptr() as u64;
    // SAFETY: the kernel writes at most the given length to `bytes`.
    let got = unsafe { raw::syscall3(nr::GETRANDOM, into, bytes.len() as u64, GRND_NONBLOCK) } as i64;
    match got {
        16 => Ok(bytes),
        error => Err(io::Error::from_raw_os_error(-error.min(0) as i32)),
    }
}

/// One command the step runs, when its file exists.
pub struct Step {
    pub file: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
}

/// The steps, in order. `--no-loopback` keeps ifup to the stanzas the file
/// marks `auto`: the kernel brings up loopback itself.
pub const STEPS: [Step; 2] = [
    // The file can have comments alone, which is no name: -b takes localhost then.
    Step { file: HOSTNAME_FILE, program: HOSTNAME, args: &["-b", "-F", HOSTNAME_FILE] },
    Step { file: INTERFACES_FILE, program: IFUP, args: &["-a", "--no-loopback"] },
];

/// What ifquery(8) prints for `args`.
fn asked(args: &[&str]) -> io::Result<String> {
    answer(&Command::new(IFQUERY).args(args).output()?)
}

/// What `output` answers. The list of names fails for a name after `auto` that nothing
/// describes, and has the others all the same.
fn answer(output: &Output) -> io::Result<String> {
    let (printed, wrong) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        if printed.is_empty() {
            return Err(io::Error::other(wrong.trim().to_owned()));
        }
        println!("[init] network settings: {INTERFACES_FILE}: {}", wrong.trim());
    }
    Ok(printed.into_owned())
}

/// The interfaces that are configured at boot, each with its options as `ask`, ifquery(8),
/// prints them. One that it cannot tell of is passed over and takes no other along.
fn interfaces(ask: impl Fn(&[&str]) -> io::Result<String>) -> io::Result<Vec<(String, String)>> {
    let mut all = Vec::new();
    for name in ask(&["--list"])?.lines().filter(|name| *name != "lo") {
        match ask(&[name]) {
            Ok(printed) => all.push((name.to_owned(), printed)),
            Err(error) => println!("[init] network settings: {INTERFACES_FILE}: {name} is passed over: {error}"),
        }
    }
    Ok(all)
}

/// The options in what ifquery(8) printed, by names that have `-` for each `_`.
fn options(printed: &str) -> impl Iterator<Item = (String, &str)> {
    printed.lines().filter_map(|line| line.split_once(": ")).map(|(name, value)| (name.replace('_', "-"), value.trim()))
}

/// Which of `interfaces` have a fixed IPv4 address, and a DHCP client that runs, by the
/// kernel's list `dhcp`.
fn fixed_ports<'a>(interfaces: &[(String, String)], dhcp: &'a str) -> Vec<&'a str> {
    let runs = |section: &'a str| {
        let name = section.lines().find_map(|line| line.strip_prefix("interface: "))?;
        let has = |wanted| section.lines().any(|line| line == wanted);
        (has("client: yes") && !has("state: static")).then_some(name)
    };
    let fixed = |name: &&str| {
        let printed = interfaces.iter().filter(|(other, _)| other == name);
        printed.flat_map(|(_, printed)| options(printed)).any(|(option, value)| {
            let address = value.split('/').next().unwrap_or(value);
            option == "address" && address.parse::<Ipv4Addr>().is_ok()
        })
    };
    dhcp.split("\n\n").filter_map(runs).filter(fixed).collect()
}

/// Load the keymap that /etc/vconsole.conf names (vconsole.conf(5), KEYMAP), which `localectl set-keymap`
/// writes. Without the file or the setting, the consoles keep the keymap that the kernel begins with.
fn load_keymap() {
    let text = fs::read(KEYMAP_FILE).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let names = text.lines().filter_map(|line| line.trim().strip_prefix("KEYMAP="));
    let Some(name) = names.last().map(|name| name.trim_matches(['"', '\''])).filter(|name| !name.is_empty()) else {
        return;
    };
    match Command::new("/usr/bin/loadkeys").args(["-q", "--", name]).status() {
        Ok(status) if status.success() => {}
        Ok(status) => println!("[init] loadkeys {name:?}: {status}"),
        Err(error) => println!("[init] loadkeys {name:?}: {error}"),
    }
}

/// A bond that the file describes: its `bond-slaves`, and its other options that start
/// with `bond-`, by the names that `ip link add type bond` has for them.
#[derive(Debug, PartialEq, Eq)]
struct Bond<'a> {
    ports: Vec<&'a str>,
    options: Vec<String>,
    /// Only a port that has joined can be the first choice.
    primary: Option<&'a str>,
}

fn bond(printed: &str) -> Option<Bond<'_>> {
    const MODES: [&str; 5] = ["balance-rr", "active-backup", "balance-xor", "broadcast", "802.3ad"];
    let mut bond = Bond { ports: Vec::new(), options: Vec::new(), primary: None };
    let mut mode = "802.3ad";
    for (option, value) in options(printed) {
        match option.strip_prefix("bond-") {
            Some("slaves") => bond.ports = value.split_whitespace().filter(|port| *port != "none").collect(),
            Some("mode") => mode = value.parse().ok().and_then(|number: usize| MODES.get(number).copied()).unwrap_or(value),
            Some("primary") => bond.primary = Some(value),
            Some(other) => bond.options.extend([other.replace('-', "_"), value.to_owned()]),
            None => {}
        }
    }
    bond.options.splice(0..0, ["mode".to_owned(), mode.to_owned()]);
    (!bond.ports.is_empty()).then_some(bond)
}

/// Run ip(8). Says why it failed.
fn ip(args: &[&str]) -> bool {
    let why = match Command::new(IP).args(args).output() {
        Ok(output) if output.status.success() => return true,
        Ok(output) => String::from_utf8_lossy(&output.stderr).trim().replace('\n', " "),
        Err(error) => error.to_string(),
    };
    println!("[init] network settings: ip {}: {why}", args.join(" "));
    false
}

/// Make `bond` with the name `name`, and bring it up. A port that cannot join it stays as it
/// was, and without any there is no bond, so the machine is on the network as without one.
fn make_bond(name: &str, bond: &Bond<'_>) -> bool {
    let mut add = vec!["link", "add", name, "type", "bond"];
    add.extend(bond.options.iter().map(String::as_str));
    if !ip(&add) {
        return false;
    }
    let mut joined = Vec::new();
    for port in &bond.ports {
        if ip(&["link", "set", port, "down"]) {
            if ip(&["link", "set", port, "master", name]) {
                joined.push(*port);
            } else {
                ip(&["link", "set", port, "up"]);
            }
        }
    }
    if joined.is_empty() {
        ip(&["link", "del", name]);
        return false;
    }
    let first = bond.primary.is_none_or(|port| ip(&["link", "set", name, "type", "bond", "primary", port]));
    println!("[init] network settings: {name} is a bond of {}", joined.join(" and "));
    ip(&["link", "set", name, "up"]) && first && joined.len() == bond.ports.len()
}

/// Run each step whose file exists and report it on init's output. Returns
/// false when a step that ran failed.
pub fn apply_saved_settings() -> bool {
    let mut ok = true;
    load_keymap();
    if let Err(error) = keep_ipv6_secret(Path::new(IPV6_SECRET_FILE)) {
        ok = false;
        println!("[init] network settings: {IPV6_SECRET_FILE}: {error}");
    }
    let interfaces = if Path::new(INTERFACES_FILE).exists() { interfaces(asked) } else { Ok(Vec::new()) };
    let interfaces = interfaces.unwrap_or_else(|error| {
        ok = false;
        println!("[init] network settings: {INTERFACES_FILE}: {error}");
        Vec::new()
    });
    for (name, printed) in &interfaces {
        // One that is there was made by an earlier run.
        if let Some(bond) = bond(printed).filter(|_| !Path::new(BONDS).join(name).exists()) {
            ok &= make_bond(name, &bond);
        }
    }
    let dhcp = fs::read_to_string(DHCP).unwrap_or_default();
    let fixed = fixed_ports(&interfaces, &dhcp);
    for port in &fixed {
        if let Err(error) = fixed_address::end_dhcp(port) {
            ok = false;
            println!("[init] network settings: {port}: its DHCP client goes on: {error}");
        }
    }
    for step in &STEPS {
        if !std::path::Path::new(step.file).exists() {
            continue;
        }
        let shown = format!("{} {}", step.program, step.args.join(" "));
        match Command::new(step.program).args(step.args).status() {
            Ok(status) if status.success() => println!("[init] network settings: {shown}: ok"),
            Ok(status) => {
                ok = false;
                println!("[init] network settings: {shown}: {status}");
            }
            Err(e) => {
                ok = false;
                println!("[init] network settings: {shown}: {e}");
            }
        }
    }
    for port in &fixed {
        match fixed_address::or_dhcp(port) {
            Ok(false) => {}
            Ok(true) => println!("[init] network settings: {port}: no address was set, so DHCP is asked for one"),
            Err(error) => println!("[init] network settings: {port}: {error}"),
        }
    }
    ok
}
