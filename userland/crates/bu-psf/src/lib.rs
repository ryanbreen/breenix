//! PC Screen Fonts and their Unicode tables, shared by setfont, loadunimap,
//! and the psf commands. The container's two forms are described in "PC Screen
//! Font" (https://en.wikipedia.org/wiki/PC_Screen_Font, File format), and the
//! text form of the table in psfaddtable(1), TABLE FILE FORMAT. What kbd's
//! commands do where those are silent is recorded in the psf commands' suites.
#![forbid(unsafe_code)]
use std::fmt;

pub mod text;
pub mod tool;

const PSF1: [u8; 2] = [0x36, 0x04];
const PSF2: [u8; 4] = [0x72, 0xb5, 0x4a, 0x86];
const PSF1_HEADER: usize = 4;
const PSF2_HEADER: usize = 32;
// The first form's mode byte: 512 glyphs, a table, and a table with sequences.
const MODE_512: u8 = 1;
const MODE_TABLE: u8 = 2;
const MODE_SEQUENCES: u8 = 4;
const MODE_MAX: u8 = 5;
/// The second form's flag for a table.
const FLAG_TABLE: u32 = 1;

/// Which form of the container holds the font.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Form {
    One,
    Two,
}

/// What one glyph stands for: a character, or a sequence of them. The values
/// are numbers and not chars because a table may name a surrogate.
pub type Entry = Vec<u32>;
/// The entries of each glyph, in order.
pub type Table = Vec<Vec<Entry>>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Font {
    pub form: Form,
    pub width: u32,
    pub height: u32,
    /// The bytes of one glyph.
    pub size: usize,
    /// The glyphs, `size` bytes each.
    pub glyphs: Vec<u8>,
    pub count: usize,
    pub table: Option<Table>,
}

/// Why bytes are not a font this crate reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    /// Neither form's magic number, or a header cut short.
    Magic,
    /// A mode byte the first form does not define.
    Mode(u8),
    /// The file's length does not fit its header.
    Length(usize),
    /// The Unicode table ends early.
    Short,
    /// The Unicode table is not UTF-8.
    Encoding,
    /// Bytes follow the Unicode table.
    Trailing,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Magic => f.write_str("Bad magic number"),
            Fault::Mode(mode) => write!(f, "Unsupported psf file mode ({mode})"),
            Fault::Length(n) => write!(f, "Input file: bad input length ({n})"),
            Fault::Short => f.write_str("short unicode table"),
            Fault::Encoding => f.write_str("bad utf8"),
            Fault::Trailing => f.write_str("Input file: trailing garbage"),
        }
    }
}

/// Read a font. Nothing may follow its glyphs, or its table if it has one.
pub fn decode(data: &[u8]) -> Result<Font, Fault> {
    if data.starts_with(&PSF1) && data.len() >= PSF1_HEADER {
        let mode = data[2];
        if mode > MODE_MAX {
            return Err(Fault::Mode(mode));
        }
        let height = usize::from(data[3]);
        let count = if mode & MODE_512 == 0 { 256 } else { 512 };
        let (glyphs, rest) = glyphs(data, PSF1_HEADER, count, height)?;
        let table = if mode & (MODE_TABLE | MODE_SEQUENCES) != 0 {
            Some(wide(rest, count)?)
        } else {
            None
        };
        return Ok(Font {
            form: Form::One,
            width: 8,
            height: height as u32,
            size: height,
            glyphs,
            count,
            table,
        });
    }
    if data.starts_with(&PSF2) && data.len() >= PSF2_HEADER {
        let field = |i: usize| u32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap());
        let (header, flags, count, size) = (field(2), field(3), field(4), field(5));
        let (count, size) = (count as usize, size as usize);
        let (glyphs, rest) = glyphs(data, header as usize, count, size)?;
        let table = if flags & FLAG_TABLE != 0 {
            Some(utf8(rest, count)?)
        } else {
            None
        };
        return Ok(Font {
            form: Form::Two,
            width: field(7),
            height: field(6),
            size,
            glyphs,
            count,
            table,
        });
    }
    Err(Fault::Magic)
}

fn glyphs(
    data: &[u8],
    header: usize,
    count: usize,
    size: usize,
) -> Result<(Vec<u8>, &[u8]), Fault> {
    let has_table = if data.starts_with(&PSF1) {
        data[2] & (MODE_TABLE | MODE_SEQUENCES) != 0
    } else {
        data[12] & FLAG_TABLE as u8 != 0
    };
    let bad = Fault::Length(data.len());
    let end = count
        .checked_mul(size)
        .and_then(|n| n.checked_add(header))
        .ok_or(bad)?;
    if count == 0 || size == 0 || end > data.len() || (!has_table && end != data.len()) {
        return Err(bad);
    }
    Ok((data[header..end].to_vec(), &data[end..]))
}

/// The first form's table: 16-bit values, 0xfffe before a sequence, and
/// 0xffff after each glyph.
fn wide(data: &[u8], count: usize) -> Result<Table, Fault> {
    let mut words = data
        .chunks_exact(2)
        .map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])));
    let mut used = 0;
    let mut table = Vec::with_capacity(count);
    for _ in 0..count {
        let mut entries = Entries::default();
        loop {
            used += 1;
            match words.next().ok_or(Fault::Short)? {
                0xffff => break,
                0xfffe => entries.sequence(),
                value => entries.push(value),
            }
        }
        table.push(entries.done());
    }
    if data.len() != 2 * used {
        return Err(Fault::Trailing);
    }
    Ok(table)
}

/// The second form's table: UTF-8, 0xfe before a sequence, and 0xff after
/// each glyph.
fn utf8(data: &[u8], count: usize) -> Result<Table, Fault> {
    let mut at = 0;
    let mut table = Vec::with_capacity(count.min(data.len()));
    for _ in 0..count {
        let mut entries = Entries::default();
        loop {
            match *data.get(at).ok_or(Fault::Short)? {
                0xff => break,
                0xfe => {
                    entries.sequence();
                    at += 1;
                }
                _ => {
                    let (value, length) = character(&data[at..])?;
                    entries.push(value);
                    at += length;
                }
            }
        }
        at += 1;
        table.push(entries.done());
    }
    if at != data.len() {
        return Err(Fault::Trailing);
    }
    Ok(table)
}

/// Collects one glyph's entries: characters until the first separator, then
/// one sequence after each.
#[derive(Default)]
struct Entries {
    list: Vec<Entry>,
    in_sequence: bool,
}

impl Entries {
    fn sequence(&mut self) {
        self.in_sequence = true;
        self.list.push(Entry::new());
    }
    fn push(&mut self, value: u32) {
        match self.list.last_mut() {
            Some(last) if self.in_sequence => last.push(value),
            _ => self.list.push(vec![value]),
        }
    }
    fn done(mut self) -> Vec<Entry> {
        self.list.retain(|entry| !entry.is_empty());
        self.list
    }
}

/// One UTF-8 character and its length. Surrogates are let through: a table
/// written from U+d800 holds one.
fn character(data: &[u8]) -> Result<(u32, usize), Fault> {
    let (length, first) = match data[0] {
        b @ 0..=0x7f => return Ok((b.into(), 1)),
        b @ 0xc2..=0xdf => (2, b & 0x1f),
        b @ 0xe0..=0xef => (3, b & 0x0f),
        b @ 0xf0..=0xf4 => (4, b & 0x07),
        _ => return Err(Fault::Encoding),
    };
    let mut value = u32::from(first);
    for i in 1..length {
        match data.get(i) {
            Some(b @ 0x80..=0xbf) => value = value << 6 | u32::from(b & 0x3f),
            Some(_) => return Err(Fault::Encoding),
            None => return Err(Fault::Short),
        }
    }
    let shortest = [0, 0, 0x80, 0x800, 0x1_0000][length];
    if value < shortest || value > 0x10_ffff {
        return Err(Fault::Encoding);
    }
    Ok((value, length))
}

fn put_character(out: &mut Vec<u8>, value: u32) {
    if let Some(c) = char::from_u32(value) {
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    } else {
        // A surrogate, in the three bytes its number takes.
        out.extend([
            0xe0 | (value >> 12) as u8,
            0x80 | (value >> 6 & 0x3f) as u8,
            0x80 | (value & 0x3f) as u8,
        ]);
    }
}

/// Write a font in its own form, with its table if it has one.
pub fn encode(font: &Font) -> Vec<u8> {
    let mut out = Vec::new();
    match font.form {
        Form::One => {
            let mut mode = if font.count == 512 { MODE_512 } else { 0 };
            if let Some(table) = &font.table {
                let sequences = table.iter().flatten().any(|entry| entry.len() > 1);
                mode |= if sequences {
                    MODE_SEQUENCES
                } else {
                    MODE_TABLE
                };
            }
            out.extend(PSF1);
            out.extend([mode, font.height as u8]);
        }
        Form::Two => {
            out.extend(PSF2);
            let flags = if font.table.is_some() { FLAG_TABLE } else { 0 };
            for field in [
                0,
                PSF2_HEADER as u32,
                flags,
                font.count as u32,
                font.size as u32,
                font.height,
                font.width,
            ] {
                out.extend(field.to_le_bytes());
            }
        }
    }
    out.extend(&font.glyphs);
    for entries in font.table.iter().flatten() {
        let wide = font.form == Form::One;
        let marker = |out: &mut Vec<u8>, value: u8| {
            if wide {
                out.extend([value, 0xff]);
            } else {
                out.push(value);
            }
        };
        // Characters come before sequences: nothing ends a sequence but the
        // next one or the end of the glyph, so a character written after one
        // would join it.
        let (single, sequences): (Vec<_>, Vec<_>) = entries.iter().partition(|e| e.len() == 1);
        for entry in single.into_iter().chain(sequences) {
            if entry.len() > 1 {
                marker(&mut out, 0xfe);
            }
            for &value in entry {
                if wide {
                    out.extend((value as u16).to_le_bytes());
                } else {
                    put_character(&mut out, value);
                }
            }
        }
        marker(&mut out, 0xff);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(form: Form, count: usize, table: Option<Table>) -> Font {
        Font {
            form,
            width: 8,
            height: 2,
            size: 2,
            glyphs: (0..2 * count).map(|i| i as u8).collect(),
            count,
            table,
        }
    }

    #[test]
    fn both_forms_survive_a_round_trip() {
        let mut table = vec![Vec::new(); 256];
        table[1] = vec![vec![0x41], vec![0x391]];
        table[2] = vec![vec![0x20ac], vec![0x41, 0x301], vec![0x42, 0x300]];
        table[3] = vec![vec![0xd800]];
        for form in [Form::One, Form::Two] {
            for table in [None, Some(table.clone())] {
                let font = font(form, 256, table);
                assert_eq!(decode(&encode(&font)), Ok(font));
            }
        }
        let big = font(Form::One, 512, None);
        assert_eq!(encode(&big)[2], 1);
        assert_eq!(decode(&encode(&big)), Ok(big));
        let mut wide = font(
            Form::Two,
            3,
            Some(vec![vec![vec![0x1f600]], vec![], vec![]]),
        );
        wide.width = 12;
        assert_eq!(decode(&encode(&wide)), Ok(wide));
    }

    #[test]
    fn a_long_header_is_skipped_and_written_short() {
        let mut bytes = encode(&font(Form::Two, 1, None));
        bytes[8] = 40;
        bytes.splice(32..32, [0; 8]);
        let read = decode(&bytes).unwrap();
        assert_eq!(read, font(Form::Two, 1, None));
        assert_eq!(encode(&read).len(), 34);
    }

    #[test]
    fn damaged_fonts_are_refused() {
        for bytes in [&b""[..], b"hello\n", &PSF1, &PSF2, b"\x36\x04\x00"] {
            assert_eq!(decode(bytes), Err(Fault::Magic));
        }
        assert_eq!(decode(b"\x36\x04\x06\x01"), Err(Fault::Mode(6)));
        assert_eq!(decode(b"\x36\x04\x00\x01x"), Err(Fault::Length(5)));
        let mut bytes = encode(&font(Form::Two, 2, None));
        bytes.push(0);
        assert_eq!(decode(&bytes), Err(Fault::Length(37)));
        // A count whose product with the size overflows or outruns the file.
        bytes[16..24].fill(0xff);
        assert_eq!(decode(&bytes), Err(Fault::Length(37)));
        let mut bytes = encode(&font(Form::Two, 1, Some(vec![vec![]])));
        bytes.pop();
        assert_eq!(decode(&bytes), Err(Fault::Short));
        for bad in [&b"\xc3"[..], b"\xe2\x82", b"A"] {
            assert_eq!(decode(&[&bytes[..], bad].concat()), Err(Fault::Short));
        }
        for bad in [
            &b"\x80\xff"[..],
            b"\xc3A\xff",
            b"\xe0\x80\x80\xff",
            b"\xf4\x90\x80\x80\xff",
        ] {
            assert_eq!(decode(&[&bytes[..], bad].concat()), Err(Fault::Encoding));
        }
        for form in [Form::One, Form::Two] {
            let mut bytes = encode(&font(form, 256, Some(vec![vec![]; 256])));
            bytes.push(0);
            assert_eq!(decode(&bytes), Err(Fault::Trailing));
        }
    }

    #[test]
    fn characters_are_written_before_sequences() {
        let given = vec![vec![vec![0x41, 0x301], vec![0x42]]];
        let bytes = encode(&font(Form::Two, 1, Some(given)));
        assert_eq!(bytes[34..], *b"B\xfeA\xcc\x81\xff");
        let read = decode(&bytes).unwrap().table.unwrap();
        assert_eq!(read, [[vec![0x42], vec![0x41, 0x301]]]);
    }
}
