//! The boot step that brings back the network settings Preferences saves
//! (docs/users/design.md, "Preferences"). It runs after /etc is reconciled
//! and before the services start, in each of PID 1's four boot paths
//! (tests/init_desktop_boot_test.py and its neighbours): the host name from
//! /etc/hostname (`hostname -F`), then the interfaces /etc/network/interfaces
//! marks `auto` (`ifup -a`). A file that is not there is a setting nobody
//! made, and its step is skipped. The kernel configured the network at boot
//! (its own DHCP or fixed address); this step replaces that only where the
//! file says so. A port that the file gives a fixed address has its DHCP client
//! ended before that (`fixed_address.rs`).
//!
//! The keymap of the consoles, which /etc/vconsole.conf names, comes first.
//!
//! `init network-settings` runs the same step as a child, so a case can
//! check what a boot would do without rebooting the machine.
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::net::Ipv6Addr;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;

#[path = "fixed_address.rs"]
mod fixed_address;
#[allow(dead_code)] // This step takes only its readers of the interfaces file.
#[path = "bprefs_helper/netconf.rs"]
mod netconf;

const KEYMAP_FILE: &str = "/etc/vconsole.conf";
const HOSTNAME_FILE: &str = "/etc/hostname";
const INTERFACES_FILE: &str = "/etc/network/interfaces";
const HOSTNAME: &str = "/bin/hostname";
const IFUP: &str = "/usr/sbin/ifup";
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
    Step { file: HOSTNAME_FILE, program: HOSTNAME, args: &["-F", HOSTNAME_FILE] },
    Step { file: INTERFACES_FILE, program: IFUP, args: &["-a", "--no-loopback"] },
];

/// The ports to which `interfaces` gives a fixed IPv4 address at boot, and whose
/// DHCP client runs, by the kernel's list `dhcp`.
fn fixed_ports<'a>(interfaces: &[u8], dhcp: &'a str) -> Vec<&'a str> {
    let runs = |section: &'a str| {
        let name = section.lines().find_map(|line| line.strip_prefix("interface: "))?;
        let has = |wanted| section.lines().any(|line| line == wanted);
        (has("client: yes") && !has("state: static")).then_some(name)
    };
    let fixed = |name: &&str| {
        let stanza = |line| netconf::opens_inet(line, name) && netconf::words(line).nth(3) == Some(b"static");
        netconf::marks_auto(interfaces, name) && netconf::lines(interfaces).any(stanza)
    };
    dhcp.split("\n\n").filter_map(runs).filter(fixed).collect()
}

/// Load the keymap that /etc/vconsole.conf names (vconsole.conf(5), KEYMAP), which `localectl set-keymap`
/// writes. Without the file or the setting, the consoles keep the keymap that the kernel begins with.
fn load_keymap() {
    let text = fs::read_to_string(KEYMAP_FILE).unwrap_or_default();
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

/// Run each step whose file exists and report it on init's output. Returns
/// false when a step that ran failed.
pub fn apply_saved_settings() -> bool {
    let mut ok = true;
    load_keymap();
    if let Err(error) = keep_ipv6_secret(Path::new(IPV6_SECRET_FILE)) {
        ok = false;
        println!("[init] network settings: {IPV6_SECRET_FILE}: {error}");
    }
    let dhcp = fs::read_to_string(DHCP).unwrap_or_default();
    let fixed = fs::read(INTERFACES_FILE).map_or(Vec::new(), |file| fixed_ports(&file, &dhcp));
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
