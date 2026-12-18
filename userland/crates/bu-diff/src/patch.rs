//! Single-file text patches. Parsing and placement finish in memory, so
//! a rejected or malformed hunk never leaves a partially written file.
use super::{content, render::MISSING};
use std::{borrow::Cow, ops::Range};
use PatchError::Malformed;

mod merge;
pub use merge::{merge, Merged, Outcome};

#[derive(Clone, Copy)]
pub struct PatchOptions {
    pub reverse: bool,
    pub fuzz: usize,
}
impl Default for PatchOptions {
    fn default() -> Self {
        Self {
            reverse: false,
            fuzz: 2,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PatchError {
    Malformed,
    Rejected(usize),
}
#[derive(Debug)]
pub struct Placement {
    /// Zero-based start in the unmodified input.
    pub start: usize,
    pub offset: isize,
    pub fuzz: usize,
}
#[derive(Debug)]
pub struct Applied {
    pub bytes: Vec<u8>,
    pub hunks: Vec<Placement>,
}
type Result<T> = std::result::Result<T, PatchError>;

struct Side<'a> {
    range: Range<usize>,
    // Context rows are copied from the target even when fuzz drops them.
    rows: Vec<(bool, &'a [u8])>,
}
impl<'a> Side<'a> {
    fn new(range: Range<usize>) -> Self {
        Self {
            range,
            rows: Vec::new(),
        }
    }
    fn context(&self) -> impl DoubleEndedIterator<Item = &'a [u8]> + '_ {
        self.rows.iter().filter_map(|&(keep, s)| keep.then_some(s))
    }
}
struct Hunk<'a> {
    old: Side<'a>,
    new: Side<'a>,
}

fn number(s: &[u8]) -> Result<usize> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return Err(Malformed);
    }
    std::str::from_utf8(s)
        .map_err(|_| Malformed)?
        .parse()
        .map_err(|_| Malformed)
}
fn pair(s: &[u8]) -> Result<(usize, Option<usize>)> {
    let mut parts = s.splitn(2, |&x| x == b',');
    Ok((
        number(parts.next().ok_or(Malformed)?)?,
        parts.next().map(number).transpose()?,
    ))
}
fn span(s: &[u8]) -> Result<Range<usize>> {
    let (start, count) = pair(s)?;
    let len = count.unwrap_or(1);
    let first = start.checked_sub(usize::from(len != 0)).ok_or(Malformed)?;
    Ok(first..first.checked_add(len).ok_or(Malformed)?)
}
fn inclusive(s: &[u8], empty: bool) -> Result<Range<usize>> {
    let (start, end) = pair(s)?;
    if empty && end.is_none() {
        return Ok(start..start);
    }
    let last = end.unwrap_or(start);
    if start == 0 || start > last || empty {
        return Err(Malformed);
    }
    Ok(start - 1..last)
}

type Input<'a> = std::iter::Peekable<std::vec::IntoIter<&'a [u8]>>;
fn take<'a>(input: &mut Input<'a>) -> Result<&'a [u8]> {
    input
        .next()
        .ok_or(Malformed)?
        .strip_suffix(b"\n")
        .ok_or(Malformed)
}
fn data<'a>(input: &mut Input<'a>, prefix: &[u8]) -> Result<&'a [u8]> {
    let s = input
        .next()
        .ok_or(Malformed)?
        .strip_prefix(prefix)
        .ok_or(Malformed)?;
    if !s.ends_with(b"\n") {
        return Err(Malformed);
    }
    if input.peek() == Some(&MISSING) {
        input.next();
        Ok(content(s))
    } else {
        Ok(s)
    }
}
fn unified<'a>(input: &mut Input<'a>) -> Result<Hunk<'a>> {
    let mut fields = take(input)?.split(|&b| b == b' ');
    if fields.next() != Some(b"@@") {
        return Err(Malformed);
    }
    let mut field = |sign| {
        span(
            fields
                .next()
                .and_then(|s| s.strip_prefix(&[sign]))
                .ok_or(Malformed)?,
        )
    };
    let mut old = Side::new(field(b'-')?);
    let mut new = Side::new(field(b'+')?);
    if fields.next() != Some(b"@@") {
        return Err(Malformed);
    }
    while old.rows.len() < old.range.len() || new.rows.len() < new.range.len() {
        let tag = *input.peek().and_then(|s| s.first()).ok_or(Malformed)?;
        let bare = matches!(tag, b'\n' | b'\t');
        let line = data(
            input,
            if bare {
                &[]
            } else {
                std::slice::from_ref(&tag)
            },
        )?;
        match tag {
            b' ' | b'\n' | b'\t' => {
                old.rows.push((true, line));
                new.rows.push((true, line));
            }
            b'-' => old.rows.push((false, line)),
            b'+' => new.rows.push((false, line)),
            _ => return Err(Malformed),
        }
    }
    Ok(Hunk { old, new })
}

fn normal<'a>(input: &mut Input<'a>) -> Result<Hunk<'a>> {
    let header = take(input)?;
    let at = header
        .iter()
        .position(|b| b"acd".contains(b))
        .ok_or(Malformed)?;
    let cmd = header[at];
    let mut old = Side::new(inclusive(&header[..at], cmd == b'a')?);
    let mut new = Side::new(inclusive(&header[at + 1..], cmd == b'd')?);
    for _ in old.range.clone() {
        old.rows.push((false, data(input, b"< ")?));
    }
    if cmd == b'c' && take(input)? != b"---" {
        return Err(Malformed);
    }
    for _ in new.range.clone() {
        new.rows.push((false, data(input, b"> ")?));
    }
    Ok(Hunk { old, new })
}

fn context_side<'a>(input: &mut Input<'a>, old: bool) -> Result<Side<'a>> {
    let (head, tail, mark) = if old {
        (b"*** ", b" ****", b"- ")
    } else {
        (b"--- ", b" ----", b"+ ")
    };
    let addr = take(input)?
        .strip_prefix(head)
        .and_then(|s| s.strip_suffix(tail))
        .ok_or(Malformed)?;
    let mut side = Side::new(inclusive(addr, addr == b"0")?);
    while side.rows.len() < side.range.len() {
        if matches!(input.peek().and_then(|s| s.first()), Some(b'\n' | b'\t')) {
            side.rows.push((true, data(input, b"")?));
            continue;
        }
        let Some(tag) = input.peek().and_then(|s| s.get(..2)) else {
            break;
        };
        if tag != b"  " && tag != b"! " && tag != mark {
            break;
        }
        side.rows.push((tag == b"  ", data(input, tag)?));
    }
    Ok(side)
}
fn context<'a>(input: &mut Input<'a>) -> Result<Hunk<'a>> {
    take(input)?;
    let mut old = context_side(input, true)?;
    let mut new = context_side(input, false)?;
    // Context format omits the unchanged half. A lone number can
    // denote an empty range just after that line (zero context).
    fill(&mut old, &new);
    fill(&mut new, &old);
    Ok(Hunk { old, new })
}
fn fill<'a>(side: &mut Side<'a>, other: &Side<'a>) {
    if side.rows.is_empty() {
        side.rows.extend(other.context().map(|s| (true, s)));
        if side.rows.is_empty() && side.range.len() == 1 {
            side.range.start = side.range.end;
        }
    }
}

fn split(s: &[u8]) -> Vec<&[u8]> {
    s.split_inclusive(|&x| x == b'\n').collect()
}

fn parse(delta: &[u8]) -> Result<Vec<Hunk<'_>>> {
    let mut input = split(delta).into_iter().peekable();
    let mut hunks = Vec::new();
    while let Some(&s) = input.peek() {
        let h = if s.starts_with(b"@@ ") {
            unified(&mut input)?
        } else if s.starts_with(b"***************") {
            context(&mut input)?
        } else if s.first().is_some_and(u8::is_ascii_digit)
            && s.iter()
                .all(|b| b.is_ascii_digit() || b",acd\n".contains(b))
        {
            normal(&mut input)?
        } else {
            // Skip surrounding prose, but never swallow another file,
            // a broken hunk header or surplus patch rows as a trailer.
            if s.starts_with(b"@@")
                || (!hunks.is_empty()
                    && s != b"-- \n"
                    && (s.starts_with(b"diff ")
                        || s.starts_with(b"Index: ")
                        || s.first().is_some_and(|c| b"+-*<>!\\ ".contains(c))))
            {
                return Err(Malformed);
            }
            input.next();
            continue;
        };
        if h.old.rows.len() != h.old.range.len()
            || h.new.rows.len() != h.new.range.len()
            || !h.old.context().eq(h.new.context())
            || h.old.rows.iter().chain(&h.new.rows).all(|r| r.0)
            || isize::try_from(h.old.range.end.max(h.new.range.end)).is_err()
        {
            return Err(Malformed);
        }
        hunks.push(h);
    }
    if hunks.is_empty() && !delta.is_empty() {
        return Err(Malformed);
    }
    Ok(hunks)
}

// Strip one transport CR only when headers and data use CRLF
// throughout. LF headers with CRLF data describe literal CR bytes.
fn transport(delta: &[u8]) -> Cow<'_, [u8]> {
    if !delta.ends_with(b"\r\n")
        || !delta
            .split_inclusive(|&c| c == b'\n')
            .all(|line| line.ends_with(b"\r\n"))
    {
        return Cow::Borrowed(delta);
    }
    let mut bytes = Vec::with_capacity(delta.len());
    for line in delta.split_inclusive(|&c| c == b'\n') {
        bytes.extend_from_slice(&line[..line.len() - 2]);
        bytes.push(b'\n');
    }
    Cow::Owned(bytes)
}

fn loose_match(mut a: &[u8], mut b: &[u8]) -> bool {
    let blank = |c: &u8| matches!(c, b' ' | b'\t');
    while let (Some(x), Some(y)) = (a.first(), b.first()) {
        if blank(x) && blank(y) {
            while a.first().is_some_and(blank) {
                a = &a[1..];
            }
            while b.first().is_some_and(blank) {
                b = &b[1..];
            }
        } else if x == y {
            a = &a[1..];
            b = &b[1..];
        } else {
            return false;
        }
    }
    a.is_empty() && b.is_empty()
}
fn locate(
    src: &[&[u8]],
    hunk: &Hunk,
    cursor: usize,
    offset: isize,
    max_fuzz: usize,
    loose: bool,
) -> Option<Placement> {
    let old = &hunk.old;
    let guess = old.range.start as i128 + offset as i128;
    // An insertion has only context on the input side. Count the
    // common edges on both sides so fuzz never crosses the insertion.
    let prefix = old
        .rows
        .iter()
        .zip(&hunk.new.rows)
        .take_while(|(a, b)| a.0 && b.0)
        .count();
    let suffix = old
        .rows
        .iter()
        .rev()
        .zip(hunk.new.rows.iter().rev())
        .take_while(|(a, b)| a.0 && b.0)
        .count();
    let depth = prefix.max(suffix);
    for fuzz in 0..=max_fuzz.min(depth) {
        let keep = depth - fuzz;
        let skip = prefix.saturating_sub(keep);
        let end = old.rows.len() - suffix.saturating_sub(keep);
        let Some(last) = src.len().checked_sub(end).filter(|&n| n >= cursor) else {
            continue;
        };
        let center = guess.clamp(cursor as i128, last as i128) as usize;
        for step in 0..=(last - center).max(center - cursor) {
            let forward = center.checked_add(step);
            let backward = center.checked_sub(step).filter(|_| step != 0);
            for pos in [forward, backward].into_iter().flatten() {
                if pos < cursor || pos > last {
                    continue;
                }
                if old.rows.is_empty() && pos as i128 != guess {
                    continue;
                }
                if prefix < keep && old.range.start == 0 && pos != 0 {
                    continue;
                }
                if suffix < keep && pos != last {
                    continue;
                }
                if old.rows[skip..end]
                    .iter()
                    .map(|r| r.1)
                    .zip(&src[pos + skip..pos + end])
                    .all(|(a, b)| a == *b || loose && loose_match(a, b))
                {
                    return Some(Placement {
                        start: pos,
                        offset: pos as isize - old.range.start as isize,
                        fuzz,
                    });
                }
            }
        }
    }
    None
}

/// Apply normal, unified or context text for one file. Rejection numbers
/// are one-based. Offsets refer to original input lines, before edits.
pub fn apply(source: &[u8], delta: &[u8], options: PatchOptions) -> Result<Applied> {
    let partial = apply_partial(source, delta, options, false)?;
    if let Some(&n) = partial.rejected.first() {
        return Err(PatchError::Rejected(n));
    }
    Ok(partial.applied)
}

pub struct Partial {
    pub applied: Applied,
    pub rejected: Vec<usize>,
    pub ranges: Vec<Range<usize>>,
}
/// Preserve the original input at rejected hunks, returning one-based indices.
pub fn apply_partial(
    source: &[u8],
    delta: &[u8],
    options: PatchOptions,
    loose: bool,
) -> Result<Partial> {
    let mut rejected = Vec::new();
    let mut ranges = Vec::new();
    let delta = &transport(delta);
    let src = split(source);
    let mut result = Applied {
        bytes: Vec::new(),
        hunks: Vec::new(),
    };
    let mut cursor = 0;
    let mut offset = 0;
    for (i, mut h) in parse(delta)?.into_iter().enumerate() {
        if options.reverse {
            std::mem::swap(&mut h.old, &mut h.new);
        }
        ranges.push(h.old.range.clone());
        let Some(p) = locate(&src, &h, cursor, offset, options.fuzz, loose) else {
            rejected.push(i + 1);
            continue;
        };
        for line in &src[cursor..p.start] {
            result.bytes.extend(*line);
        }
        // Only trailing context dropped by fuzz can extend beyond EOF.
        let missing = h.old.rows.len().saturating_sub(src.len() - p.start);
        h.old.rows.truncate(h.old.rows.len() - missing);
        h.new.rows.truncate(h.new.rows.len() - missing);
        // Leave shared trailing context in the source for the next
        // search. The cursor copies it exactly once, even at EOF.
        let trailing = h
            .old
            .rows
            .iter()
            .rev()
            .zip(h.new.rows.iter().rev())
            .take_while(|(a, b)| a.0 && b.0)
            .count();
        h.old.rows.truncate(h.old.rows.len() - trailing);
        h.new.rows.truncate(h.new.rows.len() - trailing);
        let mut original = h
            .old
            .rows
            .iter()
            .enumerate()
            .filter_map(|(j, r)| r.0.then_some(src[p.start + j]));
        for (keep, line) in h.new.rows {
            result.bytes.extend(if keep {
                original.next().ok_or(Malformed)?
            } else {
                line
            });
        }
        cursor = p.start + h.old.rows.len();
        offset = p.offset;
        result.hunks.push(p);
    }
    for line in &src[cursor..] {
        result.bytes.extend(*line);
    }
    Ok(Partial {
        applied: result,
        rejected,
        ranges,
    })
}

/// Interpret only diff -e's edit vocabulary. No external editor or shell.
/// Scripts lack deleted text and hence cannot be reversed.
pub fn apply_ed<'a>(source: &'a [u8], script: &'a [u8]) -> Result<Vec<u8>> {
    let mut text = split(source);
    let mut input = split(script).into_iter().peekable();
    let mut current = 0;
    while input.peek().is_some() {
        let cmd = take(&mut input)?;
        if cmd == b"s/.//" && current > 0 && text.get(current - 1) == Some(&b"..\n".as_slice()) {
            text[current - 1] = b".\n";
            continue;
        }
        let (&op, addr) = cmd.split_last().ok_or(Malformed)?;
        if !b"acd".contains(&op) {
            return Err(Malformed);
        }
        let range = if cmd == b"a" {
            current..current
        } else {
            inclusive(addr, op == b'a')?
        };
        if range.end > text.len() {
            return Err(Malformed);
        }
        let mut rows = Vec::new();
        if op != b'd' {
            loop {
                let line = input.next().ok_or(Malformed)?;
                if line == b".\n" {
                    break;
                }
                rows.push(line);
            }
        }
        current = range.start + rows.len();
        text.splice(range, rows);
    }
    Ok(text.concat())
}
