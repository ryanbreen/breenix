//! PKWARE APPNOTE 6.3.10 §§4.3–4.6. Positions are absolute, single-disk
//! offsets. Validate the index and physical extents before output.
use super::*;
use std::io::SeekFrom;

// Local resource policy. Stream payloads, including large Zip64 members.
// Limit bookkeeping independently of the size of the input file.
const DIRECTORY_LIMIT: u64 = 16 << 20;
const MEMBER_LIMIT: u64 = 131072;
const OUTPUT_LIMIT: u64 = 16 << 30;
/// No end-of-central-directory record: not a ZIP file, or a damaged one.
pub(super) const MISSING_END: &str = "missing ZIP end record";

// Little-endian fields (§4.3.3). Callers obtain the entire fixed header first.
fn short(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn long(b: &[u8], i: usize) -> u32 {
    u32::from(short(b, i)) | (u32::from(short(b, i + 2)) << 16)
}
fn wide(b: &[u8], i: usize) -> u64 {
    u64::from(long(b, i)) | (u64::from(long(b, i + 4)) << 32)
}
fn take<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (item, rest) = data
        .split_at_checked(n)
        .ok_or_else(|| bad("short ZIP field"))?;
    *data = rest;
    Ok(item)
}
fn check(ok: bool) -> Result<()> {
    if !ok {
        return Err(bad("invalid ZIP directory"));
    }
    Ok(())
}
fn at<const N: usize>(r: &mut (impl Read + Seek), position: u64) -> Result<[u8; N]> {
    r.seek(SeekFrom::Start(position))?;
    let mut buf = [0; N];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub(super) struct Directory {
    pub entries: Vec<Member>,
    pub comment: Vec<u8>,
}

impl Directory {
    pub fn read(r: &mut (impl Read + Seek), work: &mut Work) -> Result<Self> {
        // §§4.3.14–16. Only a candidate whose comment ends at EOF can
        // terminate the archive. The comment length is an unsigned short.
        let eof = r.seek(SeekFrom::End(0))?;
        let tail_len = eof.min(22 + u16::MAX as u64);
        work.charge(tail_len + 1)?;
        r.seek(SeekFrom::Start(eof - tail_len))?;
        let tail = bytes(r, tail_len, 22 + u16::MAX as usize)?;
        let pos = (0..tail.len().saturating_sub(21))
            .rev()
            .find(|&i| {
                tail[i..].starts_with(b"PK\x05\x06")
                    && i + 22 + short(&tail, i + 20) as usize == tail.len()
            })
            .ok_or_else(|| bad(MISSING_END))?;
        let h = &tail[pos..];
        let mut end = eof - tail_len + pos as u64;
        check(long(h, 4) == 0)?;
        let mut count = u64::from(short(h, 10));
        let mut size = u64::from(long(h, 12));
        let mut start = u64::from(long(h, 16));
        let locator = if end >= 20 {
            Some(at::<20>(r, end - 20)?)
        } else {
            None
        };
        if let Some(loc) = locator.filter(|l| l.starts_with(b"PK\x06\x07")) {
            check(long(&loc, 4) == 0 && long(&loc, 16) == 1)?;
            let offset = wide(&loc, 8);
            let z = at::<56>(r, offset)?;
            check(
                z.starts_with(b"PK\x06\x06")
                    && wide(&z, 4) >= 44
                    && offset
                        .checked_add(12)
                        .and_then(|v| v.checked_add(wide(&z, 4)))
                        == Some(end - 20),
            )?;
            check(wide(&z, 16) == 0 && wide(&z, 24) == wide(&z, 32))?;
            for (field, value, marker) in [
                (&mut count, wide(&z, 32), u16::MAX as u64),
                (&mut size, wide(&z, 40), u32::MAX as u64),
                (&mut start, wide(&z, 48), u32::MAX as u64),
            ] {
                check(*field == marker || *field == value)?;
                *field = value;
            }
            end = offset;
        }
        check(short(h, 8) == short(h, 10) && start.checked_add(size) == Some(end))?;
        if size > DIRECTORY_LIMIT || count > MEMBER_LIMIT || count > size / 46 {
            return Err(bad("ZIP directory exceeds limit"));
        }
        work.charge(size)?;
        r.seek(SeekFrom::Start(start))?;
        let central = bytes(r, size, DIRECTORY_LIMIT as usize)?;
        let mut rest = &central[..];
        let mut entries = Vec::with_capacity(count as usize);
        let mut remaining = OUTPUT_LIMIT;
        for _ in 0..count {
            let member = central_entry(&mut rest)?;
            remaining = remaining
                .checked_sub(member.size)
                .ok_or_else(|| bad("ZIP output size exceeds limit"))?;
            entries.push(member);
        }
        check(rest.is_empty())?;
        // Directory order controls listing and -p. Physical order bounds
        // each local header, payload, and descriptor by the next header.
        let mut order: Vec<_> = (0..entries.len()).collect();
        order.sort_unstable_by_key(|&i| entries[i].offset);
        let mut boundary = start;
        for i in order.into_iter().rev() {
            let entry = &mut entries[i];
            let offset = entry.offset;
            entry.locate(r, boundary, work)?;
            boundary = offset;
        }
        Ok(Self {
            entries,
            comment: h[22..].to_vec(),
        })
    }
}

// §4.5.3 fields appear in sentinel order. §4.6, extended timestamp:
// flag bit 0 designates a modification time in the directory.
#[derive(Default)]
struct Extra<'a> {
    zip64: Option<&'a [u8]>,
    modified: Option<i64>,
}
impl<'a> Extra<'a> {
    fn parse(mut data: &'a [u8]) -> Result<Self> {
        let mut result = Self::default();
        while !data.is_empty() {
            let field = take(&mut data, 4)?;
            let value = take(&mut data, short(field, 2) as usize)?;
            match short(field, 0) {
                1 => check(result.zip64.replace(value).is_none())?,
                0x5455 if value.len() >= 5 && value[0] & 1 != 0 => {
                    result.modified = Some(long(value, 1) as i32 as i64);
                }
                _ => {}
            }
        }
        Ok(result)
    }
    fn expand(&mut self, n: u32) -> Result<u64> {
        if n != u32::MAX {
            return Ok(n.into());
        }
        let rest = self
            .zip64
            .as_mut()
            .ok_or_else(|| bad("missing Zip64 field"))?;
        Ok(wide(take(rest, 8)?, 0))
    }
}

// §§4.4.4–5 and 7. Bit 3 permits placeholder lengths in the local header.
const DESCRIPTOR: u16 = 1 << 3;
fn supported(flags: u16, method: u16) -> Result<()> {
    if flags & (1 | 1 << 6 | 1 << 13) != 0 || method == 99 {
        return Err(bad("ZIP encryption is not supported"));
    }
    match method {
        0 | 8 | 12 | 14 | 95 => Ok(()),
        9 => Err(bad("Deflate64 is not supported")),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported ZIP method {method}"),
        )),
    }
}

fn central_entry(data: &mut &[u8]) -> Result<Member> {
    // §§4.3.12 and 4.4.2–17. Unix creators store st_mode in the upper
    // attribute word. Preserve name bytes regardless of the language bit.
    let h = take(data, 46)?;
    check(h.starts_with(b"PK\x01\x02"))?;
    let flags = short(h, 8);
    let method = short(h, 10);
    supported(flags, method)?;
    let name = take(data, short(h, 28) as usize)?;
    check(!name.is_empty() && name.len() <= PATH_LIMIT && !name.contains(&0))?;
    let fields = take(data, short(h, 30) as usize)?;
    let mut extra = Extra::parse(fields)?;
    let comment = take(data, short(h, 32) as usize)?;
    let size = extra.expand(long(h, 24))?;
    let compressed = extra.expand(long(h, 20))?;
    let offset = extra.expand(long(h, 42))?;
    let disk = short(h, 34);
    if disk == u16::MAX {
        check(
            long(
                take(
                    extra
                        .zip64
                        .as_mut()
                        .ok_or_else(|| bad("missing Zip64 disk"))?,
                    4,
                )?,
                0,
            ) == 0,
        )?;
    } else {
        check(disk == 0)?
    }
    let unix = if h[5] == 3 {
        u32::from(short(h, 40))
    } else {
        0
    };
    let directory = name.ends_with(b"/") || unix & TYPE == DIR || h[38] & 0x10 != 0;
    let kind = if directory {
        DIR
    } else if unix & TYPE == SYM {
        SYM
    } else {
        FILE
    };
    // zip's stdin fixture records the pipe mode on the data member.
    // Materialize those bytes as a regular file.
    let pipe = unix & TYPE == crate::FIFO && kind == FILE;
    if unix & TYPE != 0 && unix & TYPE != kind && !pipe
        || directory && size != 0
        || kind == SYM && size > PATH_LIMIT as u64
    {
        return Err(bad("invalid ZIP file type or size"));
    }
    let mode = if unix != 0 && !pipe {
        unix & 0o777
    } else if directory {
        0o755
    } else if h[38] & 1 != 0 {
        0o444
    } else {
        0o644
    };
    Ok(Member {
        creator: short(h, 4),
        needed: short(h, 6),
        attr: short(h, 36),
        external: long(h, 38),
        extra: fields.to_vec(),
        local_extra: (0, 0),
        name: name.to_vec(),
        comment: comment.to_vec(),
        flags,
        method,
        offset,
        compressed,
        size,
        crc: long(h, 16),
        kind,
        mode,
        modified: extra.modified,
        dos: long(h, 12),
    })
}

impl Member {
    fn locate(&mut self, r: &mut (impl Read + Seek), bound: u64, work: &mut Work) -> Result<()> {
        // §§4.3.7–9. Use compressed size to locate the descriptor.
        let overlap = || bad("overlapping ZIP entries");
        let room = bound
            .checked_sub(self.offset)
            .filter(|&len| len >= 30)
            .ok_or_else(overlap)?;
        let h = at::<30>(r, self.offset)?;
        check(h.starts_with(b"PK\x03\x04"))?;
        supported(short(&h, 6), short(&h, 8))?;
        check(short(&h, 6) == self.flags && short(&h, 8) == self.method)?;
        let len = short(&h, 26) as usize;
        let extra_len = short(&h, 28) as usize;
        let header = 30 + (len + extra_len) as u64;
        let space = room
            .checked_sub(header)
            .and_then(|n| n.checked_sub(self.compressed))
            .ok_or_else(overlap)?;
        work.charge(header)?;
        check(len == self.name.len() && bytes(r, len as u64, PATH_LIMIT)? == self.name)?;
        let ext = bytes(r, extra_len as u64, u16::MAX as usize)?;
        let mut extra = Extra::parse(&ext)?;
        self.modified = self.modified.or(extra.modified);
        let big = extra.zip64.is_some()
            || self.size > u32::MAX as u64
            || self.compressed > u32::MAX as u64;
        let size = extra.expand(long(&h, 22))?;
        let packed = extra.expand(long(&h, 18))?;
        let descriptor = self.flags & DESCRIPTOR != 0;
        let agrees = |local, central| local == central || descriptor && local == 0;
        if !agrees(u64::from(long(&h, 14)), u64::from(self.crc)) {
            return Err(bad("inconsistent ZIP CRC"));
        }
        if !agrees(size, self.size)
            || !agrees(packed, self.compressed)
            || self.method == 0 && self.size != self.compressed
        {
            return Err(bad("inconsistent ZIP sizes"));
        }
        self.offset += header;
        self.local_extra = (self.offset - extra_len as u64, extra_len as u16);
        if descriptor {
            r.seek(SeekFrom::Start(self.offset + self.compressed))?;
            let data = bytes(r, space.min(24), 24)?;
            let matches = |d: &[u8]| {
                d.len() >= if big { 20 } else { 12 }
                    && long(d, 0) == self.crc
                    && if big {
                        wide(d, 4) == self.compressed && wide(d, 12) == self.size
                    } else {
                        u64::from(long(d, 4)) == self.compressed
                            && u64::from(long(d, 8)) == self.size
                    }
            };
            // The CRC itself can equal the optional signature.
            if !matches(&data) && !data.strip_prefix(b"PK\x07\x08").is_some_and(matches) {
                return Err(bad("invalid ZIP data descriptor"));
            }
        }
        Ok(())
    }
}
