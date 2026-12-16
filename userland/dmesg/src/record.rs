//! Breenix kernel/src/log_buffer/records.rs supplies both wire formats.
use std::borrow::Cow;

pub struct Record<'a> {
    pub pri: usize,
    pub us: u64,
    pub text: Cow<'a, [u8]>,
}

fn number(bytes: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(bytes).ok()?;
    s.trim_start().parse().ok()
}

fn pair(data: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    let n = data.iter().position(|&c| c == separator)?;
    Some((&data[..n], &data[n + 1..]))
}

fn priority(line: &[u8]) -> Option<(usize, &[u8])> {
    let (digits, rest) = pair(line.strip_prefix(b"<")?, b'>')?;
    Some((number(digits)? as usize, rest))
}

fn timestamp(line: &[u8]) -> Option<(u64, &[u8])> {
    let (time, rest) = pair(line.strip_prefix(b"[")?, b']')?;
    let (sec, frac) = pair(time, b'.')?;
    if frac.len() > 6 || !frac.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let us = number(sec)?
        .checked_mul(1_000_000)?
        .checked_add(number(frac)? * 10u64.pow(6 - frac.len() as u32))?;
    Some((us, rest.strip_prefix(b" ").unwrap_or(rest)))
}

/// A newline alone can be embedded in the message. Only a following
/// priority starts the next record.
pub fn split_first(data: &[u8]) -> (&[u8], &[u8]) {
    let end = data
        .iter()
        .enumerate()
        .find(|&(i, c)| *c == b'\n' && priority(&data[i + 1..]).is_some())
        .map_or(data.len(), |(i, _)| i + 1);
    data.split_at(end)
}

pub fn classic(mut data: &[u8]) -> impl Iterator<Item = Record<'_>> {
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        let (line, tail) = split_first(data);
        data = tail;
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let (pri, line) = priority(line).unwrap_or((0, line));
        let (us, text) = timestamp(line).unwrap_or((0, line));
        Some(Record {
            pri,
            us,
            text: Cow::Borrowed(text),
        })
    })
}

pub fn device(data: &[u8]) -> Option<Record<'_>> {
    let (header, body) = pair(data, b';')?;
    let mut fields = header.split(|&c| c == b',');
    let pri = number(fields.next()?)? as usize;
    number(fields.next()?)?;
    let us = number(fields.next()?)?;
    fields.next()?;
    // Optional metadata follows the first LF. Embedded LF and literal
    // backslashes in the payload use \xHH, decoded exactly once.
    let text = body.split(|&c| c == b'\n').next()?;
    let text = if text.contains(&b'\\') {
        let mut bytes = Vec::with_capacity(text.len());
        let mut rest = text;
        while let Some((&c, tail)) = rest.split_first() {
            if let Some(hex) = rest.strip_prefix(b"\\x").and_then(|s| s.get(..2)) {
                if let Some(byte) = std::str::from_utf8(hex)
                    .ok()
                    .and_then(|s| u8::from_str_radix(s, 16).ok())
                {
                    bytes.push(byte);
                    rest = &rest[4..];
                    continue;
                }
            }
            bytes.push(c);
            rest = tail;
        }
        Cow::Owned(bytes)
    } else {
        Cow::Borrowed(text)
    };
    Some(Record { pri, us, text })
}

#[test]
fn short_snapshot_skips_only_the_incomplete_record() {
    for tail in [b"end\ncontinued\n<3>msg\n".as_slice(), b"\n<3>msg\n"] {
        assert_eq!(split_first(tail).1, b"<3>msg\n");
    }
}
