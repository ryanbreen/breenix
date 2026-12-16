use bu_regex::Separator;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    os::fd::AsFd,
    os::unix::fs::OpenOptionsExt,
};

const BLOCK: usize = 64 * 1024;

pub fn open(name: &OsStr) -> io::Result<File> {
    if name == "-" {
        io::stdin().as_fd().try_clone_to_owned().map(File::from)
    } else {
        File::open(name)
    }
}

pub fn run(
    mut input: File,
    stdin: bool,
    pattern: &mut Separator,
    before: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let meta = input.metadata()?;
    if meta.is_file() && meta.len() != 0 && input.stream_position()? == 0 {
        reverse(&mut input, pattern, before, out)?;
        if stdin {
            // The duplicate shares its offset with subsequent dash operands.
            input.seek(SeekFrom::End(0))?;
        }
        return Ok(());
    }
    // Keep small pipes in memory. Unlink the spill before writing input.
    let mut data = Vec::new();
    Read::by_ref(&mut input)
        .take(BLOCK as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() <= BLOCK {
        return reverse(&mut Cursor::new(data), pattern, before, out);
    }
    let path = std::env::temp_dir().join(format!("tac-{}", std::process::id()));
    let mut spool = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    fs::remove_file(path)?;
    spool.write_all(&data)?;
    io::copy(&mut input, &mut spool)?;
    reverse(&mut spool, pattern, before, out)
}

// Input is never re-encoded. Even a malformed byte occupies its own span.
fn scalar(data: &[u8]) -> (char, usize) {
    if data[0].is_ascii() {
        return (char::from(data[0]), 1);
    }
    let chunk = data[..data.len().min(4)].utf8_chunks().next().unwrap();
    chunk
        .valid()
        .chars()
        .next()
        .map_or(('\u{fffd}', 1), |c| (c, c.len_utf8()))
}

fn reverse(
    input: &mut (impl Read + Seek),
    pattern: &mut Separator,
    before: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut end = input.seek(SeekFrom::End(0))? as usize;
    let mut limit = end;
    let mut right = end;
    let mut buffer = vec![0; BLOCK + 8];
    let mut extra = Vec::new();
    while right > 0 {
        // Each window owns match starts in [left, right). Decode from
        // four bytes earlier for ^ and for a scalar straddling the edge.
        let edge = right.saturating_sub(BLOCK);
        let base = edge.saturating_sub(4);
        let stop = limit.min(right + 4);
        input.seek(SeekFrom::Start(base as u64))?;
        let bytes = &mut buffer[..stop - base];
        input.read_exact(bytes)?;
        let mut pos = base;
        let mut prev = None;
        while pos < edge {
            let (c, width) = scalar(&bytes[pos - base..]);
            prev = Some(c);
            pos += width;
        }
        let left = pos;
        pattern.reset(prev);
        while pos < right {
            let (c, width) = scalar(&bytes[pos - base..]);
            pattern.push(pos, Some(c), true);
            pos += width;
        }
        // Only unfinished matches can cross the right edge. Continue
        // forward without retaining an arbitrarily large record.
        let mut scan = &bytes[right - base..];
        let mut offset = right;
        while pos < limit {
            if offset + scan.len() < (pos + 4).min(limit) {
                offset = pos;
                extra.resize((limit - pos).min(BLOCK), 0);
                input.seek(SeekFrom::Start(pos as u64))?;
                input.read_exact(&mut extra)?;
                scan = &extra;
            }
            let (c, width) = scalar(&scan[pos - offset..]);
            if !pattern.push(pos, Some(c), false) {
                break;
            }
            pos += width;
        }
        if pos == limit {
            pattern.push(pos, None, false);
        }
        while let Some(m) = pattern.pop() {
            limit = m.start;
            let start = if before { m.start } else { m.end };
            if start < stop {
                out.write_all(&bytes[start - base..end.min(stop) - base])?;
            }
            copy_range(input, start.max(stop), end, out)?;
            end = start;
        }
        right = left;
    }
    copy_range(input, 0, end, out)
}

fn copy_range(
    input: &mut (impl Read + Seek),
    start: usize,
    end: usize,
    out: &mut impl Write,
) -> io::Result<()> {
    if start < end {
        input.seek(SeekFrom::Start(start as u64))?;
        let size = (end - start) as u64;
        if io::copy(&mut input.take(size), out)? != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reversed(input: &[u8], pattern: &str, before: bool) -> Vec<u8> {
        let mut pattern = Separator::new(pattern).unwrap();
        let mut out = Vec::new();
        reverse(&mut Cursor::new(input), &mut pattern, before, &mut out).unwrap();
        out
    }

    #[test]
    fn dot_stops_at_newline_but_negated_brackets_can_match_it() {
        assert_eq!(
            reversed(b"=A\nfoo\n=B\nbar\n", "^=.*", false),
            b"\nbar\n\nfoo\n=B=A"
        );
        assert_eq!(reversed(b"a\naa", "[^a]", false), b"aaa\n");
    }

    #[test]
    fn repetition_symbols_after_assertions_start_literal_atoms() {
        assert_eq!(
            reversed(b"diff 1\n+++ a/x\nA\n+++ b/y\nB\n", "^+++ ", true),
            b"+++ b/y\nB\n+++ a/x\nA\ndiff 1\n"
        );
        assert_eq!(reversed(b"old\n?bnew\n", "^?b", true), b"?bnew\nold\n");
        assert_eq!(reversed(b"a*b", r"\b*", true), b"*ba");
        assert_eq!(reversed(b"old\n**bnew\n", "^*+b", true), b"**bnew\nold\n");
    }
}
