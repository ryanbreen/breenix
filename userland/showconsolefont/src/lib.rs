//! showconsolefont(8): show the glyphs of the console's font, or its size.
//!
//! Linux takes U+F000 to U+F1FF as positions in the font whatever its Unicode
//! map says (console_codes(4)), so there each glyph is printed that way.
//! Breenix has no such range. There a glyph is printed as a character that the
//! map gives its position, or, when the map does not name the character of the
//! same number, as that one, which the console shows from its own position.
//! Neither way changes the map, which every console with the font shares.
#![forbid(unsafe_code)]
use bu_keyboard::front::{last, Front, CONSOLE, HELP, VERSION};
use bu_opt::{Arg, Spec};
use bu_sys::console::{self, FontSize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Write,
    process::ExitCode,
};

const FRONT: Front = Front {
    name: "showconsolefont",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: showconsolefont [-iv] [-C DEVICE]
Show the glyphs of the console's font.

  -i, --info            show only the font's size, WIDTHxHEIGHTxCOUNT
  -v, --verbose         show the number of glyphs too
  -C, --console=DEVICE  use this console
  -h, --help            show this help
  -V, --version         show the version",
};
const OPTIONS: &[Spec] = &[
    Spec::new("info", Some('i'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    CONSOLE,
    HELP,
    VERSION,
];

/// Linux's first direct-to-font character.
const DIRECT: u32 = 0xf000;

/// The font's size as -i prints it.
fn size(font: FontSize, verbose: bool) -> String {
    let FontSize {
        width,
        height,
        count,
    } = font;
    if verbose {
        format!("Character count: {count}\nFont width     : {width}\nFont height    : {height}\n")
    } else {
        format!("{width}x{height}x{count}\n")
    }
}

/// The glyphs in columns, 16 of them, or 32 for a font of 512: positions run
/// down each column. Columns stand in groups of 8, and rows in blocks of 8.
fn grid(count: u32, glyph: impl Fn(u32) -> char) -> String {
    let (columns, gap) = if count > 256 { (32, " ") } else { (16, "  ") };
    let rows = count.div_ceil(columns);
    let mut out = String::new();
    for row in 0..rows {
        out.push_str("    ");
        for column in 0..columns {
            let position = row + column * rows;
            if position >= count {
                break;
            }
            out.push(glyph(position));
            out.push_str(gap);
            if column % 8 == 7 {
                out.push_str(gap);
            }
        }
        out.push('\n');
        if row % 8 == 7 {
            out.push('\n');
        }
    }
    out
}

/// The character that shows each position under a map of (character, position)
/// pairs, for a console that draws an unmapped character from the position of
/// its number. A position nothing printable reaches has none.
fn reach(map: &[[u16; 2]], count: u32) -> BTreeMap<u32, char> {
    let printable = |c: u32| char::from_u32(c).filter(|c| single_cell(*c));
    let mapped: BTreeSet<u32> = map.iter().map(|pair| pair[0].into()).collect();
    let mut found = BTreeMap::new();
    for &[character, position] in map {
        if let Some(c) = printable(character.into()) {
            found.entry(position.into()).or_insert(c);
        }
    }
    for position in (0..count).filter(|n| !mapped.contains(n)) {
        if let Some(c) = printable(position) {
            found.entry(position).or_insert(c);
        }
    }
    found
}

/// Whether the console draws a character in one cell of its own: not a
/// control, a mark that joins the character before it, or a wide one.
fn single_cell(c: char) -> bool {
    bu_locale::wcwidth(c) == 1
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    run(&args).unwrap_or_else(|status| status)
}

fn run(args: &[OsString]) -> Result<ExitCode, ExitCode> {
    let parsed = FRONT.options(OPTIONS, args)?;
    if !parsed.operands.is_empty() {
        return Err(FRONT.usage());
    }
    let has = |name| parsed.options.iter().any(|option| option.name == name);
    let (info, verbose) = (has("info"), has("verbose"));
    let console = FRONT.console(last(&parsed, "console"))?.0;
    let refused = |what: &'static str| {
        move |e| FRONT.error(format!("{what}: {}", bu_diag::file_error(&e)), 1)
    };
    let font = console::font_size(&console).map_err(refused("Unable to read the font"))?;
    if font.count == 0 {
        return Err(FRONT.error(
            "the console uses its built-in typeface, which has no glyph table",
            1,
        ));
    }
    let mut text = String::new();
    if info {
        text = size(font, verbose);
    } else {
        if verbose {
            text = format!("Showing {}-char font\n\n", font.count);
        }
        if cfg!(target_os = "breenix") {
            let map = console::unicode_map(&console)
                .map_err(refused("Unable to read the Unicode map"))?;
            let reach = reach(&map, font.count);
            text += &grid(font.count, |n| reach.get(&n).copied().unwrap_or(' '));
        } else {
            text += &grid(font.count, |n| {
                char::from_u32(DIRECT + n).unwrap_or(char::REPLACEMENT_CHARACTER)
            });
        }
    }
    Ok(FRONT.printed(bu_diag::stdout(|out| out.write_all(text.as_bytes()))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letters stand for positions, so a cell shows where it came from.
    fn letters(count: u32) -> Vec<String> {
        let text = grid(count, |n| char::from(b'!' + (n % 64) as u8));
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn sizes() {
        let font = FontSize {
            width: 8,
            height: 16,
            count: 256,
        };
        assert_eq!(size(font, false), "8x16x256\n");
        assert_eq!(
            size(font, true),
            "Character count: 256\nFont width     : 8\nFont height    : 16\n"
        );
    }

    #[test]
    fn a_font_of_256_fills_16_columns() {
        let lines = letters(256);
        let row = "!  1  A  Q  !  1  A  Q";
        assert_eq!(lines[0], format!("    {row}    {row}    "));
        assert_eq!(lines[1].trim_start().chars().next(), Some('"'));
        assert_eq!((lines[8].as_str(), lines[17].as_str()), ("", ""));
        assert_eq!(lines.len(), 18);
    }

    #[test]
    fn a_font_of_512_fills_32_columns() {
        let lines = letters(512);
        let group = "! 1 A Q ! 1 A Q  ";
        assert_eq!(lines[0], format!("    {}", group.repeat(4)));
        assert_eq!(lines.len(), 18);
    }

    #[test]
    fn a_short_font_leaves_the_last_column_open() {
        // 100 glyphs make 7 rows, whose last column stops after 100.
        let lines = letters(100);
        assert_eq!(lines.len(), 7);
        let cells = |line: &str| line.split_whitespace().count();
        assert_eq!(
            (cells(&lines[0]), cells(&lines[1]), cells(&lines[2])),
            (15, 15, 14)
        );
    }

    #[test]
    fn a_position_is_reached_through_the_map_or_by_its_own_number() {
        // 0x41 moves to position 1, so nothing unmapped shows position 0x41.
        let map = [[0x41, 1], [0x07, 2], [0x20ac, 2], [0x301, 3]];
        let reach = reach(&map, 256);
        assert_eq!(reach.get(&1), Some(&'A'));
        assert_eq!(reach.get(&0x41), None);
        // A control or a combining mark is passed over.
        assert_eq!(reach.get(&2), Some(&'\u{20ac}'));
        assert_eq!(reach.get(&3), None);
        assert_eq!(reach.get(&0x42), Some(&'B'));
        assert_eq!(reach.get(&0x1b), None);
    }
}
