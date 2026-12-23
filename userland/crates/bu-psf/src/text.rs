//! The text form of a Unicode table, psfaddtable(1), TABLE FILE FORMAT: lines
//! of a glyph number, or a range of them, and what those glyphs stand for.
//!
//! kbd reads the format twice, once for the psf commands and once for
//! loadunimap, with small differences that [`Dialect`] holds.
use crate::Entry;
use std::fmt;

/// Whose table file it is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dialect {
    /// The psf commands': sequences are allowed, a range of glyphs needs a
    /// range of characters, and the last line must end with a newline.
    Font,
    /// loadunimap's: no sequences, and a range of glyphs may share one
    /// character.
    Map,
}

/// A line that cannot be read, which ends the reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Fault {
    Number(String),
    Glyph(u32, Dialect),
    End(u32),
    NeedsRange,
    Lengths([u32; 4]),
    Unterminated,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Number(text) => write!(f, "Unable to parse number: {text}"),
            Fault::Glyph(n, Dialect::Font) => write!(f, "Glyph number (0x{n:x}) past end of font"),
            Fault::Glyph(n, Dialect::Map) => {
                write!(f, "Glyph number (0x{n:x}) larger than font length")
            }
            Fault::End(n) => write!(f, "Bad end of range (0x{n:x})"),
            Fault::NeedsRange => f.write_str(
                "Corresponding to a range of font positions, there should be a Unicode range",
            ),
            Fault::Lengths([u0, u1, g0, g1]) => write!(
                f,
                "Unicode range U+{u0:x}-U+{u1:x} not of the same length as font position range \
                 0x{g0:x}-0x{g1:x}"
            ),
            Fault::Unterminated => f.write_str("Warning: line too long"),
        }
    }
}

fn blanks(line: &[u8]) -> &[u8] {
    let n = line
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    &line[n..]
}

/// strtoul(3) with base 0: the number at the start, and the rest.
fn number(line: &[u8]) -> Option<(u32, &[u8])> {
    let (digits, radix) = match line {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => {
            (rest, 16)
        }
        [b'0', ..] => (line, 8),
        _ => (line, 10),
    };
    let n = digits
        .iter()
        .take_while(|&&b| char::from(b).is_digit(radix))
        .count();
    let value = digits[..n].iter().fold(0u32, |v, &b| {
        let digit = char::from(b).to_digit(radix).unwrap_or(0);
        v.saturating_mul(radix).saturating_add(digit)
    });
    (n > 0).then_some((value, &digits[n..]))
}

/// U+ and exactly four hexadecimal digits.
fn unicode(line: &[u8]) -> Option<(u32, &[u8])> {
    let rest = line.strip_prefix(b"U+")?;
    let n = rest.iter().take_while(|b| b.is_ascii_hexdigit()).count();
    let digits = std::str::from_utf8(&rest[..n]).ok()?;
    (n == 4).then_some((u32::from_str_radix(digits, 16).ok()?, &rest[n..]))
}

/// Read a table for a font of `glyphs` glyphs, as (glyph, entry) pairs in
/// file order. `ignored` is given the text of each line's end that is not
/// understood; the reading goes on after it.
pub fn parse(
    text: &[u8],
    glyphs: u32,
    dialect: Dialect,
    mut ignored: impl FnMut(&[u8]),
) -> Result<Vec<(u32, Entry)>, Fault> {
    let mut pairs = Vec::new();
    for line in text.split_inclusive(|&b| b == b'\n') {
        let line = match line.strip_suffix(b"\n") {
            Some(line) => line,
            None if dialect == Dialect::Font => return Err(Fault::Unterminated),
            None => line,
        };
        let line = blanks(line);
        if matches!(line, [] | [b'#', ..] | b"\r") {
            continue;
        }
        let Some((first, rest)) = number(line) else {
            return Err(Fault::Number(String::from_utf8_lossy(line).into_owned()));
        };
        let mut rest = rest;
        // An end of 0 is no range, as in the reference.
        let mut last = 0;
        if let [b'-', tail @ ..] = rest {
            let Some((end, tail)) = number(tail) else {
                return Err(Fault::Number(String::from_utf8_lossy(tail).into_owned()));
            };
            (last, rest) = (end, tail);
        }
        if first >= glyphs {
            return Err(Fault::Glyph(first, dialect));
        }
        if last != 0 && (last < first || last >= glyphs) {
            return Err(Fault::End(last));
        }
        rest = blanks(rest);
        if last != 0 {
            // Nothing after a range's characters is looked at.
            if rest.starts_with(b"idem") {
                pairs.extend((first..=last).map(|n| (n, vec![n])));
                continue;
            }
            let start = unicode(rest);
            let end = start.and_then(|(_, tail)| unicode(blanks(blanks(tail).strip_prefix(b"-")?)));
            match (start, end) {
                (Some((u0, _)), Some((u1, _))) => {
                    if u1 < u0 || u1 - u0 != last - first {
                        return Err(Fault::Lengths([u0, u1, first, last]));
                    }
                    pairs.extend((first..=last).map(|n| (n, vec![u0 + n - first])));
                    continue;
                }
                (Some((u, tail)), None) if dialect == Dialect::Map => {
                    pairs.extend((first..=last).map(|n| (n, vec![u])));
                    rest = tail;
                }
                _ => return Err(Fault::NeedsRange),
            }
        } else {
            while let Some((value, mut tail)) = unicode(rest) {
                let mut entry = vec![value];
                while dialect == Dialect::Font && tail.first() == Some(&b',') {
                    let Some((value, after)) = unicode(blanks(&tail[1..])) else {
                        break;
                    };
                    entry.push(value);
                    tail = after;
                }
                pairs.push((first, entry));
                rest = blanks(tail);
            }
        }
        rest = blanks(rest);
        if !matches!(rest, [] | [b'#', ..]) {
            ignored(rest.trim_ascii_end());
        }
    }
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Read = (Result<Vec<(u32, Entry)>, String>, Vec<String>);

    fn read(text: &str, glyphs: u32, dialect: Dialect) -> Read {
        let mut junk = Vec::new();
        let result = parse(text.as_bytes(), glyphs, dialect, |rest| {
            junk.push(String::from_utf8_lossy(rest).into_owned())
        });
        (result.map_err(|e| e.to_string()), junk)
    }

    fn one(n: u32, value: u32) -> (u32, Entry) {
        (n, vec![value])
    }

    #[test]
    fn numbers_ranges_and_comments() {
        let text = "# c\n\n  0 U+0041\tU+0042 # d\n0x1-2 idem\n03 U+0043#e\n0-1 U+0050 - U+0051\n";
        let want = vec![
            one(0, 0x41),
            one(0, 0x42),
            one(1, 1),
            one(2, 2),
            one(3, 0x43),
            one(0, 0x50),
            one(1, 0x51),
        ];
        for dialect in [Dialect::Font, Dialect::Map] {
            assert_eq!(read(text, 4, dialect), (Ok(want.clone()), vec![]));
        }
    }

    #[test]
    fn sequences_belong_to_the_font_dialect() {
        let text = "0 U+0041 U+0041, U+0301,U+0302 U+0042\n";
        let want = vec![one(0, 0x41), (0, vec![0x41, 0x301, 0x302]), one(0, 0x42)];
        assert_eq!(read(text, 1, Dialect::Font), (Ok(want), vec![]));
        let (pairs, junk) = read("0 U+0041,U+0301 U+0043\n", 1, Dialect::Map);
        assert_eq!(pairs, Ok(vec![one(0, 0x41)]));
        assert_eq!(junk, [",U+0301 U+0043"]);
    }

    #[test]
    fn what_is_not_understood_is_given_back() {
        for (text, junk) in [
            ("0 65 66\r\n", "65 66"),
            ("0 U+00041\n", "U+00041"),
            ("0 U+004\n", "U+004"),
            ("08 65\n", "8 65"),
            ("0xg 1\n", "xg 1"),
            ("0,1 65\n", ",1 65"),
            ("0 - 1 U+0041\n", "- 1 U+0041"),
            ("1-0 idem\n", "idem"),
        ] {
            let found = read(text, 4, Dialect::Font);
            assert_eq!(found, (Ok(vec![]), vec![junk.to_owned()]), "{text}");
        }
    }

    #[test]
    fn faults_end_the_reading() {
        let font = |text| read(text, 4, Dialect::Font).0.unwrap_err();
        let map = |text| read(text, 512, Dialect::Map).0.unwrap_err();
        assert_eq!(font("x\n"), "Unable to parse number: x");
        assert_eq!(font("4 U+0041\n"), "Glyph number (0x4) past end of font");
        assert_eq!(
            map("0x200 U+0041\n"),
            "Glyph number (0x200) larger than font length"
        );
        assert_eq!(font("0-0xff idem\n"), "Bad end of range (0xff)");
        assert_eq!(map("3-2 idem\n"), "Bad end of range (0x2)");
        assert!(font("0-1 U+0041\n").starts_with("Corresponding to a range"));
        assert!(font("0-1 65-66\n").starts_with("Corresponding to a range"));
        assert_eq!(
            font("0-1 U+0041-U+0043\n"),
            "Unicode range U+41-U+43 not of the same length as font position range 0x0-0x1"
        );
        assert_eq!(font("0 U+0041"), "Warning: line too long");
        assert_eq!(read("0-1 U+0041", 4, Dialect::Map).0.unwrap().len(), 2);
        // A number too large for the type is past the end, not wrapped.
        assert_eq!(
            font("4294967296 U+0041\n"),
            "Glyph number (0xffffffff) past end of font"
        );
    }
}
