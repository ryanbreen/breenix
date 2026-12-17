//! Formats from setfont(8), psfaddtable(1), and "PC Screen Font"
//! (https://en.wikipedia.org/wiki/PC_Screen_Font, File format).
//! Slot counts, row limits, and single u16 keys follow console contract §1.5.
use bu_vt::font::Font;

const PSF1: &[u8] = &[0x36, 4];
const PSF2: &[u8] = &[0x72, 0xb5, 0x4a, 0x86];
// Noto has no exportable bitmap. Our reset record carries little-endian
// (Unicode, slot) pairs so a backup from the boot console is reloadable.
const BUILTIN: &[u8] = b"Breenix-Noto-1\n";
const INVALID: &str = "invalid or unsupported font";
const BAD_MAP: &str = "invalid Unicode map";
type Result<T> = std::result::Result<T, &'static str>;

fn validate(mut map: Vec<[u16; 2]>, slots: usize) -> Result<Vec<[u16; 2]>> {
    map.sort_unstable();
    if map.len() > u16::MAX as usize
        || map.iter().any(|p| p[1] as usize >= slots)
        || map.windows(2).any(|p| p[0][0] == p[1][0])
    {
        return Err(BAD_MAP);
    }
    Ok(map)
}

pub fn text_map(data: &[u8], slots: usize) -> Result<Vec<[u16; 2]>> {
    fn number(s: &str) -> Result<u16> {
        let (digits, base) = if let Some(n) = s.strip_prefix("0x") {
            (n, 16)
        } else if s.starts_with('0') {
            (s, 8)
        } else {
            (s, 10)
        };
        u16::from_str_radix(digits, base).map_err(|_| BAD_MAP)
    }
    fn unicode(s: &str) -> Result<u16> {
        u16::from_str_radix(s.strip_prefix("U+").ok_or(BAD_MAP)?, 16).map_err(|_| BAD_MAP)
    }
    let mut map = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        let body = line.split(|&b| b == b'#').next().unwrap_or_default();
        let mut words = std::str::from_utf8(body)
            .map_err(|_| BAD_MAP)?
            .split_ascii_whitespace();
        let Some(first) = words.next() else { continue };
        if let Some((a, b)) = first.split_once('-') {
            let (lo, hi) = (number(a)?, number(b)?);
            if lo > hi || hi as usize >= slots {
                return Err(BAD_MAP);
            }
            let (from, to) = match words.next() {
                Some("idem") => (lo, hi),
                Some(range) => {
                    let (s, e) = range.split_once('-').ok_or(BAD_MAP)?;
                    (unicode(s)?, unicode(e)?)
                }
                None => return Err(BAD_MAP),
            };
            if to.checked_sub(from) != Some(hi - lo) || words.next().is_some() {
                return Err(BAD_MAP);
            }
            map.extend((from..=to).zip(lo..=hi).map(|(u, pos)| [u, pos]));
        } else {
            let pos = number(first)?;
            if pos as usize >= slots {
                return Err(BAD_MAP);
            }
            for word in words {
                map.push([unicode(word)?, pos]);
            }
        }
        if map.len() > u16::MAX as usize {
            return Err(BAD_MAP);
        }
    }
    validate(map, slots)
}

enum Table {
    None,
    Wide,
    Utf8,
}
fn mappings(mut data: &[u8], slots: usize, table: Table) -> Result<Vec<[u16; 2]>> {
    let mut map = Vec::new();
    for pos in 0..slots as u16 {
        match table {
            Table::None => break,
            Table::Wide => {
                let mut sequence = false;
                loop {
                    let (pair, rest) = data.split_at_checked(2).ok_or(BAD_MAP)?;
                    data = rest;
                    match u16::from_le_bytes([pair[0], pair[1]]) {
                        0xffff => break,
                        0xfffe => sequence = true,
                        u if !sequence => map.push([u, pos]),
                        _ => {}
                    }
                }
            }
            Table::Utf8 => {
                let end = data.iter().position(|&b| b == 0xff).ok_or(BAD_MAP)?;
                // The console maps individual BMP keys, so skip
                // sequence constituents when collecting aliases.
                for (i, part) in data[..end].split(|&b| b == 0xfe).enumerate() {
                    let text = std::str::from_utf8(part).map_err(|_| BAD_MAP)?;
                    if i == 0 {
                        map.extend(
                            text.chars()
                                .filter_map(|c| u16::try_from(c as u32).ok())
                                .map(|u| [u, pos]),
                        );
                    }
                }
                data = &data[end + 1..];
            }
        }
    }
    if !data.is_empty() {
        return Err(BAD_MAP);
    }
    validate(map, slots)
}

pub fn decode(data: &[u8]) -> Result<Font> {
    if let Some(pairs) = data.strip_prefix(BUILTIN) {
        if pairs.len() % 4 != 0 {
            return Err(BAD_MAP);
        }
        let map = pairs
            .chunks_exact(4)
            .map(|p| {
                [
                    u16::from_le_bytes([p[0], p[1]]),
                    u16::from_le_bytes([p[2], p[3]]),
                ]
            })
            .collect();
        return Ok(Font {
            map: validate(map, 512)?,
            ..Font::default()
        });
    }
    let (offset, slots, height, table) = if data.starts_with(PSF1) {
        if data.len() < 4 || data[2] > 5 {
            return Err(INVALID);
        }
        (
            4,
            if data[2] & 1 == 0 { 256 } else { 512 },
            data[3] as usize,
            if data[2] & 6 != 0 {
                Table::Wide
            } else {
                Table::None
            },
        )
    } else if data.starts_with(PSF2) {
        let header = data.get(..32).ok_or(INVALID)?;
        let field = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as usize;
        if field(4) != 0
            || field(8) < 32
            || field(12) > 1
            || field(20) != field(24)
            || field(28) != 8
        {
            return Err(INVALID);
        }
        (
            field(8),
            field(16),
            field(24),
            if field(12) == 1 {
                Table::Utf8
            } else {
                Table::None
            },
        )
    } else {
        (0, 256, data.len() / 256, Table::None)
    };
    if !matches!(slots, 256 | 512) || !(1..=32).contains(&height) {
        return Err(INVALID);
    }
    let (bitmap, tail) = data
        .get(offset..)
        .and_then(|d| d.split_at_checked(slots * height))
        .ok_or(INVALID)?;
    let mut rows = vec![[0; 32]; slots];
    for (slot, glyph) in rows.iter_mut().zip(bitmap.chunks_exact(height)) {
        slot[..height].copy_from_slice(glyph);
    }
    Ok(Font {
        rows,
        height: height as u16,
        map: mappings(tail, slots, table)?,
    })
}

pub fn encode(font: &Font, full: bool) -> Result<Vec<u8>> {
    let pairs = if full { font.map.as_slice() } else { &[] };
    if font.rows.is_empty() {
        let mut out = BUILTIN.to_vec();
        for pair in pairs {
            for value in pair {
                out.extend(value.to_le_bytes());
            }
        }
        return Ok(out);
    }
    let mut out = PSF2.to_vec();
    let height = u32::from(font.height);
    for word in [
        0,
        32,
        u32::from(!pairs.is_empty()),
        font.rows.len() as u32,
        height,
        height,
        8,
    ] {
        out.extend(word.to_le_bytes());
    }
    for slot in &font.rows {
        out.extend(&slot[..height as usize]);
    }
    if !pairs.is_empty() {
        let mut aliases = vec![Vec::new(); font.rows.len()];
        for &[u, pos] in pairs {
            let c = char::from_u32(u.into()).ok_or(BAD_MAP)?;
            aliases[pos as usize].extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        }
        for entry in aliases {
            out.extend(entry);
            out.push(0xff);
        }
    }
    Ok(out)
}
