//! The fonts that cells are drawn with besides the user's own: its files for bold and italic text, and others for the
//! letters that it lacks. Each is read when the first cell needs it.
use libgfx::ttf_font::{CachedFont, Font};

const FOLDER: &str = "/usr/share/fonts";
/// Where a letter that the user's font lacks is looked for, in this order. Most have every letter as wide as it needs.
const OTHERS: [&str; 5] = ["DejaVuSansMono.ttf", "NotoSansMono-Regular.ttf", "DejaVuSans.ttf", "NotoSansMath-Regular.ttf", "NotoSansCJK-Regular.ttf"];
const BOLD: usize = 0;
const ITALIC: usize = 1;
const BOTH: usize = 2;
/// How many of the fonts are styles of the user's own, whose letters fill its cells.
const STYLES: usize = 3;
/// How the files of a family call each style.
const NAMES: [&[&str]; STYLES] = [&["Bold"], &["Italic", "Oblique"], &["BoldItalic", "BoldOblique"]];

#[derive(Default)]
enum Read {
    #[default]
    NotYet,
    Missing,
    Here(CachedFont),
}

/// What a cell's letter is drawn with.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    /// The number of a font here, or none for the user's own.
    pub face: Option<usize>,
    pub slanted: bool,
}
impl Pick {
    /// Whether the letter is from another family, so that it is put in the middle of its cell, and on the baseline.
    pub fn is_guest(self) -> bool { self.face.is_some_and(|face| face >= STYLES) }
}

#[derive(Default)]
pub struct Faces {
    /// The user's font.
    path: String,
    fonts: [Read; STYLES + OTHERS.len()],
}
impl Faces {
    /// The user's font is that file now.
    pub fn follow(&mut self, path: &str) {
        if self.path != path { *self = Self { path: path.into(), ..Self::default() }; }
    }

    /// Forget the letters drawn so far, as for another size.
    pub fn clear(&mut self) {
        for font in &mut self.fonts {
            if let Read::Here(font) = font { font.clear_cache(); }
        }
    }

    /// The files that a font here may be in.
    fn files(&self, face: usize) -> Vec<String> {
        if let Some(other) = face.checked_sub(STYLES) { return vec![format!("{FOLDER}/{}", OTHERS[other])]; }
        let Some(stem) = self.path.strip_suffix(".ttf") else { return Vec::new() };
        let family = stem.strip_suffix("-Regular").unwrap_or(stem);
        NAMES[face].iter().map(|style| format!("{family}-{style}.ttf")).collect()
    }

    pub fn font(&mut self, face: usize) -> Option<&mut CachedFont> {
        if matches!(self.fonts[face], Read::NotYet) {
            let read = |file: String| Font::parse(&std::fs::read(file).ok()?).ok();
            let font = self.files(face).into_iter().find_map(read).map(CachedFont::with_default_cache);
            self.fonts[face] = font.map_or(Read::Missing, Read::Here);
        }
        if let Read::Here(font) = &mut self.fonts[face] { Some(font) } else { None }
    }

    /// The font for a letter. A style without a file is the user's font, slanted for italics; `own` says whether that
    /// has the letter.
    pub fn pick(&mut self, ch: char, bold: bool, italic: bool, own: bool) -> Pick {
        let styles: &[(usize, bool)] = match (bold, italic) {
            (false, false) => &[],
            (true, false) => &[(BOLD, false)],
            (false, true) => &[(ITALIC, false)],
            (true, true) => &[(BOTH, false), (BOLD, true)],
        };
        let mut has = |face| self.font(face).is_some_and(|font| font.glyph_index(ch) != 0);
        if let Some(&(face, slanted)) = styles.iter().find(|style| has(style.0)) { return Pick { face: Some(face), slanted }; }
        let other = if own { None } else { (STYLES..STYLES + OTHERS.len()).find(|&face| has(face)) };
        Pick { face: other, slanted: italic && other.is_none() }
    }
}
