//! The Network pane's live state: each interface's IPv4 addresses
//! (`ip -j -4 addr`), the default route (`ip -j -4 route`), how the kernel's
//! boot-time configuration stands (/proc/net/pnp) and its DHCP client
//! (/proc/breenix/dhcp), what /etc/network/interfaces and /etc/resolv.conf
//! say, and the host name (`hostname`). Each read is of the system as it is
//! now; a read that fails fails the pane, which then shows the error.
use crate::netconf::{self, is_comment_or_blank, is_nameserver, lines, marks_auto, opens_inet, starts_stanza, words};
use libjson::Value;
use std::process::{Command, Stdio};

const IP: &str = "/usr/bin/ip";
const HOSTNAME: &str = "/bin/hostname";
const PNP: &str = "/proc/net/pnp";
const DHCP: &str = "/proc/breenix/dhcp";

/// One interface other than loopback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    /// The link is up (`UP` among its flags).
    pub up: bool,
    /// Its IPv4 addresses with prefix lengths, as `10.0.2.15/24`.
    pub addresses: Vec<String>,
    /// Its stanza in /etc/network/interfaces, if it has one.
    pub configured: Option<Configured>,
}

/// /proc/net/pnp: whether the boot configured the network by DHCP, and the
/// name servers that lease gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pnp {
    pub dhcp: bool,
    pub nameservers: Vec<String>,
}

/// /proc/breenix/dhcp: the kernel DHCP client's state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Client {
    /// `BOUND`, `INIT`, `static`, `released`, and the other states.
    pub state: String,
    /// The leased address, while there is a lease.
    pub address: Option<String>,
    /// The request waiting for the client: `release`, `renew`, or the word
    /// the kernel prints when it holds no request.
    pub pending: String,
    /// How the last release or renew ended.
    pub last_result: String,
}

impl Client {
    /// The client is working toward a lease, so the pane reads again soon.
    pub fn working(&self) -> bool {
        matches!(self.state.as_str(), "INIT" | "SELECTING" | "REQUESTING" | "REBOOTING") || self.pending != "none"
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub interfaces: Vec<Iface>,
    /// The default route's gateway and device.
    pub gateway: Option<(String, String)>,
    pub pnp: Pnp,
    /// Of the interface that the default route leaves by, or else the first one.
    /// Empty where the kernel lacks /proc/breenix/dhcp.
    pub client: Option<Client>,
    /// /etc/resolv.conf's name servers.
    pub nameservers: Vec<String>,
    pub hostname: String,
}

impl Network {
    pub fn working(&self) -> bool {
        self.client.as_ref().is_some_and(Client::working)
    }
}

/// What /etc/network/interfaces says about one interface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Configured {
    /// The `inet` stanza's method (`dhcp`, `static`, and so on).
    pub method: String,
    pub address: Option<String>,
    pub netmask: Option<String>,
    pub gateway: Option<String>,
    /// Marked `auto`, so the boot step brings it up.
    pub auto: bool,
}

/// `iface`'s first `inet` stanza, if the file has one. The values are for
/// display; a byte that is not UTF-8 shows as U+FFFD.
pub fn configured(file: &[u8], iface: &str) -> Option<Configured> {
    let mut found: Option<Configured> = None;
    for line in lines(file) {
        if is_comment_or_blank(line) {
            continue;
        }
        let mut w = words(line);
        let keyword = w.next().unwrap_or_default();
        if starts_stanza(keyword) {
            if found.is_some() {
                break;
            }
            if opens_inet(line, iface) {
                let method = words(line).nth(3).unwrap_or_default();
                found = Some(Configured { method: String::from_utf8_lossy(method).into_owned(), ..Configured::default() });
            }
            continue;
        }
        if let Some(c) = found.as_mut() {
            let value = w.next().map(|v| String::from_utf8_lossy(v).into_owned());
            match keyword {
                b"address" => c.address = value,
                b"netmask" => c.netmask = value,
                b"gateway" => c.gateway = value,
                _ => {}
            }
        }
    }
    let mut found = found?;
    found.auto = marks_auto(file, iface);
    Some(found)
}

/// The name servers /etc/resolv.conf lists, in order, for display.
pub fn nameservers_in(file: &[u8]) -> Vec<String> {
    lines(file).filter(|l| is_nameserver(l)).filter_map(|l| words(l).nth(1)).map(|v| String::from_utf8_lossy(v).into_owned()).collect()
}

/// The address with its prefix length, as `ip` writes it.
fn cidr(address: std::net::Ipv4Addr, prefix: u8) -> String {
    format!("{address}/{prefix}")
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str)
}

/// The interfaces in `ip -j -4 addr` output, loopback left out.
pub fn parse_addresses(json: &[u8]) -> Result<Vec<Iface>, String> {
    let value: Value = libjson::from_slice(json).map_err(|e| format!("ip addr: {e}"))?;
    let rows = value.as_array().ok_or("ip addr: not a list")?;
    let mut out = Vec::new();
    for row in rows {
        let name = row["ifname"].as_str().ok_or("ip addr: an interface has no name")?;
        let flags: Vec<&str> = strings(&row["flags"]).collect();
        if name == "lo" || flags.contains(&"LOOPBACK") {
            continue;
        }
        let addresses = row["addr_info"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| a["family"] == "inet")
            .filter_map(|a| Some(cidr(a["local"].as_str()?.parse().ok()?, u8::try_from(a["prefixlen"].as_u64()?).ok()?)))
            .collect();
        out.push(Iface { name: name.to_string(), up: flags.contains(&"UP"), addresses, configured: None });
    }
    Ok(out)
}

/// The default route's gateway and device in `ip -j -4 route` output.
pub fn parse_default_route(json: &[u8]) -> Result<Option<(String, String)>, String> {
    let value: Value = libjson::from_slice(json).map_err(|e| format!("ip route: {e}"))?;
    let rows = value.as_array().ok_or("ip route: not a list")?;
    Ok(rows.iter().find(|r| r["dst"] == "default").and_then(|r| Some((r["gateway"].as_str()?.to_string(), r["dev"].as_str()?.to_string()))))
}

/// /proc/net/pnp: `#PROTO: DHCP` or `#MANUAL`, then `nameserver` lines.
pub fn parse_pnp(text: &str) -> Result<Pnp, String> {
    let mut lines = text.lines();
    let dhcp = match lines.next().map(str::trim) {
        Some("#PROTO: DHCP") => true,
        Some("#MANUAL") => false,
        other => return Err(format!("{PNP}: unexpected first line {other:?}")),
    };
    let nameservers = lines.filter_map(|l| l.strip_prefix("nameserver ")).map(|s| s.trim().to_string()).collect();
    Ok(Pnp { dhcp, nameservers })
}

/// /proc/breenix/dhcp's `name: value` lines, of which each interface has its own
/// behind an empty line: those of `iface`, or else the first.
pub fn parse_client(text: &str, iface: Option<&str>) -> Client {
    let mut client = Client::default();
    let of = |part: &&str| part.lines().next().and_then(|line| line.strip_prefix("interface: ")) == iface;
    let part = text.split("\n\n").find(of).or_else(|| text.split("\n\n").next()).unwrap_or_default();
    for line in part.lines() {
        let Some((key, value)) = line.split_once(": ") else { continue };
        let value = value.trim().to_string();
        match key {
            "state" => client.state = value,
            "address" => client.address = Some(value),
            "pending_request" => client.pending = value,
            "last_result" => client.last_result = value,
            _ => {}
        }
    }
    client
}

/// Join what the system reports with the stanzas the file holds.
pub fn assemble(mut interfaces: Vec<Iface>, file: &[u8]) -> Vec<Iface> {
    for iface in &mut interfaces {
        iface.configured = configured(file, &iface.name);
    }
    interfaces
}

fn output(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        return Err(text.lines().map(str::trim).rfind(|l| !l.is_empty()).map_or_else(|| format!("{program}: {}", out.status), str::to_string));
    }
    Ok(out.stdout)
}

/// A file the pane may find missing: an absent file reads as empty.
fn optional(path: &str) -> Result<Vec<u8>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(data),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// Read the live state.
pub fn read() -> Result<Network, String> {
    let interfaces = parse_addresses(&output(IP, &["-j", "-4", "addr"])?)?;
    let gateway = parse_default_route(&output(IP, &["-j", "-4", "route"])?)?;
    let pnp = parse_pnp(&std::fs::read_to_string(PNP).map_err(|e| format!("{PNP}: {e}"))?)?;
    let client = match std::fs::read_to_string(DHCP) {
        Ok(text) => Some(parse_client(&text, gateway.as_ref().map(|(_, device)| device.as_str()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{DHCP}: {e}")),
    };
    let interfaces = assemble(interfaces, &optional(netconf::INTERFACES)?);
    let nameservers = nameservers_in(&optional(netconf::RESOLV_CONF)?);
    let hostname = String::from_utf8_lossy(&output(HOSTNAME, &[])?).trim().to_string();
    Ok(Network { interfaces, gateway, pnp, client, nameservers, hostname })
}
