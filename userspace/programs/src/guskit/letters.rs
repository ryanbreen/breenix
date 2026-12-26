//! A text's letters: where each stands, and how much of each pixel of the canvas they cover. The
//! machine that writes a text does this, and sends what comes of it (`libcollab::coverage`), so the
//! others need none of its fonts and get the same picture.
use super::{canvas::textures::Paint, Clip};
use libcollab::{coverage::{self, FULL}, wire::DrawOp};
use libfont::{crossings::Crossings, Font, GlyphLayout};
use std::collections::BTreeMap;

/// The coverage of one letter, from its place against the pen and the top of its line.
pub struct Glyph { x: i32, y: i32, width: usize, levels: Vec<u8> }
impl Glyph {
    /// `None` for one that draws nothing, as a space does, or that the font has no sound outline for.
    fn new(font: &Font, glyph: u16, size: i32) -> Option<Self> {
        let outline = font.glyph_outline(glyph).ok()?;
        let GlyphLayout::Outline { segments, width, height, x_offset, y_offset } = font.layout_glyph(&outline, glyph, size * 64).ok()? else { return None };
        let mut levels = Vec::with_capacity(width * height);
        let mut scan = Crossings::new(segments.len());
        let mut row = vec![0f32; width];
        for y in 0..height {
            row.fill(0.0);
            for sub in 0..8 {
                let (mut winding, mut from) = (0, 0.0);
                for c in scan.scanline(&segments, y, sub) {
                    if winding == 0 { from = c.x; }
                    winding += c.direction;
                    if winding == 0 { cover(&mut row, from, c.x); }
                }
            }
            levels.extend(row.iter().map(|v| (v / 8.0 * f32::from(FULL) + 0.5) as u8).map(|v| v.min(FULL)));
        }
        Some(Self { x: x_offset, y: y_offset, width, levels })
    }
}
/// Add to each pixel of `row` how much of it lies between `from` and `to`.
fn cover(row: &mut [f32], from: f32, to: f32) {
    let (from, to) = (from.max(0.0), to.min(row.len() as f32));
    if to <= from { return; }
    let (first, last) = (from as usize, (to as usize).min(row.len() - 1));
    if first == last { row[first] += to - from; return; }
    row[first] += first as f32 + 1.0 - from;
    for v in &mut row[first + 1..last] { *v += 1.0; }
    row[last] += to - last as f32;
}

/// Where the letters of a text stand, from its upper left corner.
pub struct Setting {
    /// Each letter: the font it is from, of those given, its glyph, and its pen.
    letters: Vec<(usize, u16, i32, i32)>,
    /// The caret before each character and after the last: its x, and its line.
    pub carets: Vec<(i32, i32)>,
    /// From one line to the next.
    pub line: i32,
    pub width: i32,
    pub height: i32,
}
impl Setting {
    /// Set `text` with the first of `fonts`, and what that has no letter for with one that does, in
    /// lines of at most `room` pixels: one that is longer goes on below, from its last word.
    pub fn new(text: &[char], fonts: &[&Font], size: i32, room: i32) -> Self {
        let (size26, at) = (size * 64, |pen: i32| (pen + 32) >> 6);
        let line = (fonts[0].metrics(size as f32).line_height.ceil() as i32).max(1);
        let (mut pen, mut row, mut width, mut last) = (0, 0, 0, None);
        let (mut letters, mut carets) = (Vec::new(), Vec::with_capacity(text.len() + 1));
        // Where this line's last word starts: the character, its letter, and the pen before it.
        let mut word = None;
        while let Some(&c) = text.get(carets.len()) {
            if c == '\n' {
                carets.push((at(pen), row));
                width = width.max(at(pen));
                (pen, row, last, word) = (0, row + 1, None, None);
                continue;
            }
            let (from, glyph) = fonts.iter().map(|f| f.glyph_index(c)).enumerate().find(|(_, g)| *g != 0).unwrap_or((0, 0));
            let kern = last.filter(|(font, _)| *font == from).map_or(0, |(_, before)| fonts[from].kern26(before, glyph, size26));
            let next = pen + kern + fonts[from].advance26(glyph, size26);
            if at(next) > room && !c.is_whitespace() && last.is_some() {
                if let Some((first, letter, before)) = word {
                    carets.truncate(first);
                    letters.truncate(letter);
                    pen = before;
                }
                width = width.max(at(pen));
                (pen, row, last, word) = (0, row + 1, None, None);
                continue;
            }
            carets.push((at(pen), row));
            letters.push((from, glyph, at(pen + kern), row * line));
            (pen, last) = (next, Some((from, glyph)));
            if c.is_whitespace() { word = Some((carets.len(), letters.len(), pen)); }
        }
        carets.push((at(pen), row));
        Self { letters, carets, line, width: width.max(at(pen)).min(room), height: (row + 1) * line }
    }
    /// The place between two characters that is nearest to a point.
    pub fn at(&self, (x, y): (i32, i32)) -> usize {
        let last = self.carets.last().map_or(0, |c| c.1);
        let row = y.div_euclid(self.line).clamp(0, last);
        let near = self.carets.iter().enumerate().filter(|(_, c)| c.1 == row).min_by_key(|(_, c)| (c.0 - x).abs());
        near.map_or(0, |(i, _)| i)
    }
    /// The part of a canvas of that size that the letters cover with their corner at `at`, and how
    /// much of each of its pixels; `None` if that is none of it.
    pub fn draw(&self, fonts: &[&Font], size: i32, at: (i32, i32), canvas: (usize, usize), glyphs: &mut Glyphs) -> Option<(Clip, Vec<u8>)> {
        for &(from, glyph, ..) in &self.letters {
            glyphs.entry((from, glyph)).or_insert_with(|| Glyph::new(fonts[from], glyph, size));
        }
        let placed = || self.letters.iter().filter_map(|&(from, glyph, x, y)| {
            let g = glyphs.get(&(from, glyph))?.as_ref()?;
            Some((g, Clip::new(at.0 + x + g.x, at.1 + y + g.y, g.width as i32, (g.levels.len() / g.width) as i32)))
        });
        let whole = Clip::new(0, 0, canvas.0 as i32, canvas.1 as i32);
        let area = placed().map(|(_, r)| super::cursors::overlap(r, whole)).filter(|r| !r.is_empty()).reduce(super::union)?;
        let mut levels = vec![0u8; area.w as usize * area.h as usize];
        for (glyph, r) in placed() {
            let part = super::cursors::overlap(r, area);
            if part.is_empty() { continue; }
            for y in part.y..part.y + part.h {
                let from = ((y - r.y) * r.w + part.x - r.x) as usize;
                let to = ((y - area.y) * area.w + part.x - area.x) as usize;
                for (to, from) in levels[to..].iter_mut().zip(&glyph.levels[from..]).take(part.w as usize) {
                    // Letters that touch cover together what either leaves.
                    *to += (FULL - *to) * from / FULL;
                }
            }
        }
        Some((area, levels))
    }
}
/// What it takes to paint an area of the canvas as far as `levels` say, a part at a time where it is much. The
/// session gives each its gesture as it leaves.
pub fn ops(area: Clip, levels: &[u8], paint: Paint) -> Vec<DrawOp> {
    let width = area.w as usize;
    let (mut ops, mut rest) = (Vec::new(), vec![(0, area.h as usize)]);
    while let Some((from, to)) = rest.pop() {
        let coverage = coverage::pack(&levels[from * width..to * width]);
        if coverage.len() > coverage::MAX_BYTES && to - from > 1 {
            let middle = (from + to) / 2;
            rest.extend([(middle, to), (from, middle)]);
            continue;
        }
        ops.push(DrawOp::Letters {
            gesture: 0, texture: paint.texture, color: paint.color,
            x: area.x as i16, y: (area.y + from as i32) as i16, width: width as u16, height: (to - from) as u16, coverage: coverage.into(),
        });
    }
    ops
}
/// How many bytes of coverage they carry.
pub fn sent(ops: &[DrawOp]) -> usize { ops.iter().map(|op| if let DrawOp::Letters { coverage, .. } = op { coverage.len() } else { 0 }).sum() }
/// The letters drawn so far in one size, by their font and glyph.
pub type Glyphs = BTreeMap<(usize, u16), Option<Glyph>>;
