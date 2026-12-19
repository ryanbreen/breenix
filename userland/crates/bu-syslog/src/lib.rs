//! RFC 3164, RFC 5424, and inetutils syslog.conf(5).
#![forbid(unsafe_code)]
use bu_time::{Timestamp, Zone};
use std::{
    io,
    os::unix::net::UnixDatagram,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const SOCKET: &str = if cfg!(target_os = "macos") {
    "/var/run/syslog"
} else if cfg!(target_os = "freebsd") {
    "/var/run/log"
} else if cfg!(target_os = "breenix") {
    "/run/log"
} else {
    "/dev/log"
};
const FAC: &[&str] = &[
    "kern", "user", "mail", "daemon", "auth", "syslog", "lpr", "news", "uucp", "cron", "authpriv",
    "ftp", "ntp", "audit", "alert", "clock", "local0", "local1", "local2", "local3", "local4",
    "local5", "local6", "local7", "mark",
];
const LEVEL: &[&str] = &[
    "emerg", "alert", "crit", "err", "warning", "notice", "info", "debug",
];
fn lookup(s: &[u8], names: &[&str]) -> Option<u8> {
    let lower = s.to_ascii_lowercase();
    let key = match lower.as_slice() {
        b"warn" => b"warning",
        b"panic" => b"emerg".as_slice(),
        b"error" => b"err",
        b"security" => b"auth",
        other => other,
    };
    names
        .iter()
        .position(|name| name.as_bytes() == key)
        .map(|n| n as u8)
}
fn number(s: &[u8]) -> Option<u8> {
    std::str::from_utf8(s).ok()?.parse().ok()
}
pub fn priority(s: &[u8]) -> Option<u8> {
    if let Some(n) = number(s) {
        return (n < 192).then_some(n);
    }
    let (f, l) = match s.iter().position(|&x| x == b'.') {
        None => (1, s),
        Some(i) => (
            lookup(&s[..i], FAC).or_else(|| number(&s[..i]))?,
            &s[i + 1..],
        ),
    };
    let level = lookup(l, LEVEL).or_else(|| number(l))?;
    if f >= 24 || level >= 8 {
        return None;
    }
    Some(f * 8 + level)
}
pub struct Message<'a> {
    pub pri: u8,
    pub host: &'a [u8],
    pub stamp: &'a [u8],
    pub tag: &'a [u8],
    pub pid: &'a [u8],
    pub modern: bool,
}
impl Message<'_> {
    pub fn encode(&self, body: &[u8]) -> Vec<u8> {
        let mut v = format!("<{}>", self.pri).into_bytes();
        if self.modern {
            v.extend(b"1 ");
            for field in [self.stamp, self.host, self.tag, self.pid] {
                v.extend_from_slice(if field.is_empty() { b"-" } else { field });
                v.push(b' ')
            }
            v.extend(b"- - ");
        } else {
            for field in [self.stamp, self.host] {
                if !field.is_empty() {
                    v.extend(field);
                    v.push(b' ')
                }
            }
            v.extend(self.tag);
            if !self.pid.is_empty() {
                v.push(b'[');
                v.extend(self.pid);
                v.push(b']')
            }
            v.extend(b": ");
        }
        v.extend(body);
        v
    }
}
pub fn decode(bytes: &[u8]) -> (u8, &[u8]) {
    if let Some(rest) = bytes.strip_prefix(b"<") {
        if let Some(i) = rest.iter().take(4).position(|&b| b == b'>') {
            if let Some(pri) = number(&rest[..i]).filter(|&p| p < 192) {
                return (pri, &rest[i + 1..]);
            }
        }
    }
    (13, bytes)
}
pub fn stamp(modern: bool) -> io::Result<String> {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let instant = Timestamp::new(t.as_secs() as i64, t.subsec_nanos())
        .map_err(|_| io::ErrorKind::InvalidData)?;
    let zone = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    zone.format(
        instant,
        if modern {
            "%Y-%m-%dT%H:%M:%S.%6N%:z"
        } else {
            "%b %e %T"
        },
    )
    .map_err(|_| io::ErrorKind::InvalidData.into())
}
pub fn send(path: &Path, data: &[u8]) -> io::Result<()> {
    let sock = UnixDatagram::unbound()?;
    sock.send_to(data, path).map(|_| ())
}
pub fn local(pri: u8, tag: &[u8], body: &[u8]) -> io::Result<()> {
    send(
        Path::new(SOCKET),
        &Message {
            pri,
            stamp: stamp(false)?.as_bytes(),
            host: b"",
            tag,
            pid: b"",
            modern: false,
        }
        .encode(body),
    )
}
pub struct Rule {
    levels: [u8; 25],
    pub action: Vec<u8>,
}
impl Rule {
    pub fn matches(&self, p: u8) -> bool {
        self.levels
            .get(usize::from(p / 8))
            .is_some_and(|m| m & (1 << (p % 8)) != 0)
    }
    fn selector(&mut self, s: &[u8]) -> Option<()> {
        let dot = s.iter().position(|&c| c == b'.')?;
        let mut level = &s[dot + 1..];
        let exclude = level.starts_with(b"!");
        if exclude {
            level = &level[1..]
        }
        let exact = level.starts_with(b"=");
        if exact {
            level = &level[1..]
        }
        let mask = if level.eq_ignore_ascii_case(b"none") {
            0
        } else if level == b"*" {
            255
        } else {
            let l = lookup(level, LEVEL)?;
            if exact {
                1 << l
            } else {
                255 >> (7 - l)
            }
        };
        for f in s[..dot].split(|&b| b == b',') {
            let slots = if f == b"*" {
                &mut self.levels[..24]
            } else {
                std::slice::from_mut(&mut self.levels[lookup(f, FAC)? as usize])
            };
            for m in slots {
                if exclude {
                    *m &= !mask
                } else if exact {
                    *m |= mask
                } else {
                    *m = mask
                }
            }
        }
        Some(())
    }
}
pub fn rules(text: &[u8]) -> io::Result<Vec<Rule>> {
    let mut result = Vec::new();
    let mut logical = Vec::new();
    for physical in text.split(|&b| b == b'\n') {
        let part = physical.trim_ascii_start();
        if let Some(prefix) = part.strip_suffix(b"\\") {
            logical.extend_from_slice(prefix);
            continue;
        }
        logical.extend_from_slice(part);
        let bytes = std::mem::take(&mut logical);
        let line = bytes.trim_ascii();
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let i = line
            .iter()
            .position(u8::is_ascii_whitespace)
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut rule = Rule {
            levels: [0; 25],
            action: line[i..].trim_ascii().to_vec(),
        };
        for selector in line[..i].split(|&b| b == b';') {
            rule.selector(selector).ok_or(io::ErrorKind::InvalidData)?;
        }
        result.push(rule)
    }
    Ok(result)
}
