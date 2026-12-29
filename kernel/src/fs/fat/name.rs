//! The names of a FAT directory: the short one of every entry, in code page 437,
//! and the long one before it, in UTF-16 (Microsoft FAT Specification, sections
//! 6.1 and 7). Both are UTF-8 here.
//!
//! Case is kept, and does not tell two names apart.

use crate::fs::errno::Errno;
pub use crate::fs::vfs::mount_request::Shown;
use crate::syscall::errno::*;
use alloc::vec::Vec;

/// The most characters of UTF-16 that a name has, and in one entry.
pub const LONGEST: usize = 255;
pub const PART: usize = 13;
/// The entries of the longest name.
pub const PARTS: usize = LONGEST.div_ceil(PART);

/// The upper half of code page 437.
const HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";


type Text = Vec<u8>;

fn push(text: &mut Text, character: char) -> Result<(), Errno> {
    let mut bytes = [0; 4];
    let bytes = character.encode_utf8(&mut bytes).as_bytes();
    text.try_reserve(bytes.len()).map_err(super::disk::no_memory)?;
    text.extend_from_slice(bytes);
    Ok(())
}

/// The one upper-case form of a character, or itself.
fn upper(character: char) -> char {
    let mut forms = character.to_uppercase();
    match (forms.next(), forms.next()) {
        (Some(one), None) => one,
        _ => character,
    }
}

fn characters(name: &[u8]) -> impl Iterator<Item = char> + '_ {
    // Names here are UTF-8: `text` and `long` make no other.
    core::str::from_utf8(name).unwrap_or("").chars()
}

/// Whether two names are the same to this filesystem.
pub fn same(one: &[u8], other: &[u8]) -> bool {
    characters(one).map(upper).eq(characters(other).map(upper))
}

/// Names that are the same have the same (FNV-1a).
pub fn hash(name: &[u8]) -> u32 {
    characters(name).map(upper).fold(0x811c_9dc5, |hash, character| (hash ^ character as u32).wrapping_mul(0x0100_0193))
}

/// The short name in an entry: 11 bytes, of which byte 12 says how NT shows it.
pub fn short(entry: &[u8; 32], shown: Shown) -> Result<Text, Errno> {
    let mut text = Vec::new();
    for (part, lower) in [(0..8, 0x08), (8..11, 0x10)] {
        let bytes = &entry[part.clone()];
        let length = bytes.iter().rposition(|byte| *byte != b' ').map_or(0, |last| last + 1);
        if part.start != 0 && length != 0 {
            push(&mut text, '.')?;
        }
        for (at, byte) in bytes[..length].iter().enumerate() {
            let byte = if part.start == 0 && at == 0 && *byte == 5 { 0xe5 } else { *byte };
            let character = match byte {
                0..0x20 | b'/' => '_',
                0x20..0x80 => byte as char,
                _ => HIGH.chars().nth(byte as usize - 0x80).unwrap_or('_'),
            };
            let lower = match shown {
                Shown::AsIs => entry[12] & lower != 0,
                Shown::Lower => true,
                Shown::Upper => false,
            };
            push(&mut text, if lower { character.to_ascii_lowercase() } else { character })?;
        }
    }
    Ok(text)
}

/// The sum over a short name that every part of its long name carries (section
/// 7.2).
pub fn sum(short: &[u8]) -> u8 {
    short.iter().take(11).fold(0u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte))
}

/// The entries of a long name, as they are read one after the other.
pub struct Long {
    units: [u16; PARTS * PART],
    length: usize,
    /// The number of the entry that has to come next; 0 when all are there.
    next: u8,
    sum: u8,
    pub parts: u8,
}

/// Where an entry has its characters.
const PLACES: [usize; PART] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

impl Long {
    pub const fn new() -> Self {
        Self { units: [0; PARTS * PART], length: 0, next: 0, sum: 0, parts: 0 }
    }

    /// Forget what was read: another entry came between.
    pub fn clear(&mut self) {
        self.parts = 0;
    }

    pub fn add(&mut self, entry: &[u8; 32]) {
        let number = entry[0] & 0x3f;
        if entry[0] & 0x40 != 0 {
            (self.parts, self.next, self.sum) = (0, number, entry[13]);
            if number == 0 || number as usize > PARTS {
                return;
            }
            self.parts = number;
            self.length = number as usize * PART;
        }
        if self.parts == 0 || number != self.next || entry[13] != self.sum || number == 0 {
            self.parts = 0;
            return;
        }
        self.next -= 1;
        for (unit, at) in self.units[self.next as usize * PART..].iter_mut().zip(PLACES) {
            *unit = u16::from_le_bytes([entry[at], entry[at + 1]]);
        }
    }

    /// The name, if it is whole and belongs to the short name in `entry`, and
    /// if a path can have it.
    pub fn name(&self, entry: &[u8; 32]) -> Result<Option<Text>, Errno> {
        if self.parts == 0 || self.next != 0 || self.sum != sum(entry) {
            return Ok(None);
        }
        let units = &self.units[..self.length];
        let length = units.iter().position(|unit| *unit == 0).unwrap_or(self.length);
        let mut text = Vec::new();
        for character in char::decode_utf16(units[..length].iter().copied()) {
            let character = character.unwrap_or(char::REPLACEMENT_CHARACTER);
            if character == '/' || character < ' ' {
                return Ok(None);
            }
            push(&mut text, character)?;
        }
        Ok(Some(text).filter(|text| !matches!(&text[..], b"" | b"." | b"..")))
    }
}

/// The entries for a long name of `units`, in the order they lie in.
pub fn parts(units: &[u16], sum: u8) -> impl Iterator<Item = [u8; 32]> + '_ {
    let count = units.len().div_ceil(PART);
    (0..count).rev().map(move |part| {
        let mut entry = [0; 32];
        entry[0] = part as u8 + 1 | if part + 1 == count { 0x40 } else { 0 };
        entry[11] = 0x0f;
        entry[13] = sum;
        for (index, at) in PLACES.into_iter().enumerate() {
            let place = part * PART + index;
            let unit = match units.get(place) {
                Some(unit) => *unit,
                None if place == units.len() => 0,
                None => 0xffff,
            };
            entry[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        entry
    })
}

/// A name for a new entry: without the periods at its end, as everywhere else
/// on this filesystem (section 7.3: "Trailing periods are ignored").
pub fn wanted(name: &[u8]) -> Result<&[u8], Errno> {
    let length = name.iter().rposition(|byte| *byte != b'.').map_or(0, |last| last + 1);
    if length == 0 {
        return Err(Errno(ENOENT));
    }
    Ok(&name[..length])
}

/// A new long name in UTF-16.
pub fn units(name: &[u8]) -> Result<Vec<u16>, Errno> {
    let text = core::str::from_utf8(name).map_err(|_| Errno(EINVAL))?;
    if text.ends_with(' ') || text.chars().any(|one| one < ' ' || "\"*/:<>?\\|".contains(one)) {
        return Err(Errno(EINVAL));
    }
    let length = text.encode_utf16().count();
    if length > LONGEST {
        return Err(Errno(ENAMETOOLONG));
    }
    let mut units = Vec::new();
    units.try_reserve_exact(length).map_err(super::disk::no_memory)?;
    units.extend(text.encode_utf16());
    Ok(units)
}

/// The short name that goes with a new name, and whether that needs a long one.
/// `taken` tells whether the directory has a short name.
pub fn shorten(name: &[u8], mut taken: impl FnMut(&[u8; 11]) -> bool) -> Result<([u8; 11], bool), Errno> {
    let mut lossy = false;
    // A character of a short name, or None for one that it leaves out.
    let mut byte = |character: char| match upper(character) {
        ' ' | '.' => {
            lossy = true;
            None
        }
        one @ ('A'..='Z' | '0'..='9' | '!' | '#'..=')' | '-' | '@' | '^'..='`' | '{' | '}' | '~') => Some(one as u8),
        one if !one.is_ascii() && HIGH.contains(one) => {
            HIGH.chars().position(|other| other == one).map(|at| at as u8 + 0x80)
        }
        _ => {
            lossy = true;
            Some(b'_')
        }
    };
    let text = core::str::from_utf8(name).map_err(|_| Errno(EINVAL))?;
    let stem = text.trim_start_matches(['.', ' ']);
    let (main, extension) = stem.rsplit_once('.').unwrap_or((stem, ""));
    let mut short = [b' '; 11];
    let mut fits = stem.len() == text.len();
    let mut length = 0;
    for one in main.chars().filter_map(&mut byte) {
        if length == 8 {
            fits = false;
            break;
        }
        short[length] = one;
        length += 1;
    }
    let mut end = 8;
    for one in extension.chars().filter_map(&mut byte) {
        if end == 11 {
            fits = false;
            break;
        }
        short[end] = one;
        end += 1;
    }
    if length == 0 {
        (short[0], length, fits) = (b'_', 1, false);
    }
    // 0xE5 marks an entry that is free.
    if short[0] == 0xe5 {
        short[0] = 5;
    }
    let plain = fits && !lossy;
    // A character outside of ASCII means another one in another code page.
    let same = plain && name.is_ascii() && {
        let mut entry = [0; 32];
        entry[..11].copy_from_slice(&short);
        self::short(&entry, Shown::Upper)? == name
    };
    if plain && !taken(&short) {
        return Ok((short, !same));
    }
    // "The selection algorithm is optimized for speed": after the first few
    // numbers, four digits come from the long name.
    let base = short;
    let mark = hash(name);
    for number in 1..=99_999u32 {
        let mut digits = [0; 12];
        let mut used = 0;
        let mut add = |byte| {
            digits[used] = byte;
            used += 1;
        };
        let mut tail = number;
        if number > 4 {
            let mixed = mark ^ mark >> 16;
            for shift in [12, 8, 4, 0] {
                add(b"0123456789ABCDEF"[(mixed.wrapping_add(number / 10) >> shift & 15) as usize]);
            }
            tail = number % 10;
        }
        add(b'~');
        add(b'0' + tail as u8);
        let keep = length.min(8 - used);
        short = base;
        short[..8].fill(b' ');
        short[..keep].copy_from_slice(&base[..keep]);
        short[keep..keep + used].copy_from_slice(&digits[..used]);
        if !taken(&short) {
            return Ok((short, true));
        }
    }
    Err(Errno(EEXIST))
}
