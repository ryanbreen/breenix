//! The swap area header, as mkswap(8) writes it and swaplabel(8) edits it, and
//! in `system` the areas a system has.
//!
//! The first page of a swap area keeps its first 1024 bytes for boot code.
//! The header follows: the version, the number of the last usable page, the
//! count of bad pages (each a 32-bit word in the area's byte order), the UUID,
//! and a NUL-padded label of up to 16 bytes. The page's last ten bytes hold
//! the signature, `SWAPSPACE2`. The signature's place tells the page size.
#![forbid(unsafe_code)]
pub mod system;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// The signature of a version 1 area.
pub const MAGIC: &[u8; 10] = b"SWAPSPACE2";
/// The signature of the old version 0 area, which no current kernel uses.
pub const OLD_MAGIC: &[u8; 10] = b"SWAP-SPACE";
/// The page sizes whose signature place is probed, smallest first.
pub const PAGE_SIZES: [u64; 5] = [4096, 8192, 16384, 32768, 65536];
/// Where the header starts, after the boot code.
pub const HEADER: u64 = 1024;
/// The UUID's place, after the three header words.
pub const UUID_AT: u64 = HEADER + 12;
/// The label's place, after the UUID.
pub const LABEL_AT: u64 = UUID_AT + 16;
/// The label's room, with its terminating NUL.
pub const LABEL_BYTES: usize = 16;
/// The longest label mkswap and swaplabel keep.
pub const LABEL_MAX: usize = LABEL_BYTES - 1;
/// The fewest pages an area may have.
pub const MIN_PAGES: u64 = 10;

/// A header's fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub last_page: u32,
    pub uuid: [u8; 16],
    pub label: [u8; LABEL_BYTES],
    pub big_endian: bool,
}

impl Header {
    /// The bytes from the header's start to the end of a page of
    /// `page_size` bytes: the header, zero fill, and the signature.
    pub fn page(&self, page_size: u64) -> Vec<u8> {
        let mut page = vec![0; (page_size - HEADER) as usize];
        let word = |n: u32| if self.big_endian { n.to_be_bytes() } else { n.to_le_bytes() };
        page[..4].copy_from_slice(&word(1));
        page[4..8].copy_from_slice(&word(self.last_page));
        page[8..12].copy_from_slice(&word(0));
        page[12..28].copy_from_slice(&self.uuid);
        page[28..44].copy_from_slice(&self.label);
        let end = page.len();
        page[end - MAGIC.len()..].copy_from_slice(MAGIC);
        page
    }
}

/// A label's stored bytes and whether it had to be shortened.
pub fn label(text: &[u8]) -> ([u8; LABEL_BYTES], bool) {
    let mut stored = [0; LABEL_BYTES];
    let kept = text.len().min(LABEL_MAX);
    stored[..kept].copy_from_slice(&text[..kept]);
    (stored, text.len() > LABEL_MAX)
}

/// What a signature place holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// A version 1 area, in either byte order.
    Area { page_size: u64, big_endian: bool },
    /// `SWAPSPACE2` over a header with another version.
    Version { page_size: u64, version: u32 },
    /// The old `SWAP-SPACE` signature.
    Old { page_size: u64 },
}

impl Found {
    pub fn page_size(self) -> u64 {
        match self {
            Self::Area { page_size, .. } | Self::Version { page_size, .. } | Self::Old { page_size } => {
                page_size
            }
        }
    }
}

/// Read as much of `buf` as the input holds at `at`.
fn read_at(f: &mut (impl Read + Seek), at: u64, buf: &mut [u8]) -> io::Result<usize> {
    f.seek(SeekFrom::Start(at))?;
    let mut filled = 0;
    while filled < buf.len() {
        match f.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Every signature place, smallest page first, that holds a swap signature
/// for an area starting at `start`.
pub fn scan(f: &mut (impl Read + Seek), start: u64) -> io::Result<Vec<Found>> {
    let mut version = [0; 4];
    let have_version = read_at(f, start + HEADER, &mut version)? == 4;
    let mut found = Vec::new();
    for page_size in PAGE_SIZES {
        let mut magic = [0; 10];
        if read_at(f, start + page_size - 10, &mut magic)? < 10 {
            break;
        }
        if &magic == OLD_MAGIC {
            found.push(Found::Old { page_size });
        } else if &magic == MAGIC && have_version {
            found.push(if u32::from_le_bytes(version) == 1 {
                Found::Area { page_size, big_endian: false }
            } else if u32::from_be_bytes(version) == 1 {
                Found::Area { page_size, big_endian: true }
            } else {
                Found::Version { page_size, version: u32::from_le_bytes(version) }
            });
        }
    }
    Ok(found)
}

/// The signatures that suspending to disk leaves in place of the area's own
/// (swapon(8), "Suspend").
const SUSPENDED: [&[u8]; 4] = [b"S1SUSPEND", b"S2SUSPEND", b"ULSUSPEND", b"LINHIB0001"];

/// The page size of the area at the start of `f` whose signature a suspended
/// system replaced.
pub fn suspended(f: &mut (impl Read + Seek)) -> io::Result<Option<u64>> {
    for page_size in PAGE_SIZES {
        let mut magic = [0; 10];
        if read_at(f, page_size - 10, &mut magic)? < 10 {
            break;
        }
        if SUSPENDED.iter().any(|signature| magic.starts_with(signature)) {
            return Ok(Some(page_size));
        }
    }
    Ok(None)
}

/// Put the signature of a version 1 area back.
pub fn write_magic(f: &mut (impl Write + Seek), page_size: u64) -> io::Result<()> {
    f.seek(SeekFrom::Start(page_size - MAGIC.len() as u64))?;
    f.write_all(MAGIC)
}

/// The number of the area's last page, 0 for a header of another version.
pub fn read_last_page(f: &mut (impl Read + Seek), big_endian: bool) -> io::Result<u32> {
    let mut words = [0; 8];
    if read_at(f, HEADER, &mut words)? < words.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let word = |at: usize| {
        let word = [words[at], words[at + 1], words[at + 2], words[at + 3]];
        if big_endian { u32::from_be_bytes(word) } else { u32::from_le_bytes(word) }
    };
    Ok(if word(0) == 1 { word(4) } else { 0 })
}

/// The UUID and label of the area at the start of `f`.
pub fn read_names(f: &mut (impl Read + Seek)) -> io::Result<([u8; 16], Vec<u8>)> {
    let mut names = [0; 32];
    if read_at(f, UUID_AT, &mut names)? < names.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut uuid = [0; 16];
    uuid.copy_from_slice(&names[..16]);
    let label = &names[16..];
    let end = label.iter().position(|&b| b == 0).unwrap_or(label.len());
    Ok((uuid, label[..end].to_vec()))
}

/// Replace the UUID of the area at the start of `f`.
pub fn write_uuid(f: &mut (impl Write + Seek), uuid: &[u8; 16]) -> io::Result<()> {
    f.seek(SeekFrom::Start(UUID_AT))?;
    f.write_all(uuid)
}

/// Replace the label of the area at the start of `f`.
pub fn write_label(f: &mut (impl Write + Seek), label: &[u8; LABEL_BYTES]) -> io::Result<()> {
    f.seek(SeekFrom::Start(LABEL_AT))?;
    f.write_all(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn area(header: &Header, page_size: u64, pages: usize) -> Vec<u8> {
        let mut page = vec![0; HEADER as usize];
        page.extend(header.page(page_size));
        page.repeat(pages)
    }

    fn header(big_endian: bool) -> Header {
        Header { last_page: 15, uuid: [7; 16], label: label(b"data").0, big_endian }
    }

    #[test]
    fn page_layout() {
        let page = header(false).page(4096);
        assert_eq!(page.len(), 3072);
        assert_eq!(&page[..12], &[1, 0, 0, 0, 15, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&page[12..28], &[7; 16]);
        assert_eq!(&page[28..33], b"data\0");
        assert_eq!(&page[3062..], MAGIC);
        assert_eq!(&header(true).page(4096)[..8], &[0, 0, 0, 1, 0, 0, 0, 15]);
    }

    #[test]
    fn labels_keep_fifteen_bytes() {
        assert_eq!(label(b"0123456789abcdefXYZ"), (*b"0123456789abcde\0", true));
        assert_eq!(label(b"0123456789abcde"), (*b"0123456789abcde\0", false));
        assert_eq!(label(b""), ([0; 16], false));
    }

    #[test]
    fn scan_finds_each_place() {
        let image = area(&header(false), 4096, 16);
        let found = scan(&mut Cursor::new(&image), 0).unwrap();
        assert_eq!(found.len(), 5);
        assert_eq!(found[0], Found::Area { page_size: 4096, big_endian: false });
        let image = area(&header(true), 8192, 1);
        assert_eq!(
            scan(&mut Cursor::new(&image), 0).unwrap(),
            [Found::Area { page_size: 8192, big_endian: true }]
        );
        let mut old = image.clone();
        old[8182..8192].copy_from_slice(OLD_MAGIC);
        assert_eq!(scan(&mut Cursor::new(&old), 0).unwrap(), [Found::Old { page_size: 8192 }]);
        let mut two = area(&header(false), 4096, 1);
        two[1024] = 2;
        assert_eq!(
            scan(&mut Cursor::new(&two), 0).unwrap(),
            [Found::Version { page_size: 4096, version: 2 }]
        );
        assert!(scan(&mut Cursor::new(vec![b'Z'; 100]), 0).unwrap().is_empty());
    }

    #[test]
    fn names_round_trip() {
        let mut image = Cursor::new(area(&header(false), 4096, 1));
        assert_eq!(read_names(&mut image).unwrap(), ([7; 16], b"data".to_vec()));
        write_uuid(&mut image, &[9; 16]).unwrap();
        write_label(&mut image, &label(b"other").0).unwrap();
        assert_eq!(read_names(&mut image).unwrap(), ([9; 16], b"other".to_vec()));
    }
}
