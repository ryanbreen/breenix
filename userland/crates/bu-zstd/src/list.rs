//! Read frame and block headers without decoding, for a listing.
use super::*;
use std::io::{Seek, SeekFrom};

/// The frames of one file.
#[derive(Default)]
pub struct Listing {
    pub frames: u64,
    pub skipped: u64,
    pub compressed: u64,
    /// None when a frame does not record its size.
    pub size: Option<u64>,
    pub window: u64,
    pub dictionary: u32,
    /// Whether any frame has a checksum.
    pub checked: bool,
    /// The last checksum.
    pub checksum: u32,
    /// Why reading stopped early.
    pub fault: Option<Fault>,
}

pub fn list(input: &mut (impl Read + Seek)) -> Result<Listing> {
    let end = input.seek(SeekFrom::End(0))?;
    input.seek(SeekFrom::Start(0))?;
    let mut l = Listing {
        compressed: end,
        size: Some(0),
        ..Listing::default()
    };
    // Buffering would read far more than the headers of large blocks.
    while input.stream_position()? < end {
        match frame(input, &mut l, end) {
            Ok(()) => {}
            Err(e) => {
                l.fault = Some(fault_of(&e).ok_or(e)?);
                break;
            }
        }
    }
    Ok(l)
}

fn skip(input: &mut (impl Read + Seek), n: u64, end: u64) -> Result<()> {
    if input
        .stream_position()?
        .checked_add(n)
        .is_none_or(|p| p > end)
    {
        return Err(fault(Fault::Truncated));
    }
    input.seek(SeekFrom::Current(n as i64)).map(|_| ())
}

fn frame(input: &mut (impl Read + Seek), l: &mut Listing, end: u64) -> Result<()> {
    let read = decode::read;
    let magic = read(input, 4)? as u32;
    if magic >> 4 == 0x184d2a5 {
        let n = read(input, 4)?;
        l.skipped += 1;
        return skip(input, n, end);
    }
    if magic != MAGIC {
        return Err(fault(Fault::Unsupported));
    }
    let h = read(input, 1)? as usize;
    let single = h & 32 != 0;
    if !single {
        let x = read(input, 1)?;
        let base = 1024u64 << (x >> 3);
        l.window = base + base / 8 * (x & 7);
    }
    l.dictionary = read(input, [0, 1, 2, 4][h & 3])? as u32;
    let width = [usize::from(single), 2, 4, 8][h >> 6];
    if width == 0 {
        l.size = None;
    } else {
        let n = read(input, width)? + if width == 2 { 256 } else { 0 };
        l.size = l.size.map(|s| s.saturating_add(n));
        if single {
            l.window = n;
        }
    }
    loop {
        let b = read(input, 3)?;
        skip(input, if (b >> 1) & 3 == 1 { 1 } else { b >> 3 }, end)?;
        if b & 1 != 0 {
            break;
        }
    }
    if h & 4 != 0 {
        l.checked = true;
        l.checksum = read(input, 4)? as u32;
    }
    l.frames += 1;
    Ok(())
}
