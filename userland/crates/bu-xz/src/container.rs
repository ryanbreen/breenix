//! The .xz File Format 1.2.1, sections 1.2 (VLI), 2 (streams),
//! 3 (blocks), 4 (index), 5.3 (filters), and 6 (CRC).
use super::*;
use bu_crc::crc32;
use io::{Result, Seek, SeekFrom};

pub fn le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}
pub fn crc(bytes: &[u8]) -> Result<()> {
    let (data, sum) = bytes.split_at(bytes.len() - 4);
    require(crc32(0, data) == le(sum))
}
pub fn header(h: &[u8]) -> Result<u8> {
    if &h[..6] != MAGIC {
        return Err(error(FORMAT));
    }
    crc(&h[6..])?;
    if h[6] != 0 || h[7] > 15 {
        return Err(error(UNSUPPORTED));
    }
    Ok(h[7])
}
fn footer(f: &[u8]) -> Result<(u64, u8)> {
    require(&f[10..] == b"YZ" && le(f) == crc32(0, &f[4..10]) && f[8] == 0)?;
    Ok(((le(&f[4..]) as u64 + 1) * 4, f[9]))
}
pub fn verify_footer(f: &[u8], size: usize, id: u8) -> Result<()> {
    require(footer(f)? == (size as u64, id))
}

pub fn vli(mut get: impl FnMut() -> Result<u8>) -> Result<u64> {
    let mut n = 0;
    for shift in (0..63).step_by(7) {
        let b = get()?;
        require(b != 0 || shift == 0)?;
        n |= u64::from(b & 127) << shift;
        if b < 128 {
            return Ok(n);
        }
    }
    Err(error(BAD))
}
fn next(s: &mut &[u8]) -> Result<u8> {
    let (&b, rest) = s.split_first().ok_or_else(|| error(BAD))?;
    *s = rest;
    Ok(b)
}
fn number(s: &mut &[u8]) -> Result<u64> {
    vli(|| next(s))
}
pub struct Block {
    pub packed: Option<u64>,
    pub unpacked: Option<u64>,
    pub dict: usize,
    pub delta: Vec<usize>,
}
pub fn block(h: &[u8]) -> Result<Block> {
    crc(h)?;
    let flags = h[1];
    if flags & 0x3c != 0 {
        return Err(error(UNSUPPORTED));
    }
    let mut s = &h[2..h.len() - 4];
    let packed = (flags & 64 != 0).then(|| number(&mut s)).transpose()?;
    require(packed != Some(0))?;
    let unpacked = (flags & 128 != 0).then(|| number(&mut s)).transpose()?;
    let mut delta = vec![];
    let mut dict = 0;
    for i in 0..=flags & 3 {
        let id = number(&mut s)?;
        if (4..=11).contains(&id) {
            return Err(error(BCJ));
        }
        if number(&mut s)? != 1 {
            return Err(error(UNSUPPORTED));
        }
        let prop = next(&mut s)? as usize;
        match id {
            3 if i < flags & 3 => delta.push(prop + 1),
            0x21 if i == flags & 3 && prop <= 40 => {
                dict = if prop == 40 {
                    u32::MAX as usize
                } else {
                    (2 + (prop & 1)) << (prop / 2 + 11)
                }
            }
            _ => return Err(error(UNSUPPORTED)),
        }
    }
    require(s.iter().all(|&b| b == 0))?;
    delta.reverse();
    Ok(Block {
        packed,
        unpacked,
        dict,
        delta,
    })
}

#[derive(Default)]
pub struct Listing {
    pub streams: u64,
    pub blocks: u64,
    pub compressed: u64,
    pub unpacked: u64,
    pub checks: u16,
}
impl Listing {
    pub fn check_names(&self) -> String {
        let names = [
            "None",
            "CRC32",
            "Unknown-2",
            "Unknown-3",
            "CRC64",
            "Unknown-5",
            "Unknown-6",
            "Unknown-7",
            "Unknown-8",
            "Unknown-9",
            "SHA-256",
            "Unknown-11",
            "Unknown-12",
            "Unknown-13",
            "Unknown-14",
            "Unknown-15",
        ];
        names
            .iter()
            .enumerate()
            .filter_map(|(id, &name)| (self.checks & (1 << id) != 0).then_some(name))
            .collect::<Vec<_>>()
            .join(" ")
    }
}
fn at<const N: usize>(r: &mut impl ReadSeek, offset: u64) -> Result<[u8; N]> {
    let mut buf = [0; N];
    r.seek(SeekFrom::Start(offset))?;
    r.read_exact(&mut buf)?;
    Ok(buf)
}
trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Walk backwards using footer sizes. Listing never expands payload data.
pub fn list(mut r: impl Read + Seek) -> Result<Listing> {
    let mut end = r.seek(SeekFrom::End(0))?;
    if end < 12 || &at::<6>(&mut r, 0)? != MAGIC {
        return Err(error(FORMAT));
    }
    let mut info = Listing {
        compressed: end,
        ..Listing::default()
    };
    while end > 0 {
        require(end >= 12)?;
        let f = at::<12>(&mut r, end - 12)?;
        if f[8..] == [0; 4] {
            end -= 4;
            continue;
        }
        let (size, id) = footer(&f)?;
        require(size <= end - 12)?;
        if size > 8 * MIB as u64 {
            return Err(error("Index exceeds memory limit"));
        }
        end -= 12 + size;
        r.seek(SeekFrom::Start(end))?;
        let mut index = vec![0; size as usize];
        r.read_exact(&mut index)?;
        crc(&index)?;
        let mut s = &index[..index.len() - 4];
        require(next(&mut s)? == 0)?;
        let count = number(&mut s)?;
        for _ in 0..count {
            let unpadded = number(&mut s)?;
            require(unpadded >= 5 && unpadded <= end)?;
            end = end
                .checked_sub((unpadded + 3) & !3)
                .ok_or_else(|| error(BAD))?;
            info.unpacked = info
                .unpacked
                .checked_add(number(&mut s)?)
                .ok_or_else(|| error(BAD))?;
        }
        require(s.len() < 4 && s.iter().all(|&b| b == 0) && end >= 12)?;
        end -= 12;
        require(header(&at::<12>(&mut r, end)?)? == id)?;
        info.streams += 1;
        info.blocks += count;
        info.checks |= 1 << id;
    }
    require(info.streams != 0)?;
    Ok(info)
}

pub fn put(buf: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        buf.push(n as u8 | 128);
        n >>= 7
    }
    buf.push(n as u8)
}
fn finish(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0)
    }
    buf.extend_from_slice(&crc32(0, buf).to_le_bytes())
}
pub fn start(w: &mut impl Write) -> Result<()> {
    w.write_all(MAGIC)?;
    let mut flags = vec![0, 4]; // xz(1) default CRC64
    flags.extend_from_slice(&crc32(0, &flags).to_le_bytes());
    w.write_all(&flags)
}
pub fn block_header(dict: usize, sizes: Option<(usize, usize)>) -> Vec<u8> {
    let mut h = vec![0, 0];
    if let Some((c, u)) = sizes {
        h[1] = 0xc0;
        put(&mut h, c as u64);
        put(&mut h, u as u64)
    }
    h.extend_from_slice(&[0x21, 1, 2 * (dict.ilog2() as u8 - 12)]);
    h[0] = h.len().div_ceil(4) as u8;
    finish(&mut h);
    h
}
pub fn end(w: &mut impl Write, count: u64, records: &[u8]) -> Result<()> {
    let mut index = vec![0];
    put(&mut index, count);
    index.extend_from_slice(records);
    finish(&mut index);
    w.write_all(&index)?;
    let mut tail = ((index.len() / 4 - 1) as u32).to_le_bytes().to_vec();
    tail.extend_from_slice(&[0, 4]);
    w.write_all(&crc32(0, &tail).to_le_bytes())?;
    w.write_all(&tail)?;
    w.write_all(b"YZ")
}
