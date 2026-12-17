//! GNU tar manual, Modifying File and Member Names. A transform can
//! select member names (r), symbolic targets (s), and hard targets (h).
use super::*;
use bu_bytes::ByteSlice;
use bu_regex::{Options as RegexOptions, Regex};

// GNU tar 1.35 §6.2, file name escapes. The slash capture confirms
// that octal values use the low byte and a decoded NUL ends the name.
pub(super) fn unquote(name: &mut Vec<u8>) {
    let Some(mut read) = name.iter().position(|&b| b == b'\\') else {
        return;
    };
    let mut written = read;
    while read < name.len() {
        let mut byte = name[read];
        read += 1;
        if byte == b'\\' && read < name.len() {
            let escape = name[read];
            read += 1;
            byte = match escape {
                b'\\' => b'\\',
                b'a' => 7,
                b'b' => 8,
                b'f' => 12,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'v' => 11,
                b'?' => 127,
                b'0'..=b'7' => {
                    let mut value = escape - b'0';
                    for _ in 0..2 {
                        let Some(&next @ b'0'..=b'7') = name.get(read) else {
                            break;
                        };
                        value = (value << 3) | (next - b'0');
                        read += 1;
                    }
                    value
                }
                _ => {
                    name[written] = b'\\';
                    written += 1;
                    escape
                }
            };
        }
        if byte == 0 {
            break;
        }
        name[written] = byte;
        written += 1;
    }
    name.truncate(written);
}

pub struct Transform {
    re: Regex,
    replace: Vec<u8>,
    scope: [bool; 3],
    global: bool,
    start: usize,
}
fn part(input: &mut &[u8], sep: u8) -> Result<Vec<u8>> {
    let mut out = vec![];
    while let Some((&b, tail)) = input.split_first() {
        *input = tail;
        if b == sep {
            return Ok(out);
        }
        if b == b'\\' {
            let (&c, tail) = input
                .split_first()
                .ok_or_else(|| bad("unfinished escape"))?;
            *input = tail;
            if c != sep {
                out.push(b)
            }
            out.push(c)
        } else {
            out.push(b)
        }
    }
    Err(bad("unterminated substitution"))
}
fn scope(flags: &mut [bool; 3], c: u8) -> Result<()> {
    let i = b"rsh"
        .iter()
        .position(|&k| k == c.to_ascii_lowercase())
        .ok_or_else(|| bad("invalid transform flag"))?;
    flags[i] = c.is_ascii_lowercase();
    Ok(())
}
impl Transform {
    pub fn parse(mut s: &[u8]) -> Result<Vec<Self>> {
        let mut out = vec![];
        let mut defaults = [true; 3];
        while !s.is_empty() {
            if let Some(rest) = s.strip_prefix(b"flags=") {
                let mut p = rest.splitn(2, |&c| c == b';');
                defaults = [false; 3];
                for &c in p.next().unwrap_or_default() {
                    scope(&mut defaults, c)?
                }
                s = p.next().unwrap_or_default();
                continue;
            }
            if s.len() < 2 || s[0] != b's' {
                return Err(bad("expected substitution"));
            }
            let sep = s[1];
            s = &s[2..];
            let pattern = part(&mut s, sep)?;
            let replace = part(&mut s, sep)?;
            let mut opts = RegexOptions {
                extended: false,
                sed: true,
                ..Default::default()
            };
            let mut flags = defaults;
            let mut global = false;
            let mut start = 0usize;
            while let Some((&c, tail)) = s.split_first() {
                s = tail;
                match c {
                    b';' => break,
                    b'g' => global = true,
                    b'i' => opts.icase = true,
                    b'x' => opts.extended = true,
                    b'0'..=b'9' => {
                        start = start.saturating_mul(10).saturating_add((c - b'0') as usize)
                    }
                    _ => scope(&mut flags, c)?,
                }
            }
            let re = Regex::new_bytes(&pattern, opts).map_err(io::Error::other)?;
            out.push(Self {
                re,
                replace,
                scope: flags,
                global,
                start,
            })
        }
        Ok(out)
    }
    fn apply(&self, b: &[u8]) -> Result<Vec<u8>> {
        let (mut from, mut copied, mut n) = (0, 0, 0);
        let mut out = vec![];
        let mut last_end = None;
        while from <= b.len() {
            let Some(groups) = self
                .re
                .captures_at_bytes(b, from)
                .map_err(io::Error::other)?
            else {
                break;
            };
            let m = groups[0]
                .as_ref()
                .ok_or_else(|| bad("missing transform match"))?;
            // A global substitution cannot consume an empty match
            // adjacent to the preceding nonempty match (transform-tail).
            if m.is_empty() && last_end == Some(m.start) {
                from = m.end + b[m.end..].units().next().map_or(1, |u| u.width());
                continue;
            }
            last_end = Some(m.end);
            n += 1;
            if n >= self.start {
                out.extend_from_slice(&b[copied..m.start]);
                let mut it = self.replace.iter().copied();
                while let Some(c) = it.next() {
                    let idx = match c {
                        b'&' => Some(0),
                        b'\\' => match it.next().ok_or_else(|| bad("unfinished replacement"))? {
                            d @ b'0'..=b'9' => Some((d - b'0') as usize),
                            v => {
                                out.push(v);
                                None
                            }
                        },
                        _ => {
                            out.push(c);
                            None
                        }
                    };
                    if let Some(i) = idx {
                        if let Some(range) =
                            groups.get(i).ok_or_else(|| bad("invalid backreference"))?
                        {
                            out.extend_from_slice(&b[range.clone()])
                        }
                    }
                    if out.len() > PATH_LIMIT {
                        return Err(bad("transformed name too long"));
                    }
                }
                copied = m.end;
                if !self.global {
                    break;
                }
            }
            from = m.end;
            if m.is_empty() {
                from += b[from..].units().next().map_or(1, |u| u.width())
            }
        }
        out.extend_from_slice(&b[copied..]);
        Ok(out)
    }
}
impl Options {
    pub fn rewrite(&self, mut s: Vec<u8>, kind: usize) -> Result<Vec<u8>> {
        for t in &self.rewrite {
            if t.scope[kind] {
                s = t.apply(&s)?
            }
        }
        Ok(s)
    }
}
