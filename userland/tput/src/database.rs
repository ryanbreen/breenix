//! Read the standard sections of compiled terminfo entries (term(5)).
//! Both formats use signed 16-bit offsets; only numeric values widen.
use std::{fs, path::PathBuf};

pub struct Database {
    data: Vec<u8>,
    names: usize,
    flags: usize,
    numbers: usize,
    strings: usize,
    width: usize,
    end: usize,
}
fn word(bytes: &[u8], offset: usize) -> Option<usize> {
    let pair = bytes.get(offset..offset + 2)?;
    usize::try_from(i16::from_le_bytes([pair[0], pair[1]])).ok()
}
impl Database {
    pub fn load(term: &str) -> Option<Self> {
        let first = *term.as_bytes().first()?;
        if !term
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+._-".contains(&c))
            || !first.is_ascii_alphanumeric()
        {
            return None;
        }
        let roots = ["/etc/terminfo", "/lib/terminfo", "/usr/share/terminfo"];
        for root in std::env::var_os("TERMINFO")
            .map(PathBuf::from)
            .into_iter()
            .chain(std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".terminfo")))
            .chain(
                std::env::var_os("TERMINFO_DIRS")
                    .iter()
                    .flat_map(std::env::split_paths)
                    .filter(|d| !d.as_os_str().is_empty()),
            )
            .chain(roots.map(PathBuf::from))
        {
            for sub in [char::from(first).to_string(), format!("{first:x}")] {
                let path = root.join(sub).join(term);
                if !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 32768) {
                    continue;
                }
                if let Ok(data) = fs::read(path) {
                    return Self::parse(data);
                }
            }
        }
        None
    }
    fn parse(data: Vec<u8>) -> Option<Self> {
        let width = match word(&data, 0)? {
            0o432 => 2,
            0o1036 => 4,
            _ => return None,
        };
        let names = word(&data, 2)?;
        let flags = word(&data, 4)?;
        let numbers = word(&data, 6)?;
        let strings = word(&data, 8)?;
        let len = word(&data, 10)?;
        let end = (12 + names + flags).next_multiple_of(2) + width * numbers + 2 * strings + len;
        if end > data.len() || names == 0 || data[11 + names] != 0 {
            return None;
        }
        Some(Self {
            data,
            names,
            flags,
            numbers,
            strings,
            width,
            end,
        })
    }
    pub fn name(&self) -> &[u8] {
        let bytes = &self.data[12..11 + self.names];
        bytes.rsplit(|b| *b == b'|').next().unwrap_or_default()
    }
    fn numeric_start(&self) -> usize {
        (12 + self.names + self.flags).next_multiple_of(2)
    }
    pub fn number(&self, n: usize) -> Option<u16> {
        if n >= self.numbers {
            return None;
        }
        let start = self.numeric_start() + n * self.width;
        if self.width == 2 {
            return word(&self.data, start).map(|v| v as u16);
        }
        u16::try_from(i32::from_le_bytes(
            self.data[start..start + 4].try_into().ok()?,
        ))
        .ok()
    }
    pub fn string(&self, n: usize) -> Option<&[u8]> {
        if n >= self.strings {
            return None;
        }
        let base = self.numeric_start() + self.width * self.numbers;
        let offset = word(&self.data, base + 2 * n)?;
        let table = base + 2 * self.strings;
        let bytes = self
            .data
            .get(table + offset..table + word(&self.data, 10)?)?;
        Some(&bytes[..bytes.iter().position(|b| *b == 0)?])
    }

    pub fn scrollback(&self) -> Option<&[u8]> {
        // term(5): extended value offsets precede name offsets. The latter
        // count from the end of the packed string values, not the table start.
        let ext = self.data.get(self.end.next_multiple_of(2)..)?;
        let flags = word(ext, 0)?;
        let numbers = word(ext, 2)?;
        let strings = word(ext, 4)?;
        let start = 10 + flags.next_multiple_of(2) + numbers * self.width;
        let table = start + 2 * (flags + numbers + 2 * strings);
        let values = ext.get(table..table + word(ext, 8)?)?;
        let last = (0..strings).rev().find_map(|i| word(ext, start + 2 * i))?;
        let names = values.get(last + values.get(last..)?.iter().position(|b| *b == 0)? + 1..)?;
        let name_start = table - 2 * strings;
        for i in 0..strings {
            let name = names.get(word(ext, name_start + 2 * i)?..)?;
            if name.starts_with(b"E3\0") {
                let offset = word(ext, start + 2 * i)?;
                let bytes = values.get(offset..values.len() - names.len())?;
                return Some(&bytes[..bytes.iter().position(|b| *b == 0)?]);
            }
        }
        None
    }
}
