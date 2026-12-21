//! Single-file conversion as in the GNU gzip manual §1. Signatures,
//! flag bits, sizes, and field offsets follow PKWARE APPNOTE §§4.3.7–16,
//! 4.4.4–5, and 4.5.3. Skip the archive name before decoding.
use super::*;

fn word(b: &[u8], p: usize) -> u16 {
    u16::from_le_bytes([b[p], b[p + 1]])
}
fn long(b: &[u8], p: usize) -> u32 {
    u32::from(word(b, p)) | (u32::from(word(b, p + 2)) << 16)
}
fn skip(input: &mut impl Read, n: u64, work: &mut Work) -> io::Result<()> {
    work.charge(n)?;
    if io::copy(&mut input.take(n), &mut io::sink())? != n {
        return Err(corrupt());
    }
    Ok(())
}

pub fn unzip(input: &mut impl BufRead, out: &mut impl Write, work: &mut Work) -> io::Result<Stats> {
    read_zip(input, out, work, false)
}

/// funzip stops after the first payload and its data descriptor.
pub fn first_member(
    input: &mut impl BufRead,
    out: &mut impl Write,
    work: &mut Work,
) -> io::Result<Stats> {
    read_zip(input, out, work, true)
}

fn read_zip(
    input: &mut impl BufRead,
    out: &mut impl Write,
    work: &mut Work,
    first_only: bool,
) -> io::Result<Stats> {
    let h = read::<30>(input)?;
    if long(&h, 0) != 0x04034b50 {
        return Err(corrupt());
    }
    let flags = word(&h, 6);
    if flags & 1 != 0 {
        return Err(invalid("encrypted zip file"));
    }
    let descriptor = flags & 8 != 0;
    let method = word(&h, 8);
    let header = 30 + u64::from(word(&h, 26)) + u64::from(word(&h, 28));
    skip(input, header - 30, work)?;
    let mut checked = framing::Checked {
        out,
        stats: Stats {
            header,
            members: 1,
            ..Stats::default()
        },
        format: Format::Gzip,
    };
    let mut crc = long(&h, 14);
    let mut length = long(&h, 22);
    let mut compressed = long(&h, 18);
    // Take counts consumed bytes, including bit-reader lookahead only
    // once it has been consumed. Do not allocate from a declared size.
    let mut payload = input.by_ref().take(u64::MAX);
    match method {
        8 => inflate::Inflater::new().inflate(&mut payload, &mut checked, WINDOW, work)?,
        // funzip can use matching local lengths to delimit stored data.
        // Verify the following descriptor against the bytes actually read.
        // gzip's single-file conversion rejects stored descriptors.
        0 if (!descriptor || first_only) && length == compressed => {
            work.charge(length.into())?;
            if io::copy(&mut payload.by_ref().take(length.into()), &mut checked)?
                != u64::from(length)
            {
                return Err(corrupt());
            }
        }
        _ => return Err(invalid("unsupported zip compression method")),
    }
    let consumed = u64::MAX - payload.limit();
    if descriptor {
        crc = u32::from_le_bytes(read(input)?);
        if crc == 0x08074b50 {
            crc = u32::from_le_bytes(read(input)?);
        }
        // APPNOTE §§4.3.9 and 4.5.3. A streamed ZIP64 local header
        // reserves both sizes. funzip must consume both 64-bit fields
        // before looking for the next local signature.
        if first_only && compressed == u32::MAX && length == u32::MAX {
            let packed = u64::from_le_bytes(read(input)?);
            let size = u64::from_le_bytes(read(input)?);
            if packed != consumed || size != checked.stats.size {
                return Err(corrupt());
            }
            checked.stats.verify(crc, size as u32)?;
            return Ok(checked.stats);
        }
        // gzip 1.13 interprets a streaming descriptor as 32-bit even
        // with ZIP64 sentinels (gzip/suite/inputs/zip.in).
        let fields = read::<8>(input)?;
        compressed = long(&fields, 0);
        length = long(&fields, 4);
    }
    checked.stats.verify(crc, length)?;
    if u64::from(compressed) != consumed {
        return Err(corrupt());
    }
    if first_only {
        return Ok(checked.stats);
    }
    let multiple = || invalid("has more than one entry -- unchanged");
    let signature = u32::from_le_bytes(read(input)?);
    if signature == 0x04034b50 {
        return Err(multiple());
    }
    if signature != 0x02014b50 {
        return Err(corrupt());
    }
    let dir = read::<42>(input)?;
    if long(&dir, 12) != crc
        || long(&dir, 16) != compressed
        || long(&dir, 20) != length
        || word(&dir, 6) != method
    {
        return Err(corrupt());
    }
    skip(
        input,
        [24, 26, 28]
            .into_iter()
            .map(|i| u64::from(word(&dir, i)))
            .sum(),
        work,
    )?;
    let end = read::<22>(input)?;
    if long(&end, 0) != 0x06054b50 || word(&end, 8) != 1 || word(&end, 10) != 1 {
        return Err(multiple());
    }
    skip(input, word(&end, 20).into(), work)?;
    Ok(checked.stats)
}
