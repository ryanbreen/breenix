//! The Date & Time pane's live state: the clock as `date` shows it in the
//! zone the desktop shows, that zone's name, whether network time is on
//! (/etc/breenix/network-time), the time servers the site file lists, the
//! time client's service as init publishes it (/run/breenix/services), and
//! its last synchronization this boot (/run/breenix/ntp-state). Each read is
//! of the system as it is now; a read that fails fails the pane, which then
//! shows the error. A file that does not exist is a state, not a failure.
use crate::network_time;
use crate::timeconf::{self, is_comment_or_blank};
use std::io::Read;
use std::process::{Command, Stdio};

const DATE: &str = "/bin/date";
const SERVICES: &str = "/run/breenix/services";
const NTP_STATE: &str = "/run/breenix/ntp-state";
/// The time client's service in init's table.
const NTP_SERVICE: &str = "ntp";
/// The clock as the pane reads it: date, time, the zone's abbreviation, and
/// its offset from UTC.
const CLOCK_FORMAT: &str = "+%Y-%m-%d %H:%M:%S %Z %z";

/// The time zone the desktop shows: /etc/localtime's, or without that file
/// the one in /etc/desktop-zone (`breengel::local_time`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Zone {
    /// Neither file names another zone.
    Utc,
    /// A link to a zone under /usr/share/zoneinfo, by its name there, or a
    /// rule in /etc/desktop-zone that `timeconf::RULES` names.
    Named(String),
    /// Another rule in /etc/desktop-zone, a `TZ` value.
    Rule(String),
    /// A link to somewhere else.
    Link(String),
    /// A file in place of a link: a zone, but not one with a name.
    File,
}

impl Zone {
    /// The zone's name, when it has one the pane can set again.
    pub fn name(&self) -> Option<&str> {
        match self {
            Zone::Utc => Some(timeconf::UTC),
            Zone::Named(name) => Some(name),
            Zone::Rule(_) | Zone::Link(_) | Zone::File => None,
        }
    }
    /// What the pane shows for it.
    pub fn shown(&self) -> String {
        match self {
            Zone::Rule(rule) => rule.clone(),
            Zone::Link(target) => format!("Linked to {target}"),
            Zone::File => "Set by the file /etc/localtime".into(),
            named => named.name().unwrap_or_default().to_string(),
        }
    }
}

/// The zone /etc/localtime's link target gives. Without that file it is
/// `desktop`, the `TZ` value of a desktop zone that is not UTC.
pub fn zone_of(link: Option<&str>, desktop: Option<&str>) -> Zone {
    let Some(target) = link else {
        let named = |rule| timeconf::RULES.iter().find(|(_, tz)| *tz == rule);
        return desktop.map_or(Zone::Utc, |rule| named(rule).map_or(Zone::Rule(rule.into()), |(name, _)| Zone::Named((*name).into())));
    };
    let prefix = format!("{}/", timeconf::ZONEINFO);
    match target.strip_prefix(&prefix) {
        Some(name) if timeconf::zone_name(name.as_bytes()).is_ok() => Zone::Named(name.to_string()),
        _ => Zone::Link(target.to_string()),
    }
}

/// The time client's service, from init's published state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Service {
    /// `running`, `stopped`, `done`, `waiting`, `backoff`, and the other
    /// states init names.
    pub state: String,
    /// Its process while it runs; 0 otherwise.
    pub pid: u32,
    /// How many times init has started it this boot.
    pub starts: u64,
}

/// The time client's synchronizations this boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sync {
    pub syncs: u64,
    /// When the last one was, in milliseconds of the monotonic clock.
    pub last_ms: u64,
    /// Where its servers came from: `site`, `dhcp`, or `manual`.
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateTime {
    /// As `CLOCK_FORMAT` gives it. The pane shows `local`.
    pub clock: String,
    /// Whether the desktop writes times with 24 hours.
    pub hours_24: bool,
    pub zone: Zone,
    pub network_time: bool,
    /// The site's time servers; an empty list means the servers DHCP gives.
    pub servers: Vec<String>,
    /// Absent when init does not supervise the time client.
    pub service: Option<Service>,
    /// Absent before the first synchronization this boot.
    pub sync: Option<Sync>,
    /// The monotonic clock at the read, in milliseconds.
    pub now_ms: u64,
}

impl DateTime {
    /// The date and the time of day as the desktop writes them, and the zone's short name.
    pub fn local(&self) -> (String, &str) {
        let mut words = self.clock.split(' ');
        let (date, time, zone) = (words.next().unwrap_or(""), words.next().unwrap_or(""), words.next().unwrap_or(""));
        let second = time.split(':').fold(0, |sum, part| sum * 60 + part.parse::<i64>().unwrap_or(0));
        (format!("{date} {}", libbui::clock::time_of_day(second, true, self.hours_24)), zone)
    }
}

/// The servers the time client reads from the site file: each word of each
/// line that is not a comment.
pub fn listed_servers(file: &[u8]) -> Vec<String> {
    file.split(|&b| b == b'\n')
        .filter(|line| !is_comment_or_blank(line))
        .flat_map(|line| line.split(u8::is_ascii_whitespace))
        .filter(|word| !word.is_empty())
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect()
}

/// The `service NAME key=value ...` line for `name` in init's published state.
pub fn parse_service(text: &str, name: &str) -> Option<Service> {
    for line in text.lines() {
        let mut words = line.split(' ');
        if words.next() != Some("service") || words.next() != Some(name) {
            continue;
        }
        let mut service = Service::default();
        for (key, value) in words.filter_map(|w| w.split_once('=')) {
            match key {
                "state" => service.state = value.to_string(),
                "pid" => service.pid = value.parse().unwrap_or(0),
                "starts" => service.starts = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        return Some(service);
    }
    None
}

/// The time client's state file: synchronizations, first and last (in
/// milliseconds of the monotonic clock), and the servers' source.
pub fn parse_sync(text: &str) -> Option<Sync> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    let [syncs, _first, last, source] = fields[..] else { return None };
    Some(Sync { syncs: syncs.parse().ok()?, last_ms: last.parse().ok()?, source: source.to_string() })
}

/// A file that may not exist, and its bytes if it does.
fn optional(path: &str) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// The names of the compiled zones under `/usr/share/zoneinfo`: files that begin `TZif`. Its
/// `posix` and `right` folders, which repeat the zones, are left out.
pub fn zones() -> Vec<String> {
    let mut out = Vec::new();
    let mut folders = vec![String::new()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(format!("{}/{folder}", timeconf::ZONEINFO)) else { continue };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else { continue };
            let name = if folder.is_empty() { name } else { format!("{folder}/{name}") };
            if timeconf::zone_name(name.as_bytes()).is_err() || name == "posix" || name == "right" {
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(name);
            } else if compiled(&entry.path()) {
                out.push(name);
            }
        }
    }
    out
}

fn compiled(path: &std::path::Path) -> bool {
    let mut magic = [0; 4];
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
        && std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic)).is_ok()
        && magic == *b"TZif"
}

/// The clock as `date` shows it in the zone `desktop`, or without one in the
/// system's.
fn clock(desktop: Option<&str>) -> Result<String, String> {
    // Not a zone the session's environment names: it may have changed since.
    let out = Command::new(DATE).arg(CLOCK_FORMAT).env_remove("TZ").envs(desktop.map(|zone| ("TZ", zone))).stdin(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| format!("{DATE}: {e}"))?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        return Err(text.lines().map(str::trim).rfind(|l| !l.is_empty()).map_or_else(|| format!("{DATE}: {}", out.status), str::to_string));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Read the live state; `now_ms` is the monotonic clock now, and `desktop` is
/// `breengel::local_time::session_zone`, and `hours_24` its `read_hours_24`,
/// both read now.
pub fn read(now_ms: u64, desktop: Option<&str>, hours_24: bool) -> Result<DateTime, String> {
    let clock = clock(desktop)?;
    let zone = match std::fs::read_link(timeconf::LOCALTIME) {
        Ok(target) => zone_of(Some(&target.to_string_lossy()), None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => zone_of(None, desktop),
        // A file that is not a link.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Zone::File,
        Err(e) => return Err(format!("{}: {e}", timeconf::LOCALTIME)),
    };
    let servers = listed_servers(&optional(timeconf::SNTP_SERVERS)?.unwrap_or_default());
    let service = optional(SERVICES)?.and_then(|text| parse_service(&String::from_utf8_lossy(&text), NTP_SERVICE));
    let sync = optional(NTP_STATE)?.and_then(|text| parse_sync(&String::from_utf8_lossy(&text)));
    Ok(DateTime { clock, hours_24, zone, network_time: network_time::is_on(), servers, service, sync, now_ms })
}
