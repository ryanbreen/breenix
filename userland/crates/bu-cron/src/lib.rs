//! Personal crontab(5) records. Each job sees only preceding assignments.
#![forbid(unsafe_code)]
pub mod anacron;
pub mod rotate;
pub mod spool;
use bu_time::{Timestamp, Zone};
use std::{collections::BTreeMap, io};
pub type Env = BTreeMap<Vec<u8>, Vec<u8>>;
pub struct Job {
    pub env: Env,
    pub command: Vec<u8>,
    pub input: Vec<u8>,
    calendar: Option<Calendar>,
    zone: Zone,
}
struct Calendar {
    bits: [u64; 5],
    either: bool,
    fixed: bool,
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid crontab")
}
fn value(s: &[u8], field: usize) -> Option<u8> {
    let names: &[u8] = match field {
        3 => b"janfebmaraprmayjunjulaugsepoctnovdec",
        4 => b"sunmontuewedthufrisat",
        _ => b"",
    };
    if let Some(i) = names.chunks(3).position(|n| n.eq_ignore_ascii_case(s)) {
        return Some(i as u8 + u8::from(field == 3));
    }
    if !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}
fn mask(s: &[u8], field: usize) -> Option<u64> {
    let (min, max) = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)][field];
    let mut bits = 0;
    for part in s.split(|&c| c == b',') {
        let mut parts = part.split(|&c| c == b'/');
        let range = parts.next()?;
        let step = match parts.next() {
            None => 1,
            Some(s) if range == b"*" || range.contains(&b'-') => value(s, 0)?,
            _ => return None,
        };
        if step == 0 || parts.next().is_some() {
            return None;
        }
        let (start, end) = if range == b"*" {
            (min, max)
        } else if let Some(i) = range.iter().position(|&c| c == b'-') {
            (value(&range[..i], field)?, value(&range[i + 1..], field)?)
        } else {
            let n = value(range, field)?;
            (n, n)
        };
        if start < min || end > max || end < start {
            return None;
        }
        for n in (start..=end).step_by(step.into()) {
            bits |= 1 << if field == 4 { n % 7 } else { n };
        }
    }
    Some(bits)
}
fn token<'a>(line: &mut &'a [u8]) -> Option<&'a [u8]> {
    let i = line.iter().position(u8::is_ascii_whitespace)?;
    let word = &line[..i];
    *line = line[i..].trim_ascii_start();
    Some(word)
}
fn command(line: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut cmd = Vec::new();
    let mut stdin = Vec::new();
    let mut output = &mut cmd;
    let mut redirected = false;
    let mut it = line.iter().copied().peekable();
    while let Some(c) = it.next() {
        match c {
            b'\\' => {
                if it.peek() != Some(&b'%') {
                    output.push(c)
                }
                if let Some(next) = it.next() {
                    output.push(next)
                }
            }
            b'%' if !redirected => {
                redirected = true;
                output = &mut stdin
            }
            b'%' => output.push(b'\n'),
            _ => output.push(c),
        }
    }
    if !stdin.is_empty() && !stdin.ends_with(b"\n") {
        stdin.push(b'\n')
    }
    (cmd, stdin)
}
fn entry(mut line: &[u8], env: &Env) -> Option<Job> {
    let special = line.starts_with(b"@");
    let mut spec = if special {
        match token(&mut line)? {
            b"@reboot" => b"".as_slice(),
            b"@yearly" | b"@annually" => b"0 0 1 1 * ",
            b"@monthly" => b"0 0 1 * * ",
            b"@weekly" => b"0 0 * * 0 ",
            b"@daily" | b"@midnight" => b"0 0 * * * ",
            b"@hourly" => b"0 * * * * ",
            _ => return None,
        }
    } else {
        line
    };
    let calendar = if spec.is_empty() {
        None
    } else {
        let mut bits = [0; 5];
        let mut either = true;
        let mut fixed = true;
        for (i, slot) in bits.iter_mut().enumerate() {
            let word = token(&mut spec)?;
            if i < 2 && word.contains(&b'*') {
                fixed = false
            }
            if (i == 2 || i == 4) && word.starts_with(b"*") {
                either = false
            }
            *slot = mask(word, i)?;
        }
        if !special {
            line = spec
        }
        Some(Calendar {
            bits,
            either,
            fixed,
        })
    };
    let (command, input) = command(line);
    if command.is_empty() || command.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let zone = match env.get(b"CRON_TZ".as_slice()) {
        Some(tz) => Zone::load(Some(std::str::from_utf8(tz).ok()?)),
        None => Zone::load(std::env::var("TZ").ok().as_deref()),
    }
    .ok()?;
    Some(Job {
        env: env.clone(),
        calendar,
        command,
        input,
        zone,
    })
}
pub fn parse(data: &[u8]) -> io::Result<Vec<Job>> {
    if data.contains(&0) || (!data.is_empty() && !data.ends_with(b"\n")) {
        return Err(invalid());
    }
    let mut env = Env::new();
    let mut jobs = Vec::new();
    let mut size = 0usize;
    for line in data.split(|&b| b == b'\n').map(<[u8]>::trim_ascii_start) {
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if let Some(i) = line.iter().position(|&c| c == b'=') {
            let key = line[..i].trim_ascii_end();
            if !key.is_empty() && key.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                let mut val = line[i + 1..].trim_ascii();
                if matches!(val.first(), Some(b'\'' | b'"')) {
                    if val.len() < 2 || val.last() != val.first() {
                        return Err(invalid());
                    }
                    val = &val[1..val.len() - 1];
                }
                env.insert(key.to_vec(), val.to_vec());
                continue;
            }
        }
        size += env
            .iter()
            .map(|(k, v)| 64 + k.len() + v.len())
            .sum::<usize>();
        if size > 4 * 1024 * 1024 || jobs.len() >= 1000 {
            return Err(invalid());
        }
        jobs.push(entry(line, &env).ok_or_else(invalid)?)
    }
    Ok(jobs)
}
impl Job {
    // cron(8) treats a wall-clock change under three hours specially
    // for fixed hours and minutes. An empty history is daemon startup.
    pub fn scheduled(&self, times: &[i64]) -> io::Result<bool> {
        let Some((&now, past)) = times.split_last() else {
            return Ok(self.reboot());
        };
        if past.is_empty() || !self.calendar.as_ref().is_some_and(|c| c.fixed) {
            return self.due(now);
        }
        let mut high = None::<i64>;
        for &t in past {
            let minute = self.local_minute(t)?;
            high = Some(match high {
                Some(last) if minute.abs_diff(last) < 180 => minute.max(last),
                _ => minute,
            });
        }
        let current = self.local_minute(now)?;
        let last = high.ok_or_else(invalid)?;
        if current.abs_diff(last) >= 180 {
            return self.due(now);
        }
        let utc = Zone::utc();
        for minute in last + 1..=current {
            if self.matches(&utc, minute * 60)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn local_minute(&self, t: i64) -> io::Result<i64> {
        let offset = self
            .zone
            .format(Timestamp::new(t, 0).map_err(|_| invalid())?, "%z")
            .map_err(|_| invalid())?;
        let n = offset.parse::<i64>().map_err(|_| invalid())?;
        Ok(t.div_euclid(60) + (n / 100) * 60 + n % 100)
    }
    pub fn reboot(&self) -> bool {
        self.calendar.is_none()
    }
    pub fn due(&self, seconds: i64) -> io::Result<bool> {
        self.matches(&self.zone, seconds)
    }
    fn matches(&self, zone: &Zone, seconds: i64) -> io::Result<bool> {
        let Some(c) = &self.calendar else {
            return Ok(false);
        };
        let date = zone
            .format(
                Timestamp::new(seconds, 0).map_err(|_| invalid())?,
                "%M %H %d %m %w",
            )
            .map_err(|_| invalid())?;
        let mut hits = [false; 5];
        for ((hit, mask), v) in hits
            .iter_mut()
            .zip(c.bits)
            .zip(date.split_ascii_whitespace())
        {
            let n = v.parse::<u8>().map_err(|_| invalid())?;
            *hit = mask & (1 << n) != 0;
        }
        let [min, hour, dom, month, dow] = hits;
        Ok(min && hour && month && if c.either { dom || dow } else { dom && dow })
    }
    /// Search actual minute boundaries so skipped wall times never fire.
    pub fn next_after(&self, seconds: i64, minutes: u32) -> io::Result<Option<i64>> {
        if self.reboot() {
            return Ok(None);
        }
        let mut t = seconds
            .checked_sub(seconds.rem_euclid(60))
            .ok_or_else(invalid)?;
        for _ in 0..minutes {
            t = t.checked_add(60).ok_or_else(invalid)?;
            if self.due(t)? {
                return Ok(Some(t));
            }
        }
        Ok(None)
    }
}
