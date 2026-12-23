//! The splash's badge and wordmark for the login screen, from the splash's own artwork
//! (`libs/breenix-logo`). Its rasterizer writes pixels in memory; the login screen draws them
//! as rectangles of one colour.
use crate::view::{MARK_H, MARK_W};
use breenix_logo::{render, Frame, Milestone, PixelFormat, Surface, BACKGROUND};
use libgfx::color::Color;

/// The mark at `k` device pixels to the logical unit: rectangles (`x, y, w, h`) that cover each
/// pixel that is not the splash's field. Equal runs of pixels on rows that follow each other
/// share a rectangle.
pub fn rectangles(k: u16) -> Vec<([i32; 4], Color)> {
    let (w, h) = (MARK_W as usize * usize::from(k), MARK_H as usize * usize::from(k));
    let field = [BACKGROUND.0, BACKGROUND.1, BACKGROUND.2];
    let mut pixels = field.repeat(w * h);
    // Its progress bar lies below the rows kept here.
    let frame = Frame { cursor_visible: true, completed: 0, total: 0, milestones: [Milestone::Pending; 6] };
    let drawn = Surface::new(&mut pixels, w, h, w * 3, PixelFormat::Rgb).and_then(|mut s| render(&mut s, (0, 0), k, &frame));
    if drawn.is_err() {
        return Vec::new();
    }
    let mut done: Vec<([i32; 4], Color)> = Vec::new();
    // The rectangles that reach the row above, which a run on this row may extend.
    let mut open: Vec<usize> = Vec::new();
    for (y, row) in pixels.chunks_exact(w * 3).enumerate() {
        let mut next = Vec::new();
        let mut x = 0;
        for run in row.chunks_exact(3).collect::<Vec<_>>().chunk_by(|a, b| a == b) {
            let (at, wide, rgb) = (x as i32, run.len() as i32, run[0]);
            x += run.len();
            if rgb == field {
                continue;
            }
            let color = Color::rgb(rgb[0], rgb[1], rgb[2]);
            let above = open.iter().copied().find(|&i| (done[i].0[0], done[i].0[2], done[i].1) == (at, wide, color));
            next.push(above.unwrap_or(done.len()));
            match above {
                Some(i) => done[i].0[3] += 1,
                None => done.push(([at, y as i32, wide, 1], color)),
            }
        }
        open = next;
    }
    done
}
