use crate::{
    options::{Format, Options, FAC, LEVELS},
    record::Record,
};
use bu_time::{Timestamp, Zone};
use std::io::{self, Write};

/// Local clock = record's monotonic time plus the measured realtime
/// offset (dmesg(1) -T). Use signed microseconds across a second boundary.
pub struct Clock {
    pub zone: Zone,
    pub boot: i128,
    pub since: Option<i128>,
    pub until: Option<i128>,
}

fn stamp(us: i128) -> io::Result<Timestamp> {
    Timestamp::new(
        us.div_euclid(1_000_000) as i64,
        us.rem_euclid(1_000_000) as u32 * 1000,
    )
    .map_err(|_| io::Error::other("timestamp out of range"))
}

fn bound(zone: &Zone, s: &str, now: Timestamp) -> Option<Timestamp> {
    let s = s.trim();
    if matches!(s, "today" | "tomorrow" | "yesterday") {
        return zone.parse(&format!("{s} 00:00:00"), now).ok();
    }
    if s.len() == 14 && s.bytes().all(|b| b.is_ascii_digit()) {
        let (date, seconds) = s.split_at(12);
        return zone
            .parse_numeric(&format!("{date}.{seconds}"), now, true)
            .ok();
    }
    // Short offsets measure elapsed time, even across a clock change.
    let ago = s.strip_suffix(" ago");
    let offset = ago.unwrap_or(s);
    if ago.is_some() || offset.starts_with(['+', '-']) {
        let scale = match offset.as_bytes().last() {
            Some(b's') => 1,
            Some(b'm') => 60,
            Some(b'h') => 3600,
            Some(b'd') => 86400,
            Some(b'w') => 604800,
            _ => return zone.parse(s, now).ok(),
        };
        if let Ok(n) = offset[..offset.len() - 1].parse::<i64>() {
            let delta = n.checked_mul(if ago.is_some() { -scale } else { scale })?;
            return Timestamp::new(now.seconds().checked_add(delta)?, now.nanoseconds()).ok();
        }
    }
    zone.parse(s, now).ok()
}

impl Clock {
    pub fn new(o: &Options) -> crate::Result<Self> {
        let mut clock = Self {
            zone: Zone::utc(),
            boot: 0,
            since: None,
            until: None,
        };
        if o.since.is_none()
            && o.until.is_none()
            && (o.json
                || o.formats
                    .iter()
                    .all(|f| matches!(f, Format::Raw | Format::Delta)))
        {
            return Ok(clock);
        }
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "invalid system time")?
            .as_micros() as i128;
        let mono = bu_machine::klog::monotonic().map_err(|_| "cannot read monotonic clock")?;
        clock.boot = wall - i128::from(mono.tv_sec) * 1_000_000 - i128::from(mono.tv_nsec) / 1000;
        let tz = std::env::var_os("TZ");
        clock.zone = Zone::load(
            tz.as_deref()
                .map(|s| s.to_str().ok_or("invalid TZ"))
                .transpose()?,
        )
        .map_err(|_| "invalid TZ")?;
        let now = stamp(wall).map_err(|_| "invalid system time")?;
        let parse = |word: &std::ffi::OsStr| {
            word.to_str()
                .and_then(|s| bound(&clock.zone, s, now))
                .map(|t| i128::from(t.seconds()) * 1_000_000 + i128::from(t.nanoseconds() / 1000))
                .ok_or_else(|| crate::error_value("invalid time value \"", word, "\""))
        };
        clock.since = o.since.map(parse).transpose()?;
        clock.until = o.until.map(parse).transpose()?;
        Ok(clock)
    }

    fn time(&self, formats: &[Format], us: u64, prev: Option<u64>) -> io::Result<String> {
        use Format::*;
        let wall = self.boot + i128::from(us);
        let calendar = |fmt| {
            self.zone
                .format(stamp(wall)?, fmt)
                .map_err(|_| io::Error::other("invalid date"))
        };
        let elapsed = i128::from(us) - i128::from(prev.unwrap_or(us));
        let sign = if elapsed < 0 { "-" } else { "" };
        let delta = format!(
            "{sign}{}.{:06}",
            elapsed.abs() / 1_000_000,
            elapsed.abs() % 1_000_000
        );
        let paired = formats.iter().any(|f| matches!(f, Raw | Ctime)) && formats.contains(&Delta);
        let mut suffix = if paired {
            format!(" <{delta:>12}>")
        } else {
            String::new()
        };
        let mut out = String::new();
        for f in formats {
            let part = match f {
                Raw => format!("[{}{}] ", seconds(us), std::mem::take(&mut suffix)),
                Ctime => format!(
                    "[{}{}] ",
                    calendar("%a %b %e %T %Y")?,
                    std::mem::take(&mut suffix)
                ),
                Iso => calendar("%Y-%m-%dT%T,%6N%:z ")?,
                Delta if paired => continue,
                Delta => format!("[<{delta:>12}>] "),
                Rel if prev.is_some()
                    && (wall - elapsed).div_euclid(60_000_000) == wall.div_euclid(60_000_000) =>
                {
                    let signed = if elapsed < 0 {
                        delta.clone()
                    } else {
                        format!("+{delta}")
                    };
                    format!("[{signed:>11}] ")
                }
                Rel => calendar("[%b%e %H:%M] ")?,
            };
            out.push_str(&part);
        }
        Ok(out)
    }
}

// Field widths, indentation, JSON layout and SGR sequences from
// bcapture --linux (suite/golden/{device,formats,decoded,color}.out).
fn seconds(us: u64) -> String {
    format!("{:5}.{:06}", us / 1_000_000, us % 1_000_000)
}

fn paint(out: &mut Vec<u8>, code: &str, bytes: &[u8]) {
    if code.is_empty() || bytes.is_empty() {
        out.extend_from_slice(bytes);
        return;
    }
    out.extend_from_slice(b"\x1b[");
    out.extend_from_slice(code.as_bytes());
    out.push(b'm');
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\x1b[0m");
}

fn escaped(out: &mut Vec<u8>, bytes: &[u8], json: bool) -> io::Result<()> {
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' if json => out.extend_from_slice(b"\\\""),
                '\\' if json => out.extend_from_slice(b"\\\\"),
                '\n' if json => out.extend_from_slice(b"\\n"),
                '\t' if json => out.extend_from_slice(b"\\t"),
                '\r' if json => out.extend_from_slice(b"\\r"),
                '\t' | '\n' => out.push(c as u8),
                c if c.is_control() && json => write!(out, "\\u{:04x}", c as u32)?,
                c if c.is_control() => {
                    for b in c.encode_utf8(&mut [0; 4]).bytes() {
                        write!(out, "\\x{b:02x}")?;
                    }
                }
                _ => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
        for b in chunk.invalid() {
            if json {
                write!(out, "\\\\x{b:02x}")?;
            } else {
                write!(out, "\\x{b:02x}")?;
            }
        }
    }
    Ok(())
}

pub fn raw(out: &mut impl Write, data: &[u8], noescape: bool) -> io::Result<()> {
    if noescape {
        return out.write_all(data);
    }
    let mut buf = Vec::new();
    escaped(&mut buf, data, false)?;
    out.write_all(&buf)
}

pub struct Output<'a, W> {
    opts: &'a Options<'a>,
    clock: Clock,
    previous: Option<u64>,
    started: bool,
    out: W,
}

impl<'a, W: Write> Output<'a, W> {
    pub fn new(opts: &'a Options, clock: Clock, out: W) -> Self {
        Self {
            opts,
            clock,
            previous: None,
            started: false,
            out,
        }
    }

    pub fn record(&mut self, r: Record) -> io::Result<()> {
        let o = self.opts;
        let prev = self.previous.replace(r.us);
        let wall = self.clock.boot + i128::from(r.us);
        if !o.selected(r.pri)
            || self.clock.since.is_some_and(|n| wall < n)
            || self.clock.until.is_some_and(|n| wall > n)
        {
            return Ok(());
        }
        let level = r.pri % LEVELS.len();
        let name = LEVELS[level];
        let facility = FAC.get(r.pri / LEVELS.len()).copied().unwrap_or("unknown");
        let mut line = Vec::new();
        if o.json {
            if !self.started {
                line.extend_from_slice(b"{\n   \"dmesg\": [\n      ");
            } else {
                line.push(b',');
            }
            self.started = true;
            line.extend_from_slice(b"{\n");
            if o.decode {
                writeln!(
                    line,
                    "         \"fac\": \"{facility}\",\n         \"pri\": \"{name}\","
                )?;
            } else {
                writeln!(line, "         \"pri\": {},", r.pri)?;
            }
            write!(
                line,
                "         \"time\": {},\n         \"msg\": \"",
                seconds(r.us)
            )?;
            escaped(&mut line, &r.text, true)?;
            line.extend_from_slice(b"\"\n      }");
        } else {
            if o.decode {
                write!(line, "{facility:<6}:{name:<6}: ")?;
            }
            if o.raw {
                write!(line, "<{}>", r.pri)?;
            }
            let ts = self.clock.time(&o.formats, r.us, prev)?;
            let width = line.len() + ts.len();
            paint(&mut line, if o.color { "32" } else { "" }, ts.as_bytes());
            let mut body = Vec::new();
            for (i, part) in r.text.split(|&b| b == b'\n').enumerate() {
                if i != 0 {
                    body.push(b'\n');
                    if o.prefix {
                        body.extend_from_slice(&line);
                    } else {
                        body.resize(body.len() + width, b' ');
                    }
                }
                if o.noescape {
                    body.extend_from_slice(part);
                } else {
                    escaped(&mut body, part, false)?;
                }
            }
            let mut body = &body[..];
            let severity = if o.color {
                if let Some(n) = body.windows(2).position(|s| s == b": ") {
                    paint(&mut line, "33", &body[..n + 2]);
                    body = &body[n + 2..];
                }
                match level {
                    0..=3 => "31",
                    4 => "1",
                    _ => "",
                }
            } else {
                ""
            };
            paint(&mut line, severity, body);
            line.push(b'\n');
        }
        self.out.write_all(&line)?;
        if o.follow != crate::options::Follow::Off {
            self.out.flush()?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        if self.started {
            self.out.write_all(b"\n   ]\n}\n")?;
        }
        self.out.flush()
    }
}

#[test]
fn calendar_bounds_use_local_midnight_even_on_a_short_day() {
    let zone = Zone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    let now = Timestamp::new(1_772_985_600, 0).unwrap(); // 2026-03-08 16:00 UTC
    for (word, date) in [
        ("today", "2026-03-08 00:00:00"),
        ("tomorrow", "2026-03-09 00:00:00"),
        ("20261217213740", "2026-12-17 21:37:40"),
    ] {
        assert_eq!(
            bound(&zone, word, now),
            Some(zone.parse(date, now).unwrap()),
            "{word}"
        );
    }
}

#[test]
fn short_offsets_preserve_fractional_seconds() {
    let now = Timestamp::new(1_800_000_000, 123_456_000).unwrap();
    for (word, seconds) in [
        ("-1h", -3600),
        ("-30m", -1800),
        ("-2d", -172800),
        ("-90s", -90),
        ("-1w", -604800),
        ("1h ago", -3600),
        ("+5h", 18000),
    ] {
        let expected = Timestamp::new(now.seconds() + seconds, now.nanoseconds()).unwrap();
        assert_eq!(bound(&Zone::utc(), word, now), Some(expected), "{word}");
    }
}
