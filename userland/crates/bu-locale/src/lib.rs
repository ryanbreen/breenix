//! Character encodings and the UTF-8 locale. Collation has no language tailoring.
#![forbid(unsafe_code)]
#![no_std]
pub mod charset;
mod tables;
mod width;
use core::cmp::Ordering;
use width::WIDTHS;

pub fn collate(left: &str, right: &str) -> Ordering {
    // UTF-8 preserves scalar order in unsigned byte comparisons.
    left.cmp(right)
}

/// Pair each display character with its original bytes. Each malformed byte
/// occupies one replacement character's width but remains intact on output.
pub fn units(line: &[u8]) -> impl Iterator<Item = (char, &[u8])> {
    line.utf8_chunks().flat_map(|chunk| {
        let text = chunk.valid();
        text.char_indices()
            .map(move |(i, c)| (c, &text.as_bytes()[i..i + c.len_utf8()]))
            .chain(
                chunk
                    .invalid()
                    .chunks(1)
                    .map(|b| (char::REPLACEMENT_CHARACTER, b)),
            )
    })
}

/// Terminal columns per scalar, or -1 for nonprinting input (wcwidth(3)).
/// Combining marks and format characters contribute no columns.
pub fn wcwidth(c: char) -> i8 {
    if c == '\0' {
        return 0;
    }
    let cp = c as u32;
    let index = WIDTHS.partition_point(|&(_, end, _)| end < cp);
    match WIDTHS.get(index) {
        Some(&(start, _, width)) if start <= cp => width,
        _ => -1,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Class {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
}
impl Class {
    /// POSIX digits and hexadecimal digits use the portable character set.
    pub fn matches(self, c: char) -> bool {
        use Class::*;
        match self {
            Alnum => Alpha.matches(c) || Digit.matches(c),
            Alpha => c.is_alphabetic(),
            Blank => {
                c == '\t'
                    || (c.is_whitespace()
                        && !matches!(c, '\n'..='\r' | '\u{85}' | '\u{2028}' | '\u{2029}'))
            }
            Cntrl => c.is_control(),
            Digit => c.is_ascii_digit(),
            Graph => Print.matches(c) && !Space.matches(c),
            Lower => c.is_lowercase(),
            Print => c != '\0' && wcwidth(c) >= 0,
            Punct => Graph.matches(c) && !Alnum.matches(c),
            Space => c.is_whitespace(),
            Upper => c.is_uppercase(),
            Xdigit => c.is_ascii_hexdigit(),
        }
    }
}
