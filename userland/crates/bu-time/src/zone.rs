use super::*;
use Error::Zone as Bad;
#[derive(Debug, Clone)]
pub(super) struct Offset {
    pub name: String,
    pub east: i64,
    pub dst: bool,
}
#[derive(Debug, Clone)]
struct Rule {
    day: DateRule,
    time: i64,
}
#[derive(Debug, Clone)]
enum DateRule {
    Julian(i64),
    Ordinal(i64),
    Month(i64, i64, i64),
}
#[derive(Debug, Clone)]
struct Recurring {
    standard: usize,
    summer: Option<(Rule, Rule)>,
}
/// Parsed once and reusable across a listing.
#[derive(Debug, Clone)]
pub struct Zone {
    types: Vec<Offset>,
    transitions: Vec<(i64, usize)>,
    future: Option<Recurring>,
}
impl Rule {
    fn transition(&self, y: i64, before: i64) -> i64 {
        let d = match self.day {
            DateRule::Julian(n) => jan(y) + n - 1 + i64::from(leap(y) && n >= 60),
            DateRule::Ordinal(n) => jan(y) + n,
            DateRule::Month(m, w, k) => {
                let first = days(y, m, 1);
                let mut i = (k - weekday(first)).rem_euclid(7) + 7 * (w - 1);
                if i >= length(y, m) {
                    i -= 7
                }
                first + i
            }
        };
        d * DAY + self.time - before
    }
}

struct Cursor<'a>(&'a str);
impl Cursor<'_> {
    fn eat(&mut self, s: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(s) {
            self.0 = rest;
            true
        } else {
            false
        }
    }
    fn num(&mut self, min: i64, max: i64) -> Result<i64> {
        let n = self.0.bytes().take_while(u8::is_ascii_digit).count();
        let val = self.0[..n].parse().map_err(|_| Bad)?;
        self.0 = &self.0[n..];
        if (min..=max).contains(&val) {
            Ok(val)
        } else {
            Err(Bad)
        }
    }
    fn time(&mut self, max: i64) -> Result<i64> {
        let sign = if self.eat("-") {
            -1
        } else {
            self.eat("+");
            1
        };
        let mut n = self.num(0, max)? * 3600;
        if self.eat(":") {
            n += 60 * self.num(0, 59)?;
            if self.eat(":") {
                n += self.num(0, 59)?
            }
        }
        Ok(sign * n)
    }
    fn name(&mut self) -> Result<String> {
        let quoted = self.eat("<");
        let n = self
            .0
            .bytes()
            .take_while(|c| {
                c.is_ascii_alphabetic()
                    || quoted && (c.is_ascii_digit() || matches!(c, b'+' | b'-'))
            })
            .count();
        let name = &self.0[..n];
        self.0 = &self.0[n..];
        if n < 3 || quoted && !self.eat(">") {
            return Err(Bad);
        }
        Ok(name.into())
    }
    fn rule(&mut self) -> Result<Rule> {
        if !self.eat(",") {
            return Err(Bad);
        }
        let day = if self.eat("M") {
            let m = self.num(1, 12)?;
            if !self.eat(".") {
                return Err(Bad);
            }
            let w = self.num(1, 5)?;
            if !self.eat(".") {
                return Err(Bad);
            }
            DateRule::Month(m, w, self.num(0, 6)?)
        } else if self.eat("J") {
            DateRule::Julian(self.num(1, 365)?)
        } else {
            DateRule::Ordinal(self.num(0, 365)?)
        };
        Ok(Rule {
            day,
            time: if self.eat("/") { self.time(167)? } else { 7200 },
        })
    }
}
impl Zone {
    pub fn utc() -> Self {
        Self::fixed("UTC", 0)
    }
    pub(super) fn fixed(name: &str, east: i64) -> Self {
        Self {
            types: vec![Offset {
                name: name.into(),
                east,
                dst: false,
            }],
            transitions: vec![],
            future: None,
        }
    }
    /// None uses localtime if installed. Empty TZ explicitly requests UTC.
    pub fn load(tz: Option<&str>) -> Result<Self> {
        let Some(name) = tz else {
            return match std::fs::read("/etc/localtime") {
                Ok(bytes) => Self::tzif(&bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::utc()),
                _ => Err(Bad),
            };
        };
        let name = name.strip_prefix(':').unwrap_or(name);
        if matches!(name, "" | "UTC" | "UTC0") {
            return Ok(Self::utc());
        }
        if name.split('/').all(|p| !matches!(p, "" | "." | "..")) && !name.contains(',') {
            if let Ok(bytes) = std::fs::read(std::path::Path::new("/usr/share/zoneinfo").join(name))
            {
                return Self::tzif(&bytes);
            }
        }
        Self::posix(name)
    }
    /// POSIX offsets count westward. Store seconds east internally.
    pub fn posix(spec: &str) -> Result<Self> {
        let mut c = Cursor(spec);
        let name = c.name()?;
        let east = if c.0.is_empty() { 0 } else { -c.time(24)? };
        let mut z = Self::fixed(&name, east);
        if !c.0.is_empty() {
            let name = c.name()?;
            let east = if c.0.is_empty() || c.0.starts_with(',') {
                east + 3600
            } else {
                -c.time(24)?
            };
            z.types.push(Offset {
                name,
                east,
                dst: true,
            });
            if c.0.is_empty() {
                c = Cursor(",M3.2.0,M11.1.0")
            }
            z.future = Some(Recurring {
                standard: 0,
                summer: Some((c.rule()?, c.rule()?)),
            });
            if !c.0.is_empty() {
                return Err(Bad);
            }
        }
        Ok(z)
    }
    pub(super) fn at(&self, t: i64) -> &Offset {
        let n = self.transitions.partition_point(|&(time, _)| time <= t);
        if let Some(f) = &self.future {
            if self.transitions.last().is_none_or(|&(last, _)| t > last) {
                let a = &self.types[f.standard];
                if let Some((start, end)) = &f.summer {
                    let b = &self.types[f.standard + 1];
                    let y = civil(t.div_euclid(DAY)).0;
                    // Look across year boundaries for southern summers and signed rule times.
                    for year in y - 1..=y + 1 {
                        let lo = start.transition(year, a.east);
                        let mut hi = end.transition(year, b.east);
                        if hi < lo {
                            hi = end.transition(year + 1, b.east)
                        }
                        if (lo..hi).contains(&t) {
                            return b;
                        }
                    }
                }
                return a;
            }
        }
        &self.types[if n == 0 { 0 } else { self.transitions[n - 1].1 }]
    }
    pub(super) fn local(&self, wall: i64, dst: Option<bool>) -> Result<i64> {
        // A gap has no round trip. In a fold prefer the earlier instant.
        self.types
            .iter()
            .filter_map(|o| {
                let t = wall - o.east;
                let actual = self.at(t);
                (actual.east == o.east && dst.is_none_or(|d| d == actual.dst)).then_some(t)
            })
            .min()
            .ok_or(Error::Date)
    }
    pub(super) fn shifted(&self, wall: i64) -> Result<i64> {
        self.local(wall, None).or_else(|_| {
            // In a gap, applying the pre-transition offset lands after the
            // jump and applying the new offset lands before it.
            for before in &self.types {
                let t = wall - before.east;
                let after = self.at(t);
                if after.east > before.east && self.at(wall - after.east).east == before.east {
                    return Ok(t);
                }
            }
            Err(Error::Date)
        })
    }
    /// The midnight that starts the local day `days` after the one `t` is in.
    /// A day whose midnight a transition skips starts where the clock resumes.
    pub fn midnight(&self, t: Timestamp, days: i64) -> Result<Timestamp> {
        let day = (t.seconds() + self.at(t.seconds()).east).div_euclid(DAY) + days;
        Timestamp::new(self.shifted(day * DAY)?, 0)
    }
    pub(super) fn abbreviation(&self, s: &str, now: i64) -> Option<bool> {
        // Only the current and upcoming seasonal names are local. Older
        // TZif types must not shadow the parser's fixed zone names.
        let end = now + 366 * DAY;
        let first = self.transitions.partition_point(|&(t, _)| t <= now);
        let upcoming = self.transitions[first..]
            .iter()
            .take_while(|&&(t, _)| t <= end)
            .map(|&(_, i)| &self.types[i]);
        let recurring = self
            .future
            .iter()
            .filter(|_| self.transitions.last().is_none_or(|&(last, _)| last < end));
        std::iter::once(self.at(now))
            .chain(upcoming)
            .chain(recurring.flat_map(|f| &self.types[f.standard..]))
            .find(|o| o.name.eq_ignore_ascii_case(s))
            .map(|o| o.dst)
    }
}

/// TZif (tzfile(5)). Unix time excludes leap seconds.
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (part, rest) = self.0.split_at_checked(n).ok_or(Bad)?;
        self.0 = rest;
        Ok(part)
    }
    fn int(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn header(&mut self) -> Result<(u8, [usize; 6])> {
        let h = self.take(20)?;
        if &h[..4] != b"TZif" || !matches!(h[4], 0 | b'2'..=b'4') {
            return Err(Bad);
        }
        let mut counts = [0; 6];
        for n in &mut counts {
            *n = self.int()?.try_into().map_err(|_| Bad)?
        }
        Ok((h[4], counts))
    }
}
impl Zone {
    pub fn tzif(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader(bytes);
        let (version, mut counts) = r.header()?;
        let wide = version != 0;
        if wide {
            let [ut, std, leaps, times, kinds, names] = counts;
            r.take(ut + std + 8 * leaps + 5 * times + 6 * kinds + names)?;
            let (v, c) = r.header()?;
            if v != version {
                return Err(Bad);
            }
            counts = c;
        }
        let [ut, std, leaps, times, kinds, names] = counts;
        if !(1..=256).contains(&kinds) || leaps != 0 {
            return Err(Bad);
        }
        let mut transitions = Vec::new();
        for _ in 0..times {
            let t = if wide {
                i64::from_be_bytes(r.take(8)?.try_into().unwrap())
            } else {
                r.int()?.into()
            };
            if transitions.last().is_some_and(|&(prev, _)| t <= prev) {
                return Err(Bad);
            }
            transitions.push((t, 0))
        }
        for (_, index) in &mut transitions {
            *index = r.take(1)?[0] as usize;
            if *index >= kinds {
                return Err(Bad);
            }
        }
        let mut records = Reader(r.take(6 * kinds)?);
        let table = r.take(names)?;
        let mut types = Vec::new();
        for _ in 0..kinds {
            let east = records.int()?.into();
            let flags = records.take(2)?;
            let tail = table.get(flags[1] as usize..).ok_or(Bad)?;
            let end = tail.iter().position(|&b| b == 0).ok_or(Bad)?;
            let name = std::str::from_utf8(&tail[..end])
                .map_err(|_| Bad)?
                .to_string();
            types.push(Offset {
                east,
                name,
                dst: flags[0] != 0,
            })
        }
        r.take(std + ut)?;
        let mut future = None;
        if wide {
            let footer = std::str::from_utf8(r.0)
                .map_err(|_| Bad)?
                .strip_prefix('\n')
                .and_then(|s| s.strip_suffix('\n'))
                .ok_or(Bad)?;
            if !footer.is_empty() {
                let z = Self::posix(footer)?;
                future = Some(Recurring {
                    standard: types.len(),
                    summer: z.future.and_then(|f| f.summer),
                });
                types.extend(z.types);
            }
        }
        Ok(Self {
            types,
            transitions,
            future,
        })
    }
}
