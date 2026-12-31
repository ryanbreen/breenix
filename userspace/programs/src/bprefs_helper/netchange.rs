//! The network changes bprefs-helper makes, as pure functions over bytes:
//! the interface name a request may name, and the rewrites of
//! `/etc/network/interfaces`, `/etc/resolv.conf`, and `/etc/hostname`.
//!
//! A rewrite changes only what it is about: one interface's `inet` stanza (and
//! its `auto` mark), or the `nameserver` lines; the other lines keep their
//! bytes (claim-lint:ok: tests/bprefs_netconf.rs). The values written come
//! from the parsed values, not from the request's bytes, so a request cannot
//! add a line of its own.
use crate::netconf::{is_comment_or_blank, is_nameserver, lines, marks_auto, mask_of, opens_inet, starts_stanza, words, Method, RESOLV_CONF};
use std::net::IpAddr;

/// The longest interface name (IFNAMSIZ less its NUL).
pub const MAX_IFNAME: usize = 15;

pub const HOSTNAME: &str = "/etc/hostname";

/// One network change bprefs-helper makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Configure `iface` by `method`: its stanza in /etc/network/interfaces,
    /// then ifdown and ifup.
    Interface { iface: String, method: Method },
    /// The name servers in /etc/resolv.conf.
    Nameservers(Vec<IpAddr>),
    /// The host name, in /etc/hostname and live.
    Hostname(String),
}

impl Change {
    /// What the authentication log names as the change's target.
    pub fn target(&self) -> String {
        match self {
            Change::Interface { iface, .. } => iface.clone(),
            Change::Nameservers(_) => RESOLV_CONF.to_string(),
            Change::Hostname(name) => name.clone(),
        }
    }
}

/// An interface name a stanza may be written for: a device name the kernel
/// could list (portable characters, not an option, not an alias with `:`),
/// and not the loopback interface, which the kernel configures itself.
pub fn interface_name(field: &[u8]) -> Result<&str, &'static str> {
    let portable = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    if field.is_empty() || field.len() > MAX_IFNAME || field[0] == b'-' || !field.iter().all(portable) {
        return Err("malformed interface name");
    }
    if field == b"lo" {
        return Err("the loopback interface cannot be changed");
    }
    // Checked above: ASCII only.
    std::str::from_utf8(field).map_err(|_| "malformed interface name")
}

/// Whether /proc/breenix/dhcp says that the kernel has no DHCP client for IPv4 on
/// `iface`, as where the boot gave the interface a fixed address. Its state does
/// not say so: `static` is also an address set later, from which a renewal goes
/// back to DHCP. A kernel without the line leaves the answer to ifup.
pub fn lacks_dhcp_client(proc_dhcp: &[u8], iface: &str) -> bool {
    lines(proc_dhcp)
        .skip_while(|line| line.trim_ascii().strip_prefix(b"interface: ") != Some(iface.as_bytes()))
        .take_while(|line| !line.trim_ascii().is_empty())
        .any(|line| line.trim_ascii() == b"client: no")
}

/// Whether ifup has an interface on record as configured, from the exit code
/// and the messages of `ifquery --state IFACE`. An interface that is not
/// configured gives 1 without a word. None when ifquery could not tell.
pub fn on_record(code: Option<i32>, stderr: &[u8]) -> Option<bool> {
    match code {
        Some(0) => Some(true),
        Some(1) if stderr.trim_ascii().is_empty() => Some(false),
        _ => None,
    }
}

/// The new stanza's lines.
fn stanza(iface: &str, method: &Method) -> String {
    match method {
        Method::Dhcp => format!("iface {iface} inet dhcp\n"),
        Method::Static { address, prefix, gateway } => {
            let mut out = format!("iface {iface} inet static\n    address {address}\n    netmask {}\n", mask_of(*prefix));
            if let Some(gw) = gateway {
                out.push_str(&format!("    gateway {gw}\n"));
            }
            out
        }
    }
}

/// /etc/network/interfaces with `iface`'s IPv4 stanza replaced by one for
/// `method` and `iface` marked `auto`, so the boot step (`ifup -a`) brings it
/// up. The first `inet` stanza for `iface` is replaced where it stands, with
/// its option lines; a later duplicate's lines go too. Comments, blank
/// lines, the other stanzas, and `inet6` stanzas stay. Without a stanza, one
/// is added at the end.
pub fn set_interface(file: &[u8], iface: &str, method: &Method) -> Vec<u8> {
    let auto = marks_auto(file, iface);
    let new = stanza(iface, method);
    let mut out = Vec::with_capacity(file.len() + new.len() + 16);
    let mut inside = false;
    let mut replaced = false;
    for line in lines(file) {
        let keyword = words(line).next().unwrap_or_default();
        if starts_stanza(keyword) {
            inside = false;
        }
        if opens_inet(line, iface) {
            inside = true;
            if !replaced {
                replaced = true;
                if !auto {
                    out.extend_from_slice(format!("auto {iface}\n").as_bytes());
                }
                out.extend_from_slice(new.as_bytes());
            }
            continue;
        }
        if inside && !is_comment_or_blank(line) {
            continue;
        }
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    if !replaced {
        if !out.is_empty() && !out.ends_with(b"\n\n") {
            out.push(b'\n');
        }
        if !auto {
            out.extend_from_slice(format!("auto {iface}\n").as_bytes());
        }
        out.extend_from_slice(new.as_bytes());
    }
    out
}

/// /etc/resolv.conf with its `nameserver` lines replaced by `servers`, written
/// where the first one stood (or at the end). `search`, `options`, comments,
/// and the other lines keep their bytes.
pub fn set_nameservers(file: &[u8], servers: &[IpAddr]) -> Vec<u8> {
    let new: String = servers.iter().map(|ip| format!("nameserver {ip}\n")).collect();
    let mut out = Vec::with_capacity(file.len() + new.len());
    let mut placed = false;
    for line in lines(file) {
        if is_nameserver(line) {
            if !placed {
                out.extend_from_slice(new.as_bytes());
                placed = true;
            }
            continue;
        }
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    if !placed {
        out.extend_from_slice(new.as_bytes());
    }
    out
}

/// /etc/hostname's contents for `name`.
pub fn hostname_file(name: &str) -> Vec<u8> {
    format!("{name}\n").into_bytes()
}

/// The device names /proc/net/dev lists, after its two header lines, as the
/// file holds them.
pub fn devices(proc_net_dev: &[u8]) -> Vec<&[u8]> {
    proc_net_dev
        .split(|&b| b == b'\n')
        .skip(2)
        .filter_map(|row| {
            let colon = row.iter().position(|&b| b == b':')?;
            let name = row[..colon].trim_ascii();
            (!name.is_empty()).then_some(name)
        })
        .collect()
}
