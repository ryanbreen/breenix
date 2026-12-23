//! The console font in setfont(8)'s files. bu-psf reads and writes the PSF
//! container. Slot counts, row limits, and single u16 keys follow console
//! contract §1.5.
use bu_psf::{Fault, Form};
use bu_vt::font::Font;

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
        let (digits, base) = if let Some(n) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
        {
            (n, 16)
        } else if s.starts_with('0') {
            (s, 8)
        } else {
            (s, 10)
        };
        u16::from_str_radix(digits, base).map_err(|_| BAD_MAP)
    }
    fn unicode(s: &str) -> Result<u16> {
        match s.strip_prefix("U+") {
            Some(hex) => u16::from_str_radix(hex, 16).map_err(|_| BAD_MAP),
            None => number(s),
        }
    }
    let mut map = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        let body = line.split(|&b| b == b'#').next().unwrap_or_default();
        let mut words = std::str::from_utf8(body)
            .map_err(|_| BAD_MAP)?
            .split_ascii_whitespace();
        let Some(first) = words.next() else { continue };
        let pos = number(first)?;
        if pos as usize >= slots {
            return Err(BAD_MAP);
        }
        for word in words {
            // psfaddtable(1), TABLE FILE FORMAT. A composed glyph's
            // components are not individual aliases (contract §1.5).
            if word.contains(',') {
                for part in word.split(',') {
                    unicode(part)?;
                }
            } else {
                map.push([unicode(word)?, pos]);
            }
        }
        if map.len() > u16::MAX as usize {
            return Err(BAD_MAP);
        }
    }
    validate(map, slots)
}

/// The console maps individual BMP characters, so a font's sequences and
/// anything past U+ffff are left out.
fn mappings(table: &bu_psf::Table, slots: usize) -> Result<Vec<[u16; 2]>> {
    let entries = table.iter().enumerate().flat_map(|(pos, entries)| {
        let single = entries.iter().filter(|entry| entry.len() == 1);
        single.filter_map(move |entry| Some([u16::try_from(entry[0]).ok()?, pos as u16]))
    });
    validate(entries.collect(), slots)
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
    let font = match bu_psf::decode(data) {
        Ok(font) => font,
        // No header: 256 bare glyphs.
        Err(Fault::Magic) if !data.is_empty() && data.len() % 256 == 0 => bu_psf::Font {
            form: Form::One,
            width: 8,
            height: (data.len() / 256) as u32,
            size: data.len() / 256,
            glyphs: data.to_vec(),
            count: 256,
            table: None,
        },
        Err(Fault::Short | Fault::Encoding | Fault::Trailing) => return Err(BAD_MAP),
        Err(_) => return Err(INVALID),
    };
    if font.width != 8
        || font.size != font.height as usize
        || !matches!(font.count, 256 | 512)
        || !(1..=32).contains(&font.size)
    {
        return Err(INVALID);
    }
    let mut rows = vec![[0; 32]; font.count];
    for (slot, glyph) in rows.iter_mut().zip(font.glyphs.chunks_exact(font.size)) {
        slot[..font.size].copy_from_slice(glyph);
    }
    let table = font.table.unwrap_or_default();
    Ok(Font {
        rows,
        height: font.height as u16,
        map: mappings(&table, font.count)?,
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
    let mut table = (!pairs.is_empty()).then(|| vec![Vec::new(); font.rows.len()]);
    for &[u, pos] in pairs {
        char::from_u32(u.into()).ok_or(BAD_MAP)?;
        table
            .iter_mut()
            .for_each(|t| t[pos as usize].push(vec![u.into()]));
    }
    let size = usize::from(font.height);
    let glyphs = font.rows.iter().flat_map(|row| &row[..size]).copied();
    Ok(bu_psf::encode(&bu_psf::Font {
        form: Form::Two,
        width: 8,
        height: font.height.into(),
        size,
        glyphs: glyphs.collect(),
        count: font.rows.len(),
        table,
    }))
}
