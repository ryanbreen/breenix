//! Client associations from ntp.conf: its explicit unicast sources, or the
//! servers DHCP offered when the file names no source.
//!
//! A configuration written for a full NTP server still starts this client.
//! Three kinds of words are kept apart:
//! - one without an effect here gets a warning,
//! - one that limits or authenticates time sources in a way this client
//!   cannot is an error, since the user would have less protection than the
//!   file asks for, and
//! - an unknown word is an error.
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    net::{IpAddr, SocketAddr},
    path::Path,
};

const LIMIT: u64 = 64 * 1024;
const MAX_PEERS: usize = 16;
/// ntp.conf(5) allows five levels of includefile.
const MAX_DEPTH: usize = 5;

pub(super) struct Association {
    pub address: SocketAddr,
    pub iburst: bool,
    pub disabled: bool,
    pub poll: u8,
    pub skip: u8,
}

pub(super) struct Config {
    pub peers: Vec<Association>,
    /// `tos minsane`: fewer replies than this leave the clock alone.
    pub minsane: usize,
    /// The file named no time sources, so the servers come from DHCP.
    pub dhcp: bool,
}

/// Where the kernel's DHCP client lists the NTP servers of option 42, one
/// `ntpserver ADDRESS` line each.
pub(super) const PNP: &str = "/proc/net/pnp";

/// The unicast servers DHCP offered, at the NTP port, up to 16. A missing or
/// unreadable list gives an empty result for now.
pub(super) fn dhcp(pnp: &Path) -> Vec<Association> {
    let text = std::fs::read(pnp).unwrap_or_default();
    let mut peers = Vec::new();
    for line in text.split(|&b| b == b'\n') {
        let Some(host) = line.strip_prefix(b"ntpserver ") else {
            continue;
        };
        let Some(ip) = bu_inet::parse_ip(host.trim_ascii()) else {
            continue;
        };
        if ip.is_unspecified()
            || ip.is_multicast()
            || matches!(ip, IpAddr::V4(v) if v.is_broadcast())
        {
            continue;
        }
        let peer = Association {
            address: SocketAddr::new(ip, 123),
            iburst: true,
            disabled: false,
            poll: 6,
            skip: 0,
        };
        if peers.len() < MAX_PEERS && !known(&peers, &peer) {
            peers.push(peer);
        }
    }
    peers
}

/// Takes the servers DHCP offers at `pnp` this poll. A renewed lease that
/// names other servers replaces the list; a server it keeps keeps its state.
pub(super) fn lease(peers: &mut Vec<Association>, pnp: &Path) {
    let offered = dhcp(pnp);
    if offered
        .iter()
        .map(|p| p.address)
        .eq(peers.iter().map(|p| p.address))
    {
        return;
    }
    let mut old = std::mem::take(peers);
    *peers = offered
        .into_iter()
        .map(
            |new| match old.iter().position(|p| p.address == new.address) {
                Some(i) => old.swap_remove(i),
                None => new,
            },
        )
        .collect();
}

/// Directives for serving time, monitoring, reference clocks, and parts of
/// the clock discipline that this client does not have.
const IGNORED: &[&str] = &[
    "broadcast",
    "broadcastclient",
    "broadcastdelay",
    "calldelay",
    "controlkey",
    "discard",
    "driftfile",
    "dscp",
    "extra",
    "filegen",
    "fudge",
    "interface",
    "keys",
    "leapfile",
    "leapsmearinterval",
    "limit",
    "logconfig",
    "logfile",
    "manycastclient",
    "manycastserver",
    "mdnstries",
    "mru",
    "multicastclient",
    "nic",
    "nonvolatile",
    "phone",
    "pidfile",
    "refclock",
    "requestkey",
    "reset",
    "rlimit",
    "saveconfigdir",
    "setvar",
    "statistics",
    "statsdir",
    "tinker",
    "trap",
    "trustedkey",
    "ttl",
    "unrestrict",
];
const FACILITIES: &[&str] = &[
    "auth",
    "bclient",
    "calibrate",
    "kernel",
    "mode7",
    "monitor",
    "ntp",
    "stats",
];
const SELECTION: &[&str] = &[
    "beacon",
    "ceiling",
    "cohort",
    "floor",
    "maxclock",
    "maxdist",
    "minclock",
    "mindist",
    "orphan",
    "orphanwait",
];
/// Restrictions on requests. This client does not answer requests.
const REQUESTS: &[&str] = &[
    "epeer",
    "flake",
    "kod",
    "limited",
    "lowpriotrap",
    "mssntp",
    "noepeer",
    "nomodify",
    "nomrulist",
    "non-ntpport",
    "nopeer",
    "noquery",
    "notrap",
    "ntpport",
    "version",
];
/// Restrictions that also cover the replies of time servers.
const REPLIES: &[&str] = &["ignore", "noserve", "notrust"];
const AUTHENTICATION: &[&str] = &[
    "aead", "ask", "autokey", "ca", "cert", "key", "noval", "nts", "require",
];

fn find(table: &[&'static str], word: &[u8]) -> Option<&'static str> {
    table.iter().copied().find(|name| name.as_bytes() == word)
}
fn number(word: Option<&[u8]>, range: std::ops::RangeInclusive<usize>) -> Option<usize> {
    let value = std::str::from_utf8(word?).ok()?.parse().ok()?;
    range.contains(&value).then_some(value)
}

struct Reader<'a> {
    warn: &'a mut dyn FnMut(String),
    /// Where the current line is, for messages.
    place: String,
    budget: u64,
    sources: usize,
    servers: Vec<Association>,
    pools: Vec<Association>,
    minsane: usize,
    last: io::Error,
}

/// Read a configuration and pass on a warning for each word it ignores.
pub(super) fn load(path: &OsStr, warn: &mut dyn FnMut(String)) -> io::Result<Config> {
    let mut reader = Reader {
        warn,
        place: String::new(),
        budget: LIMIT,
        sources: 0,
        servers: Vec::new(),
        pools: Vec::new(),
        minsane: 1,
        last: io::Error::other("no time servers configured"),
    };
    reader.file(Path::new(path), 0)?;
    // A pool offers any number of addresses. Servers named one by one come
    // first, and the pools fill the places that remain.
    let mut peers = reader.servers;
    if peers.len() > MAX_PEERS {
        return Err(io::Error::other("more than 16 time server addresses"));
    }
    for peer in reader.pools {
        if peers.len() < MAX_PEERS && !known(&peers, &peer) {
            peers.push(peer);
        }
    }
    let dhcp = reader.sources == 0;
    if peers.is_empty() && !dhcp {
        return Err(reader.last);
    }
    Ok(Config {
        peers,
        minsane: reader.minsane,
        dhcp,
    })
}
fn known(peers: &[Association], peer: &Association) -> bool {
    peers.iter().any(|p| p.address.ip() == peer.address.ip())
}

impl Reader<'_> {
    fn invalid(&self, reason: &str) -> io::Error {
        io::Error::other(format!("{}: {reason}", self.place))
    }
    fn unknown(&self, word: &[u8]) -> io::Error {
        use std::os::unix::ffi::OsStrExt;
        let word = bu_quote::locale(OsStr::from_bytes(word));
        self.invalid(&format!("invalid or misplaced word {word}"))
    }
    fn ignore(&mut self, word: &str) {
        (self.warn)(format!(
            "{}: {word} has no effect here, ignored",
            self.place
        ));
    }
    fn refuse(&self, word: &str, reason: &str) -> io::Error {
        self.invalid(&format!("{word} {reason}"))
    }

    /// ntp.conf(5): a directory stands for its files with the extension .conf.
    /// Read them in the order of their names.
    fn include(&mut self, path: &Path, depth: usize) -> io::Result<()> {
        if !path.is_dir() {
            return self.file(path, depth);
        }
        let mut files = Vec::new();
        for entry in std::fs::read_dir(path)? {
            let file = entry?.path();
            if file.extension() == Some(OsStr::new("conf")) && !file.is_dir() {
                files.push(file);
            }
        }
        files.sort();
        files.iter().try_for_each(|file| self.file(file, depth))
    }

    fn file(&mut self, path: &Path, depth: usize) -> io::Result<()> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(self.budget + 1)
            .read_to_end(&mut bytes)?;
        self.budget = self
            .budget
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("configuration exceeds 64 KiB"))?;
        for (line, body) in bytes.split(|&b| b == b'\n').enumerate() {
            self.place = format!("line {}", line + 1);
            if depth > 0 {
                let name = bu_quote::locale(path.as_os_str());
                self.place = format!("{name} line {}", line + 1);
            }
            let mut fields = bu_inet::fields(body);
            let Some(kind) = fields.next() else { continue };
            match kind {
                b"server" | b"peer" => self.source(&mut fields, false)?,
                b"pool" => self.source(&mut fields, true)?,
                b"restrict" => self.restrict(&mut fields)?,
                b"tos" => self.selection(&mut fields)?,
                b"enable" | b"disable" => {
                    for word in fields {
                        let name = find(FACILITIES, word).ok_or_else(|| self.unknown(word))?;
                        if (kind, name) == (b"disable", "ntp") {
                            return Err(self.refuse(
                                "disable ntp",
                                "asks to leave the clock alone, and this client only sets it",
                            ));
                        }
                        self.ignore(name);
                    }
                }
                b"includefile" => {
                    use std::os::unix::ffi::OsStrExt;
                    let name = fields
                        .next()
                        .ok_or_else(|| self.invalid("missing file name"))?;
                    if depth == MAX_DEPTH {
                        return Err(self.invalid("too many nested files"));
                    }
                    // A relative name starts at the including file's directory.
                    let name = path
                        .parent()
                        .unwrap_or(Path::new(""))
                        .join(OsStr::from_bytes(name));
                    let place = self.place.clone();
                    self.include(&name, depth + 1)
                        .map_err(|e| io::Error::new(e.kind(), format!("{place}: {e}")))?;
                }
                b"nts" | b"crypto" => return Err(self.unauthenticated(kind)),
                _ => match find(IGNORED, kind) {
                    Some(word) => self.ignore(word),
                    None => return Err(self.unknown(kind)),
                },
            }
        }
        Ok(())
    }

    fn unauthenticated(&self, word: &[u8]) -> io::Error {
        self.refuse(
            &String::from_utf8_lossy(word),
            "asks for authenticated time, which this client does not support",
        )
    }

    fn restrict(&mut self, fields: &mut dyn Iterator<Item = &[u8]>) -> io::Result<()> {
        let mut address = fields.next();
        if matches!(address, Some(b"-4" | b"-6")) {
            address = fields.next();
        }
        if address.is_none() {
            return Err(self.invalid("missing address"));
        }
        while let Some(word) = fields.next() {
            if word == b"mask" || word == b"ippeerlimit" {
                fields.next().ok_or_else(|| self.invalid("missing value"))?;
            } else if let Some(word) = find(REPLIES, word) {
                return Err(self.refuse(
                    word,
                    "limits which time servers to accept, which this client does not support",
                ));
            } else if find(REQUESTS, word).is_none() {
                return Err(self.unknown(word));
            }
        }
        self.ignore("restrict");
        Ok(())
    }

    fn selection(&mut self, fields: &mut dyn Iterator<Item = &[u8]>) -> io::Result<()> {
        while let Some(word) = fields.next() {
            let value = fields.next();
            if word == b"minsane" {
                self.minsane = number(value, 0..=MAX_PEERS)
                    .ok_or_else(|| self.invalid("minsane needs a count up to 16"))?;
                continue;
            }
            let name = find(SELECTION, word).ok_or_else(|| self.unknown(word))?;
            if value.is_none() {
                return Err(self.invalid("missing value"));
            }
            self.ignore(name);
        }
        Ok(())
    }

    fn source(&mut self, fields: &mut dyn Iterator<Item = &[u8]>, pool: bool) -> io::Result<()> {
        self.sources += 1;
        if self.sources > MAX_PEERS {
            return Err(io::Error::other("more than 16 time sources"));
        }
        let mut host = fields.next();
        let mut family = None;
        if let Some(word @ (b"-4" | b"-6")) = host {
            family = Some(word == b"-4");
            host = fields.next();
        }
        let host = host.ok_or_else(|| self.invalid("missing address"))?;
        let mut port = 123;
        let mut iburst = false;
        let mut selected = true;
        while let Some(option) = fields.next() {
            match option {
                b"port" => {
                    port = number(fields.next(), 1..=65535)
                        .ok_or_else(|| self.invalid("port needs a number from 1 to 65535"))?
                        as u16;
                }
                b"iburst" => iburst = true,
                b"burst" => self.ignore("burst"),
                b"prefer" => self.ignore("prefer"),
                b"preempt" => self.ignore("preempt"),
                b"true" => self.ignore("true"),
                b"xleave" => self.ignore("xleave"),
                // The poll interval is 64 seconds, or longer at a server's
                // request. RFC 5905 section 7.2 ends at 17, ntp.conf(5) at 0.
                b"minpoll" | b"maxpoll" => {
                    number(fields.next(), 0..=17)
                        .ok_or_else(|| self.invalid("a poll exponent is from 0 to 17"))?;
                    self.ignore(if option == b"minpoll" {
                        "minpoll"
                    } else {
                        "maxpoll"
                    });
                }
                b"version" => {
                    number(fields.next(), 1..=4)
                        .ok_or_else(|| self.invalid("version is from 1 to 4"))?;
                    self.ignore("version");
                }
                b"bias" | b"mode" | b"ttl" => {
                    fields.next().ok_or_else(|| self.invalid("missing value"))?;
                    self.ignore(match option {
                        b"bias" => "bias",
                        b"mode" => "mode",
                        _ => "ttl",
                    });
                }
                // Watched for display only, so leave its time out.
                b"noselect" => selected = false,
                _ if find(AUTHENTICATION, option).is_some() => {
                    return Err(self.unauthenticated(option))
                }
                _ => return Err(self.unknown(option)),
            }
        }
        if !selected {
            (self.warn)(format!("{}: noselect, server not used", self.place));
            return Ok(());
        }
        // Addresses of the form 127.127.t.u name reference clock drivers.
        if matches!(bu_inet::parse_ip(host), Some(IpAddr::V4(ip)) if ip.octets()[..2] == [127, 127])
        {
            (self.warn)(format!("{}: reference clock not used", self.place));
            return Ok(());
        }
        let addresses = match bu_inet::endpoints(host, port) {
            Ok(addresses) => addresses,
            Err(error) => {
                self.last = error;
                return Ok(());
            }
        };
        for address in addresses {
            if family.is_some_and(|v4| v4 != address.is_ipv4()) {
                continue;
            }
            if address.ip().is_unspecified()
                || address.ip().is_multicast()
                || matches!(address.ip(), IpAddr::V4(ip) if ip.is_broadcast())
            {
                return Err(self.invalid("not a unicast address"));
            }
            let peer = Association {
                address,
                iburst,
                disabled: false,
                poll: 6,
                skip: 0,
            };
            let peers = if pool {
                &mut self.pools
            } else {
                &mut self.servers
            };
            if !known(peers, &peer) {
                peers.push(peer);
            }
            if !pool {
                break;
            }
        }
        Ok(())
    }
}
