//! Header, blocks, and checksums. Rules C1 to C9 of docs/lzop-format.md.
//! Integers are big-endian.
use crate::{stream, Error, Work};
use bu_crc::{adler32, crc32};
use std::io::{self, Read, Write};

pub const MAGIC: [u8; 9] = *b"\x89LZO\0\r\n\x1a\n";
/// The most plain bytes in one block.
pub const BLOCK: usize = 256 * 1024;

// Header flags (C3).
pub const ADLER_PLAIN: u32 = 1;
pub const ADLER_PACKED: u32 = 1 << 1;
pub const FROM_STDIN: u32 = 1 << 2;
pub const TO_STDOUT: u32 = 1 << 3;
const EXTRA: u32 = 1 << 6;
pub const CRC_PLAIN: u32 = 1 << 8;
pub const CRC_PACKED: u32 = 1 << 9;
pub const MULTIPART: u32 = 1 << 10;
const FILTER: u32 = 1 << 11;
pub const HEADER_CRC: u32 = 1 << 12;
pub const PATH: u32 = 1 << 13;
/// The operating system in the top byte, as lzop writes it on Linux.
pub const UNIX: u32 = 3 << 24;
const UNKNOWN: u32 = 0x000f_c000;

const WRITER: u16 = 0x1040;
const LIBRARY: u16 = 0x20a0;
/// The first writer version with the longer header.
const LONG_HEADER: u16 = 0x0940;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub method: u8,
    pub level: u8,
    pub flags: u32,
    /// Distance of the byte differences, or 0 (C8).
    pub filter: u32,
    pub mode: u32,
    pub mtime: u64,
    /// At most 255 bytes.
    pub name: Vec<u8>,
}

/// Collects the header bytes that the header checksum covers.
struct Fields<'a, R> {
    input: &'a mut R,
    seen: Vec<u8>,
}

impl<R: Read> Fields<'_, R> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut bytes = [0; N];
        self.input.read_exact(&mut bytes)?;
        self.seen.extend_from_slice(&bytes);
        Ok(bytes)
    }
    fn half(&mut self) -> Result<u16, Error> {
        self.take().map(u16::from_be_bytes)
    }
    fn word(&mut self) -> Result<u32, Error> {
        self.take().map(u32::from_be_bytes)
    }
}

fn word(input: &mut impl Read) -> Result<u32, Error> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_be_bytes(bytes))
}

/// The header checksum, continued from `previous` (C4).
fn sum(flags: u32, previous: Option<u32>, bytes: &[u8]) -> u32 {
    if flags & HEADER_CRC != 0 {
        crc32(previous.unwrap_or(0), bytes)
    } else {
        adler32(previous.unwrap_or(1), bytes)
    }
}

impl Header {
    /// Read the fields that follow the magic bytes.
    fn read(input: &mut impl Read) -> Result<Self, Error> {
        let mut fields = Fields {
            input,
            seen: Vec::new(),
        };
        let writer = fields.half()?;
        fields.half()?;
        if writer < 0x0900 {
            return Err(Error::Header("header corrupted"));
        }
        let long = writer >= LONG_HEADER;
        if long {
            match fields.half()? {
                0..=0x08ff => return Err(Error::Header("header corrupted")),
                0x0900..=WRITER => {}
                _ => return Err(Error::Header("you need a newer version of lzop")),
            }
        }
        let [method] = fields.take()?;
        if !(1..=3).contains(&method) {
            return Err(Error::Header("unknown compression method"));
        }
        let [level] = if long { fields.take()? } else { [0] };
        if level > 9 {
            return Err(Error::Header("unknown compression level"));
        }
        let flags = fields.word()?;
        if flags & UNKNOWN != 0 {
            return Err(Error::Header("unknown header flags"));
        }
        // lzop aborts on a sum of packed bytes without one of plain bytes.
        for (packed, plain) in [(ADLER_PACKED, ADLER_PLAIN), (CRC_PACKED, CRC_PLAIN)] {
            if flags & (packed | plain) == packed {
                return Err(Error::Header("header corrupted"));
            }
        }
        let filter = if flags & FILTER != 0 {
            fields.word()?
        } else {
            0
        };
        if filter > 16 {
            return Err(Error::Header("Invalid filter"));
        }
        let mode = fields.word()?;
        let low = fields.word()?;
        let high = if long { fields.word()? } else { 0 };
        let [len] = fields.take()?;
        let mut name = vec![0; len.into()];
        fields.input.read_exact(&mut name)?;
        fields.seen.extend_from_slice(&name);
        let actual = sum(flags, None, &fields.seen);
        if word(input)? != actual {
            return Err(Error::Header("header corrupted (checksum error)"));
        }
        if flags & EXTRA != 0 {
            skip_extra(input, flags)?;
        }
        Ok(Self {
            method,
            level,
            flags,
            filter,
            mode,
            mtime: u64::from(high) << 32 | u64::from(low),
            name,
        })
    }

    /// The flags that the encoder writes. The reference refuses a stored block
    /// with both a filter and sums of packed bytes, so a filter turns those
    /// sums off (C8).
    fn written_flags(&self) -> u32 {
        if self.filter == 0 {
            self.flags
        } else {
            (self.flags | FILTER) & !(ADLER_PACKED | CRC_PACKED)
        }
    }

    /// Write the magic bytes and the header.
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        let name_size = u8::try_from(self.name.len()).map_err(io::Error::other)?;
        let filtered = self.filter != 0;
        let flags = self.written_flags();
        // The version that a reader needs (C2).
        let needed: u16 = if flags & (HEADER_CRC | PATH) != 0 {
            0x1001
        } else if filtered {
            0x0950
        } else {
            LONG_HEADER
        };
        let mut bytes = Vec::with_capacity(32 + self.name.len());
        for half in [WRITER, LIBRARY, needed] {
            bytes.extend(half.to_be_bytes());
        }
        bytes.extend([self.method, self.level]);
        bytes.extend(flags.to_be_bytes());
        if filtered {
            bytes.extend(self.filter.to_be_bytes());
        }
        bytes.extend(self.mode.to_be_bytes());
        bytes.extend((self.mtime as u32).to_be_bytes());
        bytes.extend(((self.mtime >> 32) as u32).to_be_bytes());
        bytes.push(name_size);
        bytes.extend_from_slice(&self.name);
        bytes.extend(sum(flags, None, &bytes).to_be_bytes());
        out.write_all(&MAGIC)?;
        out.write_all(&bytes)
    }
}

/// The optional field after the header, checked in small pieces (C5).
fn skip_extra(input: &mut impl Read, flags: u32) -> Result<(), Error> {
    let len = word(input)?;
    let mut actual = sum(flags, None, &len.to_be_bytes());
    let mut left = len as usize;
    let mut buf = [0; 4096];
    while left > 0 {
        let part = &mut buf[..left.min(4096)];
        input.read_exact(part)?;
        actual = sum(flags, Some(actual), part);
        left -= part.len();
    }
    if word(input)? != actual {
        return Err(Error::Header("header corrupted"));
    }
    Ok(())
}

/// Replace each byte by its difference from the one `n` before it (C8).
fn filter(bytes: &mut [u8], n: usize) {
    for at in (n..bytes.len()).rev() {
        bytes[at] = bytes[at].wrapping_sub(bytes[at - n]);
    }
}

fn unfilter(bytes: &mut [u8], n: usize) {
    for at in n..bytes.len() {
        bytes[at] = bytes[at].wrapping_add(bytes[at - n]);
    }
}

/// What follows the end mark of a member (C9).
pub enum After {
    Member(Header),
    /// The input stops, or goes on with bytes of value 0.
    End,
    /// Other bytes. `cut` is set if the input stops inside the magic bytes of
    /// another member.
    Garbage {
        cut: bool,
    },
}

/// Whether the reader compares the sums of the blocks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sums {
    Check,
    Skip,
}

pub struct Sizes {
    pub plain: u32,
    pub packed: u32,
}

/// In file order (C6): Adler-32 and CRC-32 of the plain bytes, then of the
/// packed bytes.
type BlockSums = [Option<u32>; 4];

/// Reads members block by block. It holds one packed and one plain block.
pub struct Reader<R> {
    input: R,
    flags: u32,
    filter: usize,
    sums: Sums,
    packed: Vec<u8>,
    plain: Vec<u8>,
}

impl<R: Read> Reader<R> {
    pub fn new(input: R, sums: Sums) -> Self {
        Self {
            input,
            flags: 0,
            filter: 0,
            sums,
            packed: Vec::new(),
            plain: Vec::new(),
        }
    }

    /// Fill `buf` unless the input ends first.
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut used = 0;
        while used < buf.len() {
            match self.input.read(&mut buf[used..]) {
                Ok(0) => break,
                Ok(n) => used += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(used)
    }

    fn header(&mut self) -> Result<Header, Error> {
        let header = Header::read(&mut self.input)?;
        self.flags = header.flags;
        self.filter = header.filter as usize;
        Ok(header)
    }

    /// The header of the first member.
    pub fn first(&mut self) -> Result<Header, Error> {
        let mut magic = [0; MAGIC.len()];
        if self.fill(&mut magic)? < MAGIC.len() || magic != MAGIC {
            return Err(Error::Magic);
        }
        self.header()
    }

    /// Look past an end mark.
    pub fn after(&mut self) -> Result<After, Error> {
        let mut buf = [0; 4096];
        let mut n = self.fill(&mut buf[..MAGIC.len()])?;
        if buf[..n] == MAGIC {
            return self.header().map(After::Member);
        }
        let cut = n > 0 && MAGIC.starts_with(&buf[..n]);
        while n > 0 {
            if buf[..n].iter().any(|b| *b != 0) {
                return Ok(After::Garbage { cut });
            }
            n = self.fill(&mut buf)?;
        }
        Ok(After::End)
    }

    /// Sizes and sums of the next block, up to the end mark.
    fn start(&mut self) -> Result<Option<(Sizes, BlockSums)>, Error> {
        let plain = word(&mut self.input)?;
        if plain == 0 {
            return Ok(None);
        }
        let packed = word(&mut self.input)?;
        if packed == 0 || packed > plain {
            return Err(Error::Block);
        }
        if plain as usize > BLOCK {
            return Err(Error::Large);
        }
        let mut sums = [None; 4];
        let kinds = [ADLER_PLAIN, CRC_PLAIN, ADLER_PACKED, CRC_PACKED];
        // A stored block has no sums of packed bytes (C7).
        let kept = if packed == plain { 2 } else { 4 };
        for (slot, kind) in sums.iter_mut().zip(kinds).take(kept) {
            if self.flags & kind != 0 {
                *slot = Some(word(&mut self.input)?);
            }
        }
        Ok(Some((Sizes { plain, packed }, sums)))
    }

    /// Pass over one block without decoding it, up to the end mark.
    pub fn skip(&mut self) -> Result<Option<Sizes>, Error> {
        let Some((sizes, _)) = self.start()? else {
            return Ok(None);
        };
        self.packed.resize(sizes.packed as usize, 0);
        self.input.read_exact(&mut self.packed)?;
        Ok(Some(sizes))
    }

    /// Plain bytes of the next block, checked, up to the end mark.
    pub fn block(&mut self, work: &mut Work) -> Result<Option<&[u8]>, Error> {
        let Some((sizes, sums)) = self.start()? else {
            return Ok(None);
        };
        let check = self.sums == Sums::Check;
        let wrong = |sum: Option<u32>, actual: fn(&[u8]) -> u32, bytes: &[u8]| {
            check && sum.is_some_and(|sum| sum != actual(bytes))
        };
        let (adler, crc) = (|b: &[u8]| adler32(1, b), |b: &[u8]| crc32(0, b));
        self.packed.resize(sizes.packed as usize, 0);
        self.input.read_exact(&mut self.packed)?;
        if sizes.packed == sizes.plain {
            work.charge()?;
            std::mem::swap(&mut self.packed, &mut self.plain);
        } else {
            if wrong(sums[2], adler, &self.packed) || wrong(sums[3], crc, &self.packed) {
                return Err(Error::PackedSum);
            }
            self.plain.resize(sizes.plain as usize, 0);
            stream::decompress(&self.packed, &mut self.plain, work)?;
        }
        if self.filter != 0 {
            unfilter(&mut self.plain, self.filter);
        }
        if wrong(sums[0], adler, &self.plain) || wrong(sums[1], crc, &self.plain) {
            return Err(Error::PlainSum);
        }
        Ok(Some(&self.plain))
    }
}

/// Write one whole member. It holds one block of input and its stream.
pub fn encode(mut input: impl Read, out: &mut impl Write, header: &Header) -> io::Result<()> {
    header.write(out)?;
    let flags = header.written_flags();
    let mut plain = Vec::with_capacity(BLOCK);
    loop {
        plain.clear();
        input.by_ref().take(BLOCK as u64).read_to_end(&mut plain)?;
        out.write_all(&(plain.len() as u32).to_be_bytes())?;
        if plain.is_empty() {
            return Ok(());
        }
        let mut sums = Vec::with_capacity(16);
        let mut add = |kind, sum: &dyn Fn() -> u32| {
            if flags & kind != 0 {
                sums.extend(sum().to_be_bytes());
            }
        };
        add(ADLER_PLAIN, &|| adler32(1, &plain));
        add(CRC_PLAIN, &|| crc32(0, &plain));
        if header.filter != 0 {
            filter(&mut plain, header.filter as usize);
        }
        let packed = stream::compress(&plain, header.level);
        if let Some(packed) = &packed {
            add(ADLER_PACKED, &|| adler32(1, packed));
            add(CRC_PACKED, &|| crc32(0, packed));
        }
        let data = packed.as_deref().unwrap_or(&plain);
        out.write_all(&(data.len() as u32).to_be_bytes())?;
        out.write_all(&sums)?;
        out.write_all(data)?;
    }
}
