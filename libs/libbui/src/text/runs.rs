use super::ScaledText;
use crate::Theme;
use alloc::vec::Vec;
use libgfx::{bitmap_font, color::Color, surface::{Rect, Surface}, ttf_font::{self, CachedFont, TextRun}};

/// A frame's text for an app that lays out in device pixels: strings gathered while its shapes
/// are drawn, then drawn over them together in the app's own font (Terminal's and the log's
/// fixed-width one, say), so that their glyphs share draws. The strings must not overlap.
#[derive(Default)]
pub struct Runs {
    runs: Vec<Run>,
    bound: Option<[i32; 4]>,
}

struct Run { text: Vec<u8>, x: i32, y: i32, font: ScaledText, color: Color, clip: [i32; 4] }

/// The overlap of two device rectangles, with a width or height of 0 when they do not meet.
fn intersect(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let (x0, y0) = (a[0].max(b[0]), a[1].max(b[1]));
    let (x1, y1) = ((a[0] + a[2]).min(b[0] + b[2]), (a[1] + a[3]).min(b[1] + b[3]));
    [x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)]
}

impl Runs {
    /// Clip what is pushed from here on to `bound` as well: a scrolled column's viewport.
    pub fn set_bound(&mut self, bound: Option<[i32; 4]>) {
        self.bound = bound;
    }

    /// Add `text` in `font`'s size with its top left at device (`x`, `y`), clipped to `clip`.
    pub fn push(&mut self, text: impl Into<Vec<u8>>, x: i32, y: i32, font: &ScaledText, color: Color, clip: [i32; 4]) {
        let clip = self.bound.map_or(clip, |b| intersect(clip, b));
        self.runs.push(Run { text: text.into(), x, y, font: *font, color, clip });
    }

    /// `push` in the look's title weight: struck twice a device pixel apart at scale 2 when the
    /// look's titles are medium.
    pub fn push_medium(&mut self, text: &str, x: i32, y: i32, font: &ScaledText, color: Color, clip: [i32; 4]) {
        self.push(text, x, y, font, color, clip);
        if Theme::active().text.medium && font.scale >= 2 {
            self.push(text, x + 1, y, font, color, clip);
        }
    }

    /// Draw the strings in `font`, or without one in the bitmap font.
    pub fn draw(self, fb: &mut Surface, font: Option<&mut CachedFont>) {
        let rect = |c: [i32; 4]| Rect::new(c[0], c[1], c[2], c[3]);
        if let Some(font) = font {
            let runs: Vec<TextRun<'_>> = self.runs.iter()
                .map(|r| TextRun { bytes: &r.text, x: r.x, y: r.y, size: r.font.size, fg: r.color, clip: rect(r.clip) })
                .collect();
            ttf_font::draw_runs(fb, font, &runs);
        } else {
            for r in &self.runs {
                fb.push_clip(rect(r.clip));
                bitmap_font::draw_text_at(fb, &r.text, r.x.max(0) as usize, r.y.max(0) as usize, r.color, r.font.raster);
                fb.pop_clip();
            }
        }
    }
}
