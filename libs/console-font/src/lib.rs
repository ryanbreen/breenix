//! Breenix's monospaced console font, as coverage for each pixel.
//!
//! The kernel's console and its panic screen, the boot manager, and libgfx draw with it. It
//! is constant data: nothing here allocates, and a program holds only the sizes and weights
//! that it names. `tools/console-font` draws the tables, and its README.md says how.
//!
//! It has printable ASCII, Latin-1, Latin Extended-A, and U+FFFD, in the regular and bold
//! weights of four sizes. A cell is 7, 9, 11, or 14 pixels wide. `mark` has the characters
//! beside the letters (`MARKS`), apart, so that only a program that draws them holds them.
#![no_std]

mod marks;
pub use marks::MARKS;

/// A size of the font, which is its cells' height in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasterHeight {
    Size16 = 16,
    Size20 = 20,
    Size24 = 24,
    Size32 = 32,
}

impl RasterHeight {
    /// The height of a cell in pixels.
    pub const fn val(self) -> usize {
        self as usize
    }

    /// The width of a cell in pixels, which is the same for both weights.
    pub const fn width(self) -> usize {
        match self {
            Self::Size16 => 7,
            Self::Size20 => 9,
            Self::Size24 => 11,
            Self::Size32 => 14,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontWeight {
    Regular,
    Bold,
}

/// How many characters are in the table that `ascii` gives.
pub const ASCII: usize = 96;
/// How many characters are in the table that `latin` gives.
pub const LATIN: usize = 222;

macro_rules! tables {
    ($($name:ident $size:literal $weight:literal $width:literal;)*) => {$(
        mod $name {
            pub static ASCII: [u8; super::ASCII * $size * $width] =
                *include_bytes!(concat!("tables/ascii-", $size, "-", $weight, ".bin"));
            pub static LATIN: [u8; super::LATIN * $size * $width] =
                *include_bytes!(concat!("tables/latin-", $size, "-", $weight, ".bin"));
            pub static MARKS: [u8; super::MARKS.len() * $size * $width] =
                *include_bytes!(concat!("tables/marks-", $size, "-", $weight, ".bin"));
        }
    )*};
}

tables! {
    regular16 16 "regular" 7;
    bold16 16 "bold" 7;
    regular20 20 "regular" 9;
    bold20 20 "bold" 9;
    regular24 24 "regular" 11;
    bold24 24 "bold" 11;
    regular32 32 "regular" 14;
    bold32 32 "bold" 14;
}

macro_rules! table {
    ($part:ident, $weight:expr, $height:expr) => {
        match ($height, $weight) {
            (RasterHeight::Size16, FontWeight::Regular) => &regular16::$part,
            (RasterHeight::Size16, FontWeight::Bold) => &bold16::$part,
            (RasterHeight::Size20, FontWeight::Regular) => &regular20::$part,
            (RasterHeight::Size20, FontWeight::Bold) => &bold20::$part,
            (RasterHeight::Size24, FontWeight::Regular) => &regular24::$part,
            (RasterHeight::Size24, FontWeight::Bold) => &bold24::$part,
            (RasterHeight::Size32, FontWeight::Regular) => &regular32::$part,
            (RasterHeight::Size32, FontWeight::Bold) => &bold32::$part,
        }
    };
}

/// The whole table of U+0020 to U+007E and then U+FFFD: one cell after another, each a row
/// of coverage after another from the top.
// Inline, so that a program which asks for one size does not hold the others.
#[inline(always)]
pub const fn ascii(weight: FontWeight, height: RasterHeight) -> &'static [u8] {
    table!(ASCII, weight, height)
}

/// The same of U+00A1 to U+017F without the soft hyphen, U+00AD.
#[inline(always)]
pub const fn latin(weight: FontWeight, height: RasterHeight) -> &'static [u8] {
    table!(LATIN, weight, height)
}

/// The place of `character` in the table that `ascii` gives, or if it is in the other one, then
/// that place and `true`.
pub const fn place(character: char) -> Option<(usize, bool)> {
    let c = character as usize;
    match c {
        0x20..=0x7e => Some((c - 0x20, false)),
        0xfffd => Some((ASCII - 1, false)),
        0xa1..=0xac => Some((c - 0xa1, true)),
        0xae..=0x17f => Some((c - 0xa2, true)),
        _ => None,
    }
}

/// The place in `MARKS` of `character`, or of the mark that it looks like.
fn mark_place(character: char) -> Option<usize> {
    let shape = match character {
        '\u{2011}' => '\u{2010}', // Hyphens. The first is one that a line does not break at.
        '\u{2012}' => '\u{2013}', // Dashes.
        '\u{2015}' => '\u{2014}',
        '\u{25ba}' => '\u{25b6}', // Pointers.
        '\u{25c4}' => '\u{25c0}',
        _ => character,
    };
    MARKS.binary_search(&shape).ok()
}

/// Whether `mark` has a cell for `character`.
pub fn is_mark(character: char) -> bool {
    mark_place(character).is_some()
}

/// The cell of a character beside the letters, or `None` if it is not in `MARKS` and looks like none there.
pub fn mark(character: char, weight: FontWeight, height: RasterHeight) -> Option<Glyph> {
    let table: &'static [u8] = table!(MARKS, weight, height);
    let size = height.val() * height.width();
    Some(Glyph { width: height.width(), cell: &table[mark_place(character)? * size..][..size] })
}

/// One character's cell. A pixel's coverage goes from 0, all background, to 255, all ink.
#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    width: usize,
    cell: &'static [u8],
}

impl Glyph {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.cell.len() / self.width
    }

    /// The pixels of a row, counted from the top.
    pub fn row(&self, y: usize) -> &'static [u8] {
        &self.cell[y * self.width..][..self.width]
    }

    /// The coverage of a pixel, which is 0 outside the cell.
    pub fn coverage(&self, x: usize, y: usize) -> u8 {
        if x < self.width && y < self.height() { self.row(y)[x] } else { 0 }
    }

    /// The rows from the top down.
    pub fn rows(&self) -> impl Iterator<Item = &'static [u8]> {
        self.cell.chunks_exact(self.width)
    }
}

/// The cell of `character`, or `None` if the font does not have it.
#[inline(always)]
pub fn glyph(character: char, weight: FontWeight, height: RasterHeight) -> Option<Glyph> {
    let (index, other) = place(character)?;
    let table = if other { latin(weight, height) } else { ascii(weight, height) };
    let size = height.val() * height.width();
    Some(Glyph { width: height.width(), cell: &table[index * size..][..size] })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEIGHTS: [RasterHeight; 4] =
        [RasterHeight::Size16, RasterHeight::Size20, RasterHeight::Size24, RasterHeight::Size32];

    /// No two characters look the same, so none has another's cell or lacks its own. Only
    /// the capital letters eth and D with a stroke share a shape.
    #[test]
    fn each_character_has_a_cell_of_its_own() {
        for height in HEIGHTS {
            for weight in [FontWeight::Regular, FontWeight::Bold] {
                let all = || (0..=0xffff).filter_map(char::from_u32).filter_map(|c| Some((c, glyph(c, weight, height)?)));
                assert_eq!(all().count(), ASCII + LATIN);
                for (c, cell) in all() {
                    assert_eq!((cell.width(), cell.height(), cell.rows().count()), (height.width(), height.val(), height.val()));
                    assert_eq!(c == ' ', cell.cell.iter().all(|&ink| ink == 0), "{c:?}");
                    let same = all().find(|(other, cell_of)| *other < c && cell_of.cell == cell.cell);
                    if let Some((other, _)) = same {
                        assert!([('Ð', 'Đ')].contains(&(other, c)), "{other:?} and {c:?} at {height:?}");
                    }
                }
            }
        }
    }

    /// `mark_place` searches a list in order, and a mark is no letter and looks like no other.
    #[test]
    fn each_mark_has_a_cell_of_its_own() {
        assert!(MARKS.windows(2).all(|pair| pair[0] < pair[1]));
        for height in HEIGHTS {
            for weight in [FontWeight::Regular, FontWeight::Bold] {
                for (at, &c) in MARKS.iter().enumerate() {
                    let cell = mark(c, weight, height).unwrap().cell;
                    assert!(glyph(c, weight, height).is_none() && cell.iter().any(|&ink| ink != 0), "{c:?}");
                    for &other in &MARKS[..at] {
                        let same = mark(other, weight, height).unwrap().cell == cell;
                        // At some sizes a dash is as long as a minus sign.
                        assert!(!same || (other, c) == ('–', '−'), "{other:?} and {c:?} at {height:?}");
                    }
                }
            }
        }
    }
}
