//! Address expressions from POSIX.1-2024 ed and ex, Extended Description.
use super::{Editor, Result, ADDRESS};
use bu_regex::{Options, Regex};

pub(crate) fn take(s: &mut &[u8]) -> Result<u8> {
    let (&b, tail) = s.split_first().ok_or("Unexpected end of command")?;
    *s = tail;
    Ok(b)
}
pub(crate) fn number(s: &mut &[u8]) -> Result<Option<usize>> {
    let mut n = 0usize;
    let mut found = false;
    while let Some(&b) = s.first().filter(|b| b.is_ascii_digit()) {
        found = true;
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as usize))
            .ok_or(ADDRESS)?;
        *s = &s[1..];
    }
    Ok(found.then_some(n))
}
// Consume a complete bracket expression after its opening '['.
// A leading ']' is literal and a POSIX class has its own closing ']'.
fn bracket(s: &mut &[u8]) -> Result<()> {
    for prefix in [b'^', b']'] {
        if s.first() == Some(&prefix) {
            take(s)?;
        }
    }
    loop {
        match take(s)? {
            b']' => return Ok(()),
            b'[' if matches!(s.first(), Some(b':' | b'.' | b'=')) => {
                let kind = take(s)?;
                let end = s
                    .windows(2)
                    .position(|w| w == [kind, b']'])
                    .ok_or("Invalid bracket expression")?;
                *s = &s[end + 2..];
            }
            _ => {}
        }
    }
}

pub(crate) fn field(s: &mut &[u8], delim: u8, pattern: bool) -> Result<(Vec<u8>, bool)> {
    let mut part = Vec::new();
    while !s.is_empty() {
        let b = take(s)?;
        if b == delim {
            return Ok((part, true));
        }
        if pattern && b == b'[' {
            let start = *s;
            bracket(s)?;
            part.push(b);
            part.extend_from_slice(&start[..start.len() - s.len()]);
        } else if b == b'\\' && !s.is_empty() {
            let c = take(s)?;
            if c != delim {
                part.push(b)
            }
            part.push(c)
        } else {
            part.push(b)
        }
    }
    Ok((part, false))
}

impl Editor {
    pub fn regex(&mut self, pattern: &[u8], icase: bool) -> Result<Regex> {
        let p = if pattern.is_empty() {
            self.last_pattern.as_slice()
        } else {
            pattern
        };
        if p.is_empty() {
            return Err("No previous pattern");
        }
        let re = Regex::new_bytes(
            p,
            Options {
                extended: self.options.extended,
                icase: icase || self.ignore_case,
                ..Options::default()
            },
        )
        .map_err(|_| "Invalid regular expression")?;
        if !pattern.is_empty() {
            self.last_pattern = pattern.to_vec()
        }
        Ok(re)
    }
    pub(crate) fn address(&mut self, s: &mut &[u8]) -> Result<Option<usize>> {
        *s = s.trim_ascii_start();
        let len = self.buffer.len();
        let mut n = match s.first() {
            Some(b'0'..=b'9') => number(s)?.ok_or(ADDRESS)?,
            Some(b'.') => {
                take(s)?;
                self.buffer.dot
            }
            Some(b'$') => {
                take(s)?;
                len
            }
            Some(b'\'') => {
                take(s)?;
                let id = self.buffer.marks.get(&take(s)?).ok_or(ADDRESS)?;
                self.buffer.position(*id).ok_or(ADDRESS)?
            }
            Some(b'/' | b'?') => {
                let delim = take(s)?;
                let (pat, _) = field(s, delim, true)?;
                let re = self.regex(&pat, false)?;
                let mut i = self.buffer.dot;
                let mut found = None;
                for _ in 0..len {
                    self.checkpoint()?;
                    i = if delim == b'/' {
                        i % len + 1
                    } else if i <= 1 {
                        len
                    } else {
                        i - 1
                    };
                    if re
                        .is_match_bytes(&self.buffer.lines[i - 1].text)
                        .map_err(|_| "Invalid pattern")?
                    {
                        found = Some(i);
                        break;
                    }
                }
                found.ok_or("No match")?
            }
            Some(b'+' | b'-' | b'^') => self.buffer.dot,
            _ => return Ok(None),
        };
        loop {
            *s = s.trim_ascii_start();
            let add = match s.first() {
                Some(b'+' | b'-' | b'^') => take(s)? == b'+',
                Some(b'0'..=b'9') => true,
                _ => break,
            };
            *s = s.trim_ascii_start();
            let count = number(s)?.unwrap_or(1);
            n = if add {
                n.checked_add(count)
            } else {
                n.checked_sub(count)
            }
            .ok_or(ADDRESS)?;
        }
        if n > len {
            return Err(ADDRESS);
        }
        Ok(Some(n))
    }
    pub(crate) fn addresses(&mut self, s: &mut &[u8]) -> Result<Option<(usize, usize)>> {
        let len = self.buffer.len();
        if let Some(rest) = s.strip_prefix(b"%") {
            *s = rest;
            return Ok(Some((1, len)));
        }
        let mut last = self.address(s)?;
        let mut first = last;
        while matches!(s.first(), Some(b',' | b';')) {
            let semi = take(s)? == b';';
            let start = last.unwrap_or(if semi || self.options.ex {
                self.buffer.dot
            } else {
                1
            });
            if semi {
                self.buffer.dot = start
            }
            first = Some(start);
            // In ed only a bare separator extends to the end. In ex
            // either omitted address denotes dot (updated by ';').
            let default_end = if self.options.ex {
                self.buffer.dot
            } else {
                last.unwrap_or(len)
            };
            last = Some(self.address(s)?.unwrap_or(default_end));
        }
        if first > last {
            return Err(ADDRESS);
        }
        Ok(first.zip(last))
    }
}
