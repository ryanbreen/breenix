//! The Widget Gallery's own page and layout code, the launcher's, and libbui's widgets, drawn on the CPU
//! reference raster. libgfx's anti-aliased shapes, which the reference raster lacks, are
//! drawn here by 8 by 8 supersampling of the same outlines. The apps whose windows draw
//! through libbui alone (System Check, Font Picker, Log Viewer, Terminal, and the animated demos) are here
//! too.
extern crate alloc;
extern crate self as libbui;
extern crate self as libgfx;
pub use libgfx_ref::{bitmap_font, color, font, shapes};

pub mod ttf_font {
    pub use libgfx_ref::ttf_font::*;
    use crate::{color::Color, surface::Surface};
    /// A character of a terminal's grid, at its cell's corner.
    pub struct CellGlyph {
        pub ch: char,
        pub x: i32,
        pub y: i32,
        pub fg: Color,
    }
    /// Draw each character inside its cell, as libgfx does in one batch.
    pub fn draw_cells(fb: &mut Surface, font: &mut CachedFont, cells: &[CellGlyph], size: f32, cell_w: usize, cell_h: usize) {
        for cell in cells {
            fb.push_clip(crate::surface::Rect::new(cell.x, cell.y, cell_w as i32, cell_h as i32));
            draw_char(fb, font, cell.ch, cell.x, cell.y, size, cell.fg);
            fb.pop_clip();
        }
    }
    /// The same leaning to the right, a row of pixels at a time, where libgfx slants the outline.
    pub fn draw_cells_slanted(fb: &mut Surface, font: &mut CachedFont, cells: &[CellGlyph], size: f32, cell_w: usize, cell_h: usize) {
        for cell in cells {
            for row in 0..cell_h as i32 {
                let lean = ((cell_h as i32 * 3 / 5 - row) as f32 * 0.2).round() as i32;
                fb.push_clip(crate::surface::Rect::new(cell.x, cell.y + row, cell_w as i32, 1));
                draw_char(fb, font, cell.ch, cell.x + lean, cell.y, size, cell.fg);
                fb.pop_clip();
            }
        }
    }
}

pub mod surface {
    pub use libgfx_ref::framebuf::Rect;
    use crate::color::Color;
    use libgfx_ref::framebuf::{FrameBuf, SurfaceError};
    pub use libgfx_ref::framebuf::Format;
    /// A CPU target `scale` device pixels to the logical unit, as a window's surface is.
    pub struct Surface {
        frame: FrameBuf,
        scale: u32,
    }
    impl Surface {
        /// A target in device pixels, clear.
        pub fn new(width: usize, height: usize, format: Format) -> Result<Self, SurfaceError> {
            FrameBuf::new(width, height, format).map(|frame| Self { frame, scale: 1 })
        }
        /// The CPU has no device to fail.
        pub fn error(&self) -> Option<i32> {
            None
        }
        /// A logical `w` by `h` target at `scale`.
        pub fn logical(w: i32, h: i32, scale: u32) -> Self {
            assert!((1..=2).contains(&scale));
            let frame = FrameBuf::new(w as usize * scale as usize, h as usize * scale as usize, Format::BGRX).unwrap();
            Self { frame, scale }
        }
        pub fn ui_scale(&self) -> u32 {
            self.scale
        }
        pub fn width(&self) -> usize {
            self.frame.width
        }
        pub fn height(&self) -> usize {
            self.frame.height
        }
        pub fn batch(&mut self, draw: impl FnOnce(&mut Self)) {
            draw(self);
        }
        /// Mix `c` over a device pixel at `coverage` of 255, inside the clip.
        pub fn blend(&mut self, x: i32, y: i32, c: Color, coverage: u32) {
            let r = self.frame.clip();
            if coverage == 0 || x < r.x || y < r.y || x >= r.x + r.w || y >= r.y + r.h {
                return;
            }
            if x < 0 || y < 0 || x as usize >= self.width() || y as usize >= self.height() {
                return;
            }
            let u = self.frame.get_pixel(x as usize, y as usize);
            let mix = |a: u8, b: u8| ((a as u32 * coverage + b as u32 * (255 - coverage) + 127) / 255) as u8;
            self.frame.put_pixel(x as usize, y as usize, Color::rgb(mix(c.r, u.r), mix(c.g, u.g), mix(c.b, u.b)));
        }
    }
    impl std::ops::Deref for Surface {
        type Target = FrameBuf;
        fn deref(&self) -> &FrameBuf {
            &self.frame
        }
    }
    impl std::ops::DerefMut for Surface {
        fn deref_mut(&mut self) -> &mut FrameBuf {
            &mut self.frame
        }
    }
}

/// libgfx::blit's parts, one pixel at a time.
pub mod blit {
    use crate::surface::{Rect, Surface};
    use libgfx_ref::framebuf::FrameBuf;
    pub trait Source {
        fn width(&self) -> usize;
        fn height(&self) -> usize;
    }
    pub struct Texture(pub FrameBuf);
    impl Source for Texture {
        fn width(&self) -> usize {
            self.0.width
        }
        fn height(&self) -> usize {
            self.0.height
        }
    }
    pub fn blit(fb: &mut Surface, from: &Texture, x: i32, y: i32) {
        libgfx_ref::blit::blit(fb, &from.0, x, y);
    }
    fn parts(fb: &mut Surface, from: &Surface, parts: &[(Rect, (i32, i32))], mix: impl Fn([u8; 4], [u8; 4]) -> [u8; 4]) {
        for &(place, (sx, sy)) in parts {
            for (x, y) in (0..place.h).flat_map(|y| (0..place.w).map(move |x| (x, y))) {
                let [Ok(dx), Ok(dy)] = [place.x + x, place.y + y].map(usize::try_from) else { continue };
                let one = mix(from.get_bgra((sx + x) as usize, (sy + y) as usize), fb.get_bgra(dx, dy));
                fb.put_bgra(dx, dy, one);
            }
        }
    }
    pub fn blit_parts(fb: &mut Surface, from: &Surface, places: &[(Rect, (i32, i32))], n: i32) {
        assert_eq!(n, 1, "no scene here scales");
        parts(fb, from, places, |s, _| s);
    }
    pub fn blit_over_parts(fb: &mut Surface, from: &Surface, places: &[(Rect, (i32, i32))]) {
        parts(fb, from, places, |s, u| core::array::from_fn(|k| s[k] + ((u[k] as u32 * (255 - s[3] as u32) + 127) / 255) as u8));
    }
}

/// libgfx::smooth's rounded rectangle, by supersampling its corners.
pub mod smooth {
    use crate::{color::Color, surface::Surface};
    const N: i32 = 8;
    fn cover(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, color: Color, inside: impl Fn(f32, f32) -> bool) {
        for py in 0..h {
            for px in 0..w {
                let mut hits = 0;
                for j in 0..N {
                    for i in 0..N {
                        hits += inside(px as f32 + (i as f32 + 0.5) / N as f32, py as f32 + (j as f32 + 0.5) / N as f32) as i32;
                    }
                }
                fb.blend(x + px, y + py, color, (hits * 255 / (N * N)) as u32);
            }
        }
    }
    pub fn rounded_rect(fb: &mut Surface, x: i32, y: i32, w: i32, h: i32, r: i32, color: Color) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = r.min(w / 2).min(h / 2).max(0);
        crate::shapes::fill_rect(fb, x, y + r, w, h - 2 * r, color);
        crate::shapes::fill_rect(fb, x + r, y, w - 2 * r, r, color);
        crate::shapes::fill_rect(fb, x + r, y + h - r, w - 2 * r, r, color);
        let f = r as f32;
        for (cx, cy, ox, oy) in [(x, y, f, f), (x + w - r, y, 0.0, f), (x, y + h - r, f, 0.0), (x + w - r, y + h - r, 0.0, 0.0)] {
            cover(fb, cx, cy, r, r, color, |a, b| (a - ox).powi(2) + (b - oy).powi(2) <= f * f);
        }
    }
    /// A disc `d` device pixels across.
    pub fn disc(fb: &mut Surface, x: i32, y: i32, d: i32, color: Color) {
        let r = d as f32 / 2.0;
        cover(fb, x, y, d, d, color, |a, b| (a - r).powi(2) + (b - r).powi(2) <= r * r);
    }
    /// Two strokes `weight` wide from corner to corner of the `side` square (menus' check marks
    /// and scroll arrows).
    pub fn cross(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, color: Color) {
        let (s, w) = (side as f32, weight as f32 / 2.0);
        let h = weight as f32 * 0.353_553_4;
        cover(fb, x, y, side, side, color, |a, b| {
            let one = (a - b).abs() * 0.707_106_8 <= w && a + b >= 2.0 * h && a + b <= 2.0 * (s - h);
            let two = (a + b - s).abs() * 0.707_106_8 <= w && (a - b).abs() <= s - 2.0 * h;
            one || two
        });
    }
    /// A modifier key's symbol (a menu's shortcuts), its outline filled by the nonzero rule.
    pub fn symbol(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, symbol: crate::symbols::Symbol, color: Color) {
        if side <= 0 {
            return;
        }
        outline(fb, 0, x, y, side, side, || crate::symbols::outline(symbol, side as f32, weight as f32), color);
    }
    /// Closed contours filled by the nonzero rule (a contour wound the other way cuts a hole).
    pub fn outline(fb: &mut Surface, _key: u64, x: i32, y: i32, w: i32, h: i32,
        contours: impl FnOnce() -> Vec<Vec<[f32; 2]>>, color: Color) {
        let contours: Vec<Vec<[f32; 2]>> = contours().into_iter().filter(|c| c.len() > 2).collect();
        cover(fb, x, y, w, h, color, |px, py| {
            let mut winding = 0;
            for c in &contours {
                for (i, &[ax, ay]) in c.iter().enumerate() {
                    let [bx, by] = c[(i + 1) % c.len()];
                    let side = (bx - ax) * (py - ay) - (px - ax) * (by - ay);
                    if ay <= py && by > py && side > 0.0 {
                        winding += 1;
                    } else if ay > py && by <= py && side < 0.0 {
                        winding -= 1;
                    }
                }
            }
            winding != 0
        });
    }
}

#[path = "../../../../libs/libgfx/src/symbols.rs"]
pub mod symbols;
#[path = "../../../../libs/libbui/src/drag.rs"]
pub mod drag;
#[path = "../../../../libs/libbui/src/clipboard.rs"]
pub mod clipboard;
#[path = "../../../../libs/libbui/src/clock.rs"]
pub mod clock;
#[path = "../../../../libs/libbui/src/pointer.rs"]
pub mod pointer;
#[path = "../../../../libs/libbui/src/drawing.rs"]
pub mod drawing;
#[path = "../../../../libs/libbui/src/focus.rs"]
pub mod focus;
#[path = "../../../../libs/libbui/src/input.rs"]
pub mod input;
#[path = "../../../../libs/libbui/src/layout.rs"]
pub mod layout;
#[path = "../../../../libs/libbui/src/rect.rs"]
pub mod rect;
#[path = "../../../../libs/libbui/src/secret_field.rs"]
pub mod secret_field;
#[path = "../../../../libs/libbui/src/shortcut.rs"]
pub mod shortcut;
#[path = "../../../../libs/libbui/src/text.rs"]
pub mod text;
#[path = "../../../../libs/libbui/src/theme.rs"]
pub mod theme;
#[path = "../../../../libs/libbui/src/tree.rs"]
pub mod tree;
#[path = "../../../../libs/libbui/src/widget/mod.rs"]
pub mod widget;
pub use input::{InputState, Key, KeyInput, WidgetEvent};
pub use rect::Rect;
pub use theme::Theme;

#[path = "../../../../userspace/programs/src/bgallery/app.rs"]
pub mod app;
#[path = "../../../../userspace/programs/src/bgallery/page.rs"]
pub mod page;
#[path = "../../../../userspace/programs/src/bgallery/pages/mod.rs"]
pub mod pages;

/// System Check's window.
#[path = "../../../../userspace/programs/src/bcheck"]
pub mod bcheck {
    pub mod catalog;
    pub mod node;
    pub mod readback;
    pub mod view;
}
/// Font Picker's window.
#[path = "../../../../userspace/programs/src/bfontpicker"]
pub mod bfontpicker {
    mod node;
    pub mod view;
}
/// Log Viewer's window.
#[path = "../../../../userspace/programs/src/blog"]
pub mod blog {
    pub mod layout;
    pub mod node;
    pub mod screen;
    pub mod tail;
    pub mod view;
}
/// Terminal's window.
#[path = "../../../../userspace/programs/src/bterm"]
pub mod bterm {
    pub mod cells;
    pub mod grid;
    pub mod keys;
    pub mod paint;
    pub mod readback;
    pub mod screen;
    pub mod selection;
    pub mod shortcuts;
    pub mod terminal_node;
}
/// The animated demos.
#[path = "../../../../userspace/programs/src/demos/scene.rs"]
pub mod scene;
#[path = "../../../../userspace/programs/src/demos/status.rs"]
pub mod status;
#[path = "../../../../userspace/programs/src/bounce"]
pub mod bounce {
    #[path = "scene.rs"]
    pub mod balls;
    pub mod fps;
    pub mod sim;
}
#[path = "../../../../userspace/programs/src/particles"]
pub mod particles {
    #[path = "scene.rs"]
    pub mod cloud;
    pub mod sim;
}
#[path = "../../../../userspace/programs/src/confetti/scene.rs"]
pub mod confetti;
#[path = "../../../../userspace/programs/src/demo/scene.rs"]
pub mod demo;
#[path = "../../../../userspace/programs/src/rectangles/scene.rs"]
pub mod rectangles;
/// The launcher's panel, as `/usr/bin/blauncher` draws it.
#[path = "."]
pub mod launcher {
    #[path = "../../../../userspace/programs/src/blauncher/catalog.rs"]
    pub mod catalog;
    #[path = "../../../../userspace/programs/src/blauncher/layout.rs"]
    pub mod layout;
    #[path = "../../../../userspace/programs/src/blauncher/node.rs"]
    mod node;
    #[path = "../../../../userspace/programs/src/blauncher/view.rs"]
    pub mod view;
}

/// The gallery's window at `scale`, drawn.
pub fn draw(gallery: &app::Gallery, scale: u32) -> surface::Surface {
    let (w, h) = gallery.size();
    let mut fb = surface::Surface::logical(w, h, scale);
    gallery.draw(&mut fb);
    fb
}

/// A surface as a PNG file's bytes.
pub fn png(fb: &surface::Surface) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(fb.width() * fb.height() * 4);
    for y in 0..fb.height() {
        for x in 0..fb.width() {
            let c = fb.get_pixel(x, y);
            pixels.extend_from_slice(&[c.b, c.g, c.r, 255]);
        }
    }
    let image = libimg::png::Image { width: fb.width() as u32, height: fb.height() as u32, pixels };
    libimg_encode::encode(&image).expect("PNG encoding")
}
