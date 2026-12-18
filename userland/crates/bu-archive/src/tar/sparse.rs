//! GNU tar manual, Storing Sparse Files, and lseek(2), SEEK_DATA and SEEK_HOLE.
use super::*;
use std::fs::File;
use std::io::Seek;

#[derive(Default, PartialEq)]
pub(super) enum Version {
    Zero,
    Map,
    #[default]
    One,
}

#[cfg(target_os = "linux")]
use bu_sys::seek_extent as extent;

#[cfg(target_os = "breenix")]
fn extent(file: &File, start: u64, hole: bool) -> Result<Option<u64>> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn lseek(fd: i32, off: i64, whence: i32) -> i64;
    }
    // libbreenix::fs, SEEK_DATA and SEEK_HOLE.
    let whence = if hole { 4 } else { 3 };
    // SAFETY: borrowed open descriptor, checked offset, and scalar whence.
    let pos = unsafe { lseek(file.as_raw_fd(), number(start)?, whence) };
    if pos >= 0 {
        return Ok(Some(pos as u64));
    }
    let e = io::Error::last_os_error();
    // lseek(2) returns ENXIO for a final hole.
    if !hole && e.raw_os_error() == Some(bu_sys::errno::ENXIO) {
        Ok(None)
    } else {
        Err(e)
    }
}

#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn extent(_: &File, _: u64, _: bool) -> Result<Option<u64>> {
    Err(io::ErrorKind::Unsupported.into())
}

fn seek(file: &File, size: u64) -> Result<Vec<(u64, u64)>> {
    let mut pos = 0;
    let mut map = vec![];
    while pos < size {
        let Some(start) = extent(file, pos, false)? else {
            break;
        };
        let end = extent(file, start, true)?.ok_or_else(|| bad("missing hole"))?;
        if start < pos || start >= end || end > size {
            return Err(bad("invalid file extent"));
        }
        if map.len() >= MAX_SPANS - 1 {
            return Err(bad("too many sparse extents"));
        }
        map.push((start, end - start));
        pos = end;
    }
    Ok(map)
}

pub(crate) fn scan(file: &mut File, e: &mut Entry, raw: bool) -> Result<()> {
    if !raw {
        let result = seek(file, e.size);
        file.rewind()?;
        match result {
            Ok(map) => return finish(e, map),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                ) => {}
            Err(err) => return Err(err),
        }
    }
    // GNU raw detection coalesces consecutive nonzero tar blocks.
    let mut spans: Vec<(u64, u64)> = vec![];
    let mut buf = [0; 512];
    let mut offset = 0;
    while offset < e.size {
        let len = 512.min(e.size - offset);
        let data = &mut buf[..len as usize];
        file.read_exact(data)?;
        if data.iter().any(|&b| b != 0) {
            if let Some(last) = spans.last_mut().filter(|(off, n)| *off + *n == offset) {
                last.1 += len
            } else {
                if spans.len() >= MAX_SPANS - 1 {
                    return Err(bad("too many sparse extents"));
                }
                spans.push((offset, len))
            }
        }
        offset += len
    }
    file.rewind()?;
    finish(e, spans)
}

fn finish(e: &mut Entry, mut spans: Vec<(u64, u64)>) -> Result<()> {
    let stored = spans.iter().map(|s| s.1).sum();
    if stored < e.size {
        if spans.last().is_none_or(|&(off, n)| off + n < e.size) {
            spans.push((e.size, 0));
        }
        e.stored = stored;
        e.spans = Some(spans);
    }
    Ok(())
}

impl Version {
    pub(super) fn encode(
        &self,
        p: &mut Vec<u8>,
        map: &mut Vec<u8>,
        e: &Entry,
        spans: &[(u64, u64)],
    ) -> Result<()> {
        use write::record;
        if *self == Self::One {
            record(p, "GNU.sparse.major", b"1")?;
            record(p, "GNU.sparse.minor", b"0")?;
            record(p, "GNU.sparse.name", &e.name)?;
            record(p, "GNU.sparse.realsize", e.size.to_string().as_bytes())?;
            writeln!(map, "{}", spans.len())?;
            for (off, len) in spans {
                writeln!(map, "{off}\n{len}")?
            }
            map.resize(map.len().next_multiple_of(512), 0);
        } else {
            record(p, "GNU.sparse.size", e.size.to_string().as_bytes())?;
            // GNU tar 1.35, restore-gap-00 and restore-gap-01, spell
            // the manual's nblocks field "numblocks".
            record(
                p,
                "GNU.sparse.numblocks",
                spans.len().to_string().as_bytes(),
            )?;
            if *self == Self::Zero {
                for (off, len) in spans {
                    record(p, "GNU.sparse.offset", off.to_string().as_bytes())?;
                    record(p, "GNU.sparse.numbytes", len.to_string().as_bytes())?;
                }
            } else {
                record(p, "GNU.sparse.name", &e.name)?;
                let mut pairs = vec![];
                for (off, len) in spans {
                    if !pairs.is_empty() {
                        pairs.push(b',');
                    }
                    write!(pairs, "{off},{len}")?;
                }
                record(p, "GNU.sparse.map", &pairs)?;
            }
        }
        Ok(())
    }
}
