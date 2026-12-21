//! Stateless scalar codecs. A caller handling a BOM chooses the byte order
//! before decoding. Unassigned bytes never become replacement characters.
use super::tables::TABLES;

#[derive(Clone, Copy, Debug)]
pub enum Charset {
    Ascii,
    Single(&'static str, &'static [u16; 128]),
    Utf8,
    Utf16(bool),
    Utf32(bool),
}
#[derive(Debug, PartialEq)]
pub enum Error {
    Invalid,
    Short,
}

pub fn names() -> impl Iterator<Item = &'static str> {
    [
        "ASCII", "UTF-8", "UTF-16", "UTF-16BE", "UTF-16LE", "UTF-32", "UTF-32BE", "UTF-32LE",
    ]
    .into_iter()
    .chain(TABLES.iter().map(|t| t.0))
}

fn normalized(s: &str) -> impl Iterator<Item = u8> + '_ {
    s.bytes()
        .filter(|b| !matches!(b, b'-' | b'_' | b' ' | b'.'))
        .map(|b| b.to_ascii_uppercase())
}

impl Charset {
    pub fn parse(name: &str) -> Option<Self> {
        let eq = |n: &str| normalized(name).eq(normalized(n));
        if eq("ASCII") || eq("US-ASCII") || eq("ANSI_X3.4-1968") || eq("646") {
            return Some(Self::Ascii);
        }
        if eq("UTF8") {
            return Some(Self::Utf8);
        }
        if eq("UTF16") || eq("UTF16LE") {
            return Some(Self::Utf16(false));
        }
        if eq("UTF16BE") {
            return Some(Self::Utf16(true));
        }
        if eq("UTF32") || eq("UTF32LE") || eq("UCS4LE") {
            return Some(Self::Utf32(false));
        }
        if eq("UTF32BE") || eq("UCS4BE") || eq("UCS4") {
            return Some(Self::Utf32(true));
        }
        let canonical = if eq("LATIN1") || eq("L1") || eq("ISO-IR-100") {
            "ISO-8859-1"
        } else if eq("LATIN2") || eq("L2") {
            "ISO-8859-2"
        } else if eq("LATIN9") || eq("L9") {
            "ISO-8859-15"
        } else {
            name
        };
        TABLES
            .iter()
            .find(|(n, _)| {
                normalized(n).eq(normalized(canonical))
                    || n.strip_prefix("CP").is_some_and(|id| {
                        normalized(name).eq(b"WINDOWS".iter().copied().chain(id.bytes()))
                            || id == name
                    })
            })
            .map(|&(n, t)| Self::Single(n, t))
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ascii => "ANSI_X3.4-1968",
            Self::Utf8 => "UTF-8",
            Self::Utf16(false) => "UTF-16LE",
            Self::Utf16(true) => "UTF-16BE",
            Self::Utf32(false) => "UTF-32LE",
            Self::Utf32(true) => "UTF-32BE",
            Self::Single(n, _) => n,
        }
    }

    pub fn unit_size(self) -> usize {
        match self {
            Self::Utf16(_) => 2,
            Self::Utf32(_) => 4,
            _ => 1,
        }
    }

    pub fn decode(self, input: &[u8]) -> Result<(char, usize), Error> {
        let first = *input.first().ok_or(Error::Short)?;
        match self {
            Self::Utf8 | Self::Ascii | Self::Single(..) if first < 128 => {
                Ok((char::from(first), 1))
            }
            Self::Ascii => Err(Error::Invalid),
            Self::Single(_, map) => match map[usize::from(first) - 128] {
                0xffff => Err(Error::Invalid),
                n => char::from_u32(n.into())
                    .map(|c| (c, 1))
                    .ok_or(Error::Invalid),
            },
            Self::Utf8 => {
                let width = match first {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => return Err(Error::Invalid),
                };
                core::str::from_utf8(&input[..input.len().min(width)])
                    .map_err(|e| {
                        if e.error_len().is_none() {
                            Error::Short
                        } else {
                            Error::Invalid
                        }
                    })?
                    .chars()
                    .next()
                    .map(|c| (c, width))
                    .ok_or(Error::Short)
            }
            Self::Utf16(big) => {
                let word = |bytes: &[u8]| {
                    let pair = bytes.first_chunk::<2>().ok_or(Error::Short)?;
                    Ok(if big {
                        u16::from_be_bytes(*pair)
                    } else {
                        u16::from_le_bytes(*pair)
                    })
                };
                let high = word(input)?;
                if (0xd800..=0xdbff).contains(&high) {
                    let low = word(&input[2..])?;
                    char::decode_utf16([high, low])
                        .next()
                        .unwrap()
                        .map(|c| (c, 4))
                        .map_err(|_| Error::Invalid)
                } else {
                    char::from_u32(high.into())
                        .map(|c| (c, 2))
                        .ok_or(Error::Invalid)
                }
            }
            Self::Utf32(big) => {
                let w = *input.first_chunk::<4>().ok_or(Error::Short)?;
                char::from_u32(if big {
                    u32::from_be_bytes(w)
                } else {
                    u32::from_le_bytes(w)
                })
                .map(|c| (c, 4))
                .ok_or(Error::Invalid)
            }
        }
    }

    pub fn encode(self, c: char, buf: &mut [u8; 4]) -> Option<&[u8]> {
        match self {
            Self::Utf8 => Some(c.encode_utf8(buf).as_bytes()),
            Self::Ascii | Self::Single(..) if c.is_ascii() => {
                buf[0] = c as u8;
                Some(&buf[..1])
            }
            Self::Ascii => None,
            Self::Single(_, map) => {
                let cp = u16::try_from(c as u32).ok()?;
                if cp == 0xffff {
                    return None;
                }
                buf[0] = 128 + map.iter().position(|&n| n == cp)? as u8;
                Some(&buf[..1])
            }
            Self::Utf16(big) => {
                let mut tmp = [0; 2];
                let units = c.encode_utf16(&mut tmp);
                for (&n, dest) in units.iter().zip(buf.chunks_exact_mut(2)) {
                    dest.copy_from_slice(&if big {
                        n.to_be_bytes()
                    } else {
                        n.to_le_bytes()
                    });
                }
                Some(&buf[..units.len() * 2])
            }
            Self::Utf32(big) => {
                *buf = if big {
                    (c as u32).to_be_bytes()
                } else {
                    (c as u32).to_le_bytes()
                };
                Some(buf)
            }
        }
    }
}
