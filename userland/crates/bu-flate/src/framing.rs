use super::*;
use bu_crc::{adler32, crc32};

#[derive(Default, Debug)]
pub struct Stats {
    pub size: u64,
    pub checksum: u32,
    pub header: u64,
    pub members: u64,
    pub trailing: bool,
}

pub(super) struct Checked<'a, W> {
    pub out: &'a mut W,
    pub stats: Stats,
    pub format: Format,
}
impl<W: Write> Write for Checked<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.out.write(buf)?;
        self.stats.update(self.format, &buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}
impl Stats {
    pub(super) fn update(&mut self, format: Format, buf: &[u8]) {
        self.size += buf.len() as u64;
        self.checksum = match format {
            Format::Zlib => adler32(self.checksum, buf),
            Format::Gzip => crc32(self.checksum, buf),
            Format::Raw => 0,
        };
    }
    pub(super) fn verify(&self, crc: u32, size: u32) -> io::Result<()> {
        if self.checksum != crc {
            return Err(invalid("invalid compressed data--crc error"));
        }
        if self.size as u32 != size {
            return Err(invalid("invalid compressed data--length error"));
        }
        Ok(())
    }
}

// RFC 1952 §2.3.1. Skip names, comments, and extra data without
// interpreting file names as paths or retaining unbounded metadata.
fn gzip_header(input: &mut impl Read, work: &mut Work) -> io::Result<u64> {
    let header = read::<10>(input)?;
    if header[..2] != [31, 139] {
        return Err(invalid("not in gzip format"));
    }
    if header[2] != 8 {
        return Err(invalid("unknown compression method"));
    }
    let flags = header[3];
    if flags & 0xe0 != 0 {
        return Err(invalid("is encrypted or has reserved flags set"));
    }
    let mut crc = crc32(0, &header);
    let mut size = 10;
    let mut next = || -> io::Result<u8> {
        work.charge(1)?;
        let byte = read::<1>(input)?;
        crc = crc32(crc, &byte);
        size += 1;
        Ok(byte[0])
    };
    if flags & 4 != 0 {
        let length = u16::from_le_bytes([next()?, next()?]);
        for _ in 0..length {
            next()?;
        }
    }
    for flag in [8, 16] {
        if flags & flag != 0 {
            while next()? != 0 {}
        }
    }
    if flags & 2 != 0 {
        if u16::from_le_bytes(read(input)?) != crc as u16 {
            return Err(invalid("header checksum error"));
        }
        size += 2;
    }
    Ok(size)
}

/// Decode raw DEFLATE, a zlib stream, or concatenated gzip members.
/// Raw and zlib leave subsequent bytes in the caller's buffered reader.
/// Size and checksum describe the final member, as in gzip --list.
pub fn decode(
    input: &mut impl BufRead,
    out: &mut impl Write,
    format: Format,
    work: &mut Work,
) -> io::Result<Stats> {
    let mut members = 0;
    loop {
        work.charge(1)?;
        members += 1;
        let mut stats = Stats {
            members,
            ..Stats::default()
        };
        let mut window = WINDOW;
        match format {
            Format::Raw => (),
            Format::Gzip => {
                // The lookahead after a trailer consumed the first magic byte.
                let prefix: &[u8] = if members == 1 { &[] } else { &[31] };
                stats.header = gzip_header(&mut prefix.chain(&mut *input), work)?;
            }
            Format::Zlib => {
                // RFC 1950 §2.2, including the advertised window bound.
                let [cmf, flg] = read(input)?;
                if cmf & 15 != 8 || cmf >> 4 > 7 || u16::from_be_bytes([cmf, flg]) % 31 != 0 {
                    return Err(corrupt());
                }
                if flg & 32 != 0 {
                    return Err(invalid("preset dictionary required"));
                }
                window = 1 << ((cmf >> 4) + 8);
                stats.header = 2;
                stats.checksum = 1;
            }
        }
        let mut checked = Checked { out, format, stats };
        inflate::inflate(input, &mut checked, window, work)?;
        let mut result = checked.stats;
        match format {
            Format::Raw => return Ok(result),
            Format::Zlib => {
                if u32::from_be_bytes(read(input)?) != result.checksum {
                    return Err(invalid("Adler-32 mismatch"));
                }
                return Ok(result);
            }
            Format::Gzip => {
                result.verify(
                    u32::from_le_bytes(read(input)?),
                    u32::from_le_bytes(read(input)?),
                )?;
                // The two magic bytes may straddle a buffer boundary.
                if input.fill_buf()?.first() == Some(&31) {
                    input.consume(1);
                    if input.fill_buf()?.first() == Some(&139) {
                        continue;
                    }
                    work.charge(1)?;
                    result.trailing = true;
                }
                loop {
                    let bytes = input.fill_buf()?;
                    if bytes.is_empty() {
                        return Ok(result);
                    }
                    let n = bytes.len();
                    work.charge(n as u64)?;
                    result.trailing |= bytes.iter().any(|&b| b != 0);
                    input.consume(n);
                }
            }
        }
    }
}

/// Write one member. The optional name is a basename in native bytes.
/// Level 0 writes stored blocks, and levels 1 through 9 search for matches.
pub fn encode(
    input: &mut impl Read,
    out: &mut impl Write,
    format: Format,
    level: u8,
    name: Option<&[u8]>,
    mtime: u32,
) -> io::Result<Stats> {
    if level > 9 {
        return Err(invalid("invalid compression level"));
    }
    let mut stats = Stats {
        members: 1,
        ..Stats::default()
    };
    match format {
        Format::Raw => (),
        Format::Gzip => {
            if name.is_some_and(|n| n.contains(&0) || n.contains(&b'/')) {
                return Err(invalid("invalid gzip basename"));
            }
            out.write_all(&[31, 139, 8, if name.is_some() { 8 } else { 0 }])?;
            out.write_all(&mtime.to_le_bytes())?;
            // XFL and Unix OS, RFC 1952 §2.3.1.
            out.write_all(&[
                match level {
                    1 => 4,
                    9 => 2,
                    _ => 0,
                },
                3,
            ])?;
            stats.header = 10;
            if let Some(n) = name {
                out.write_all(n)?;
                out.write_all(&[0])?;
                stats.header += n.len() as u64 + 1;
            }
        }
        Format::Zlib => {
            let flg = match level {
                0 | 1 => 0,
                2..=5 => 64,
                6 => 128,
                _ => 192,
            };
            let h = 0x7800u16 | flg;
            out.write_all(&(h + (31 - h % 31) % 31).to_be_bytes())?;
            stats.header = 2;
            stats.checksum = 1;
        }
    }
    deflate::deflate(input, out, level, format, &mut stats)?;
    match format {
        Format::Gzip => {
            out.write_all(&stats.checksum.to_le_bytes())?;
            out.write_all(&(stats.size as u32).to_le_bytes())?;
        }
        Format::Zlib => out.write_all(&stats.checksum.to_be_bytes())?,
        Format::Raw => (),
    }
    Ok(stats)
}
