use super::*;
use std::collections::BTreeMap;
#[derive(Default)]
pub(super) struct Database {
    pub zones: BTreeMap<Vec<u8>, Vec<Era>>,
    pub links: BTreeMap<Vec<u8>, Vec<u8>>,
    rules: BTreeMap<Vec<u8>, Vec<Rule>>,
}
fn fields(line: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut words = Vec::new();
    let mut word = Vec::new();
    let mut quoted = false;
    if line.len() >= 2048 || line.contains(&0) {
        return Err(BAD);
    }
    for &b in line {
        if b == b'"' {
            quoted = !quoted
        } else if !quoted && b == b'#' {
            break;
        } else if !quoted && (b.is_ascii_whitespace() || b == 11) {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word))
            }
        } else {
            word.push(b)
        }
    }
    if quoted {
        return Err("unmatched quote");
    }
    if !word.is_empty() {
        words.push(word)
    }
    Ok(words)
}
pub(super) fn safe(name: &[u8]) -> bool {
    name.split(|&c| c == b'/')
        .all(|part| !matches!(part, b"" | b"." | b".."))
}
fn ascii(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| BAD)
}
fn suffix<'a>(s: &'a str, allowed: &[u8]) -> (&'a str, u8) {
    match s.as_bytes().last() {
        Some(c) if allowed.contains(c) => (&s[..s.len() - 1], *c),
        _ => (s, 0),
    }
}
fn year(s: &str) -> Result<i64> {
    number(s, -10000, 10000)
}
#[derive(Clone, Copy)]
pub(super) struct When {
    pub month: i64,
    pub on: On,
    pub time: i64,
    pub basis: u8,
}
impl When {
    fn parse(f: &[Vec<u8>]) -> Result<Self> {
        let field = |i: usize, fallback: &'static str| f.get(i).map_or(Ok(fallback), |b| ascii(b));
        let (time, basis) = suffix(field(2, "0")?, b"wsugz");
        Ok(Self {
            month: keyword(field(0, "Jan")?, &MONTHS)? + 1,
            on: On::parse(field(1, "1")?)?,
            time: clock(time)?,
            basis,
        })
    }
    pub(super) fn nominal(&self, y: i64) -> i64 {
        self.on.date(y, self.month) + self.time
    }
    pub fn subtract(&self, base: i64, save: i64) -> i64 {
        match self.basis {
            b'u' | b'g' | b'z' => 0,
            b's' => base,
            _ => base + save,
        }
    }
}
#[derive(Default)]
pub(super) struct Save {
    pub seconds: i64,
    pub dst: bool,
    letters: Vec<u8>,
}
impl Save {
    fn parse(s: &str, letters: &[u8]) -> Result<Self> {
        let (s, flag) = suffix(s, b"sd");
        let seconds = clock(s)?;
        Ok(Self {
            seconds,
            dst: flag == b'd' || flag == 0 && seconds != 0,
            letters: if letters == b"-" {
                vec![]
            } else {
                letters.to_vec()
            },
        })
    }
}
pub(super) struct Rule {
    pub from: i64,
    pub to: i64,
    pub when: When,
    pub save: Save,
}
pub(super) struct Era {
    pub base: i64,
    rules: Vec<u8>,
    format: Vec<u8>,
    until: Option<(i64, When)>,
}
impl Era {
    pub fn kind(&self, save: &Save) -> Kind {
        let offset = self.base + save.seconds;
        let dst = save.dst;
        let mut name = self.format.clone();
        if let Some(i) = name.iter().position(|&b| b == b'/') {
            name = if dst {
                name[i + 1..].to_vec()
            } else {
                name[..i].to_vec()
            };
        } else if let Some(i) = name.windows(2).position(|s| s == b"%s") {
            name.splice(i..i + 2, save.letters.iter().copied());
        } else if name == b"%z" {
            name = numeric(offset).into_bytes()
        }
        Kind { offset, dst, name }
    }
}
impl Database {
    pub fn parse(&mut self, data: &[u8]) -> Result<()> {
        let mut continuation = None;
        for line in data.split(|&b| b == b'\n') {
            let f = fields(line)?;
            if f.is_empty() {
                continue;
            }
            let (name, f) = if let Some(name) = continuation.take() {
                (name, &f[..])
            } else {
                match keyword(ascii(&f[0])?, &["Zone", "Rule", "Link"])? {
                    0 if f.len() >= 5 && safe(&f[1]) => {
                        if self.zones.contains_key(&f[1]) {
                            return Err("duplicate zone");
                        }
                        (f[1].clone(), &f[2..])
                    }
                    1 if f.len() == 10 && f[4] == b"-" => {
                        let from = year(ascii(&f[2])?)?;
                        let high = ascii(&f[3])?;
                        let to = match keyword(high, &["only", "maximum"]) {
                            Ok(0) => from,
                            Ok(_) => i64::MAX,
                            Err(_) => year(high)?,
                        };
                        if to < from {
                            return Err(BAD);
                        }
                        self.rules.entry(f[1].clone()).or_default().push(Rule {
                            from,
                            to,
                            when: When::parse(&f[5..8])?,
                            save: Save::parse(ascii(&f[8])?, &f[9])?,
                        });
                        continue;
                    }
                    2 if f.len() == 3 && safe(&f[1]) && safe(&f[2]) => {
                        self.links.insert(f[2].clone(), f[1].clone());
                        continue;
                    }
                    _ => return Err(BAD),
                }
            };
            if !(3..=7).contains(&f.len()) {
                return Err(BAD);
            }
            let until = if f.len() > 3 {
                continuation = Some(name.clone());
                Some((year(ascii(&f[3])?)?, When::parse(&f[4..])?))
            } else {
                None
            };
            self.zones.entry(name).or_default().push(Era {
                base: clock(ascii(&f[0])?)?,
                rules: f[1].clone(),
                format: f[2].clone(),
                until,
            });
        }
        if continuation.is_some() {
            return Err("expected continuation line");
        }
        Ok(())
    }
    pub fn compile(&self, name: &[u8], through: i64) -> Result<Zone> {
        let mut z = Zone::new(Kind::unknown());
        let mut start = i64::MIN;
        for era in self.zones.get(name).ok_or(BAD)? {
            let rules = self.rules.get(&era.rules).map(Vec::as_slice).unwrap_or(&[]);
            let initial = if rules.is_empty() {
                Save::parse(ascii(&era.rules)?, b"-")?
            } else {
                Save {
                    letters: rules
                        .iter()
                        .filter(|r| !r.save.dst)
                        .min_by_key(|r| r.when.nominal(r.from))
                        .map(|r| r.save.letters.clone())
                        .unwrap_or_default(),
                    ..Save::default()
                }
            };
            let mut save = &initial;
            let base = era.base;
            let until = |s: &Save| {
                era.until.map_or(i64::MAX, |(y, w)| {
                    w.nominal(y) - w.subtract(base, s.seconds)
                })
            };
            let mut horizon = through;
            let mut last_exception = i64::MIN;
            if let Some((y, _)) = era.until {
                horizon = y + 1
            } else {
                for r in rules {
                    horizon = horizon.max(if r.to == i64::MAX {
                        r.from + 1
                    } else {
                        r.to + 1
                    })
                }
                if let Some((text, missing)) = posix::footer(era, rules) {
                    z.tail = text;
                    last_exception = missing;
                } else {
                    horizon = horizon.max(2501)
                }
            }
            let mut events = Vec::new();
            for r in rules {
                for y in r.from..=r.to.min(horizon) {
                    if events.len() >= 1_000_000 {
                        return Err("too many transitions");
                    }
                    events.push((r.when.nominal(y), r))
                }
            }
            events.sort_by_key(|p| p.0);
            z.change(start, era.kind(save));
            let mut last = i64::MIN;
            for (nominal, r) in events {
                let mut t = nominal - r.when.subtract(base, save.seconds);
                if t >= until(save) {
                    break;
                }
                if t <= last {
                    return Err("conflicting zone rules");
                }
                last = t;
                // A simultaneous spring advance can cancel a move west.
                if start != i64::MIN
                    && t > start
                    && t <= start + z.at(start - 1).offset - base - save.seconds
                    && matches!(r.when.basis, 0 | b'w' | b's')
                {
                    t = start
                }
                if r.to != i64::MAX {
                    // A finite rule interrupts the annual cycle. Keep
                    // the next recurring transition as an explicit anchor.
                    last_exception = last_exception.max(t);
                    z.footer_start = None;
                } else if !z.tail.is_empty() && z.footer_start.is_none() && t > last_exception {
                    // A later era can enter the cycle between two rules.
                    // Only use its start if the preceding type agrees.
                    let in_cycle = start > last_exception
                        && rules.iter().any(|prev| {
                            prev.to == i64::MAX
                                && prev.save.dst != r.save.dst
                                && era.kind(&prev.save) == era.kind(save)
                        });
                    z.footer_start = Some(if in_cycle { start } else { t.max(start) });
                }
                save = &r.save;
                z.change(t.max(start), era.kind(save));
            }
            // The last finite rule can determine both the offset and
            // the letters. Only fall back to a fixed TZ string if no
            // open-ended rule can change that type again.
            if era.until.is_none() && z.tail.is_empty() {
                let final_type = era.kind(save);
                if rules
                    .iter()
                    .all(|r| r.to != i64::MAX || era.kind(&r.save) == final_type)
                {
                    z.tail = posix::fixed(&final_type).unwrap_or_default();
                }
            }
            let end = until(save);
            if end <= start {
                return Err("zone end times must increase");
            }
            start = end;
        }
        Ok(z)
    }
}
pub(super) fn leap_file(data: &[u8]) -> Result<Vec<(i64, i32, bool)>> {
    let mut entries = vec![];
    for line in data.split(|&b| b == b'\n') {
        let f = fields(line)?;
        if f.is_empty() || f[0] == b"Expires" {
            continue;
        }
        if f.len() != 7 || f[0] != b"Leap" {
            return Err(BAD);
        }
        let t = When::parse(&f[2..5])?.nominal(year(ascii(&f[1])?)?);
        let delta = match &f[5][..] {
            b"+" => 1,
            b"-" => -1,
            _ => return Err(BAD),
        };
        entries.push((
            t,
            delta,
            keyword(ascii(&f[6])?, &["Stationary", "Rolling"])? == 1,
        ))
    }
    entries.sort();
    Ok(entries)
}
