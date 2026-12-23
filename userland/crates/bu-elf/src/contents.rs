//! Section contents as a debugger needs them: decompressed, and with the
//! relocations of an unlinked object applied.
use super::*;
use std::borrow::Cow;

/// SHF_COMPRESSED. The contents start with an Elf64_Chdr (gABI, "Compression Header").
pub const COMPRESSED: u64 = 0x800;
const ZLIB: u32 = 1;
const ZSTD: u32 = 2;
/// The largest section this reader expands.
const LIMIT: u64 = 1 << 30;

/// A writer that refuses more than the size that the section header promises.
struct Bounded(Vec<u8>, usize);
impl std::io::Write for Bounded {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > self.1 - self.0.len() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.0.extend(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The compression type, the size and the alignment of the original, and the stream.
pub fn compression_header(data: &[u8]) -> Result<(u32, u64, u64, &[u8])> {
    let (header, stream) = data.split_at_checked(24).ok_or(BAD)?;
    Ok((word(header, 0), long(header, 8), long(header, 16), stream))
}

/// The size of the original and the stream, in GNU's older form of compression: the
/// name starts with .zdebug, and the contents with "ZLIB" and the size, high byte first.
pub fn gnu_compression<'a>(name: &[u8], data: &'a [u8]) -> Option<(u64, &'a [u8])> {
    let data = data.strip_prefix(b"ZLIB")?;
    let (size, stream) = data.split_first_chunk()?;
    name.starts_with(b".zdebug")
        .then_some((u64::from_be_bytes(*size), stream))
}

pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    let (kind, size, _, stream) = compression_header(data)?;
    expand(kind, size, stream)
}

/// Expand the stream of GNU's older form, which is always zlib's.
pub fn decompress_gnu(size: u64, stream: &[u8]) -> Result<Vec<u8>> {
    expand(ZLIB, size, stream)
}

fn expand(kind: u32, size: u64, stream: &[u8]) -> Result<Vec<u8>> {
    if size > LIMIT {
        return Err("compressed section is too large");
    }
    let mut out = Bounded(Vec::new(), size as usize);
    let done = match kind {
        ZLIB => {
            let mut work = bu_flate::Work::default();
            bu_flate::decode(&mut &*stream, &mut out, bu_flate::Format::Zlib, &mut work).map(|_| ())
        }
        ZSTD => bu_zstd::decode(stream, &mut out),
        _ => return Err("unknown compression type"),
    };
    if done.is_err() || out.0.len() as u64 != size {
        return Err("unable to decompress section");
    }
    Ok(out.0)
}

/// The width of an absolute or relative data relocation, and whether it is relative.
fn data_relocation(machine: u16, kind: u32) -> Option<(usize, bool)> {
    // AAELF64 "Data relocations", and AMD64 psABI "Relocation Types".
    Some(match (machine, kind) {
        (183, 257) | (62, 1) => (8, false),
        (183, 258) | (62, 10 | 11) => (4, false),
        (183, 259) | (62, 12) => (2, false),
        (62, 14) => (1, false),
        (183, 260) | (62, 24) => (8, true),
        (183, 261) | (62, 2) => (4, true),
        (183, 262) | (62, 13) => (2, true),
        (62, 15) => (1, true),
        _ => return None,
    })
}

impl Section<'_> {
    /// Whether the contents are compressed, in either form.
    pub fn compressed(&self) -> bool {
        self.kind != 8
            && (self.flags & COMPRESSED != 0 || gnu_compression(self.name, self.data).is_some())
    }
}

impl<'a> Elf<'a> {
    /// The contents of a section, expanded if they are compressed.
    pub fn contents(&self, index: usize) -> Result<Cow<'a, [u8]>> {
        let section = self.sections.get(index).ok_or(BAD)?;
        if section.flags & COMPRESSED != 0 && section.kind != 8 {
            decompress(section.data).map(Cow::Owned)
        } else if let Some((size, stream)) = gnu_compression(section.name, section.data) {
            decompress_gnu(size, stream).map(Cow::Owned)
        } else {
            Ok(Cow::Borrowed(section.data))
        }
    }

    /// An address that is unique across the sections of an unlinked object, whose
    /// sections all start at zero.
    pub fn spread(&self, section: usize) -> u64 {
        match self.sections.get(section) {
            Some(s) if self.kind == 1 && s.flags & 2 != 0 => (section as u64) << 40,
            _ => 0,
        }
    }

    /// The contents with the relocations against them applied. `base` places the
    /// section of each symbol.
    pub fn relocated(&self, index: usize, base: impl Fn(usize) -> u64) -> Result<Cow<'a, [u8]>> {
        let mut data = self.contents(index)?;
        if self.kind != 1 {
            return Ok(data);
        }
        for table in self
            .sections
            .iter()
            .filter(|s| matches!(s.kind, 4 | 9) && s.info as usize == index)
        {
            let links = self.sections.get(table.link as usize).ok_or(BAD)?;
            let symbols = self.symbols(links)?;
            let step = if table.kind == 4 { 24 } else { 16 };
            for row in table.data.chunks_exact(step) {
                let info = long(row, 8);
                let Some((width, relative)) = data_relocation(self.machine, info as u32) else {
                    continue;
                };
                let symbol = symbols.get((info >> 32) as usize).ok_or(BAD)?;
                let place = long(row, 0);
                let at = usize::try_from(place).map_err(|_| BAD)?;
                let Some(field) = at
                    .checked_add(width)
                    .and_then(|end| data.to_mut().get_mut(at..end))
                else {
                    continue;
                };
                let mut value = symbol.value.wrapping_add(if symbol.shndx < 0xff00 {
                    base(symbol.shndx.into())
                } else {
                    0
                });
                if step == 24 {
                    value = value.wrapping_add(long(row, 16));
                } else {
                    let mut old = [0; 8];
                    old[..width].copy_from_slice(field);
                    value = value.wrapping_add(u64::from_le_bytes(old));
                }
                if relative {
                    value = value.wrapping_sub(place);
                }
                field.copy_from_slice(&value.to_le_bytes()[..width]);
            }
        }
        Ok(data)
    }

    /// The types of the relocations against a section that `relocated` leaves alone.
    pub fn unsupported(&self, index: usize) -> Vec<u32> {
        let tables = self
            .sections
            .iter()
            .filter(|s| self.kind == 1 && s.info as usize == index);
        tables
            .flat_map(|table| match table.kind {
                4 => table.data.chunks_exact(24),
                9 => table.data.chunks_exact(16),
                _ => [].chunks_exact(1),
            })
            .map(|row| word(row, 8))
            .filter(|kind| *kind != 0 && data_relocation(self.machine, *kind).is_none())
            .collect()
    }

    /// The debugging sections, ready for a line or name lookup by `spread` address.
    pub fn debugging(&self) -> Debugging<'a> {
        Debugging(
            self.sections
                .iter()
                .enumerate()
                .map(|(i, s)| (i, s, bu_dwarfdump::plain(s.name)))
                .filter(|(_, s, name)| name.starts_with(b".debug_") && s.kind != 8)
                .filter_map(|(i, _, name)| {
                    Some((name, self.relocated(i, |n| self.spread(n)).ok()?))
                })
                .collect(),
        )
    }
}

/// A section's name when it is not compressed, and its contents.
type Expanded<'a> = (Cow<'a, [u8]>, Cow<'a, [u8]>);
pub struct Debugging<'a>(Vec<Expanded<'a>>);
impl Debugging<'_> {
    pub fn get(&self, name: &[u8]) -> &[u8] {
        self.0
            .iter()
            .find(|(n, _)| **n == *name)
            .map_or(&[], |(_, data)| data)
    }
}

#[test]
fn refuse_a_section_that_expands_past_its_header() {
    let mut data = Vec::new();
    data.extend([1u32, 0].iter().flat_map(|n| n.to_le_bytes()));
    data.extend([4u64, 1].iter().flat_map(|n| n.to_le_bytes()));
    let header = data.len();
    bu_flate::encode(
        &mut &b"12345"[..],
        &mut data,
        bu_flate::Format::Zlib,
        6,
        None,
        0,
    )
    .unwrap();
    assert!(decompress(&data).is_err());
    data[8] = 5;
    assert_eq!(decompress(&data).unwrap(), b"12345");
    data.truncate(header - 1);
    assert!(decompress(&data).is_err());
}
