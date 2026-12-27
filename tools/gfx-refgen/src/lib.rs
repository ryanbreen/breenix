//! Host reference rendering for widgets and icons on the CPU raster.
//! The aliases bind the included libbui and libicon sources to the reference surface.
extern crate alloc;
#[cfg(test)]
extern crate self as breengel;
extern crate self as libbui;
extern crate self as libgfx;
pub use libgfx_ref::{bitmap_font, color, font, shapes, ttf_font};

pub mod surface {
    pub use libgfx_ref::framebuf::Rect;
    use libgfx_ref::framebuf::{Format, FrameBuf};
    /// A CPU reference target with the same logical scale as the guest surface.
    pub struct Surface {
        frame: FrameBuf,
        scale: u32,
    }
    impl Surface {
        pub fn new(scale: u32) -> Self {
            assert!((1..=2).contains(&scale));
            Self {
                frame: FrameBuf::new(640 * scale as usize, 400 * scale as usize, Format::BGRX)
                    .unwrap(),
                scale,
            }
        }
        pub fn ui_scale(&self) -> u32 {
            self.scale
        }
        pub fn from_frame(frame: FrameBuf) -> Self {
            Self { frame, scale: 1 }
        }
        /// A `width` x `height` device-pixel target that draws logical geometry at `scale`,
        /// as a BreenGL widget case's surface does.
        pub fn sized(width: usize, height: usize, scale: u32) -> Self {
            assert!((1..=2).contains(&scale));
            Self { frame: FrameBuf::new(width, height, Format::BGRX).unwrap(), scale }
        }
        pub fn into_frame(self) -> FrameBuf {
            self.frame
        }
        pub fn width(&self) -> usize {
            self.frame.width
        }
        pub fn height(&self) -> usize {
            self.frame.height
        }
        pub fn batch(&mut self, draw: impl FnOnce(&mut Self)) {
            // The CPU raster draws each shape immediately.
            draw(self);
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
/// An uploaded picture as libgfx::blit draws one. No reference has any.
pub mod blit {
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
    pub fn blit(fb: &mut crate::surface::Surface, from: &Texture, x: i32, y: i32) {
        libgfx_ref::blit::blit(fb, &from.0, x, y);
    }
}

/// libgfx's anti-aliased shapes. The CPU raster lacks them. Pill tabs use them, and a
/// reference that drew one would stop here.
pub mod smooth {
    use crate::{color::Color, surface::Surface};
    #[allow(clippy::too_many_arguments)]
    pub fn rounded_rect(_: &mut Surface, _: i32, _: i32, _: i32, _: i32, _: i32, _: Color) {
        panic!("the CPU raster draws no anti-aliased rounded rectangle");
    }
    /// Two crossed strokes (menus' check marks and scroll arrows): libgfx::smooth's outline,
    /// through the reference rasterizer, blended inside the clip.
    pub fn cross(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, color: Color) {
        if side <= 0 {
            return;
        }
        let h = weight as f32 * 0.353_553_4;
        let (a, b) = (h, side as f32 - h);
        let mut segments = Vec::new();
        for polygon in [
            [[a + h, a - h], [b + h, b - h], [b - h, b + h], [a - h, a + h]],
            [[b + h, a + h], [a + h, b + h], [a - h, b - h], [b - h, a - h]],
        ] {
            for (i, p) in polygon.iter().enumerate() {
                let q = polygon[(i + 1) % polygon.len()];
                segments.push(libgfx_ref::outline::LineSegment { x0: p[0], y0: p[1], x1: q[0], y1: q[1] });
            }
        }
        let side = side as usize;
        let image = libgfx_ref::rasterizer::rasterize(&segments, side, side, 0, 0).expect("cross raster");
        let clip = fb.clip();
        for row in 0..side {
            for col in 0..side {
                let (px, py) = (x + col as i32, y + row as i32);
                let cover = image.coverage[row * side + col];
                if cover == 0 || px < clip.x || py < clip.y || px >= clip.x + clip.w || py >= clip.y + clip.h {
                    continue;
                }
                let under = fb.get_pixel(px as usize, py as usize);
                fb.put_pixel(px as usize, py as usize, color.blend(under, cover));
            }
        }
    }
    /// A modifier key's symbol: libgfx::smooth's outline, through the reference rasterizer
    /// and coverage blend that model the GPU's glyph path.
    pub fn symbol(fb: &mut Surface, x: i32, y: i32, side: i32, weight: i32, symbol: crate::symbols::Symbol, color: Color) {
        if side <= 0 {
            return;
        }
        let mut segments = Vec::new();
        for polygon in crate::symbols::outline(symbol, side as f32, weight as f32) {
            for (i, a) in polygon.iter().enumerate() {
                let b = polygon[(i + 1) % polygon.len()];
                segments.push(libgfx_ref::outline::LineSegment { x0: a[0], y0: a[1], x1: b[0], y1: b[1] });
            }
        }
        let side = side as usize;
        let image = libgfx_ref::rasterizer::rasterize(&segments, side, side, 0, 0).expect("symbol raster");
        libgfx_ref::ttf_font::blit_coverage(fb, &image, x as i64, y as i64, color);
    }
    /// libgfx::smooth::outline on the CPU: the contours filled by the nonzero rule, each
    /// pixel covered by the share of its 8 by 8 sample points inside, over what is there.
    #[allow(clippy::too_many_arguments)]
    pub fn outline(fb: &mut Surface, _key: u64, x: i32, y: i32, w: i32, h: i32,
        contours: impl FnOnce() -> Vec<Vec<[f32; 2]>>, color: Color) {
        let contours = contours();
        let winding = |px: f32, py: f32| {
            let mut n = 0i32;
            for c in &contours {
                for i in 0..c.len() {
                    let ([ax, ay], [bx, by]) = (c[i], c[(i + 1) % c.len()]);
                    if (ay <= py) != (by <= py) {
                        let cross = (bx - ax) * (py - ay) - (px - ax) * (by - ay);
                        n += if by > ay { (cross > 0.0) as i32 } else { -((cross < 0.0) as i32) };
                    }
                }
            }
            n != 0
        };
        let clip = fb.clip();
        for py in 0..h {
            for px in 0..w {
                let (sx, sy) = (x + px, y + py);
                if sx < clip.x || sy < clip.y || sx >= clip.x + clip.w || sy >= clip.y + clip.h
                    || sx < 0 || sy < 0 || sx as usize >= fb.width() || sy as usize >= fb.height() {
                    continue;
                }
                let mut hits = 0u32;
                for j in 0..8 {
                    for i in 0..8 {
                        hits += winding(px as f32 + (i as f32 + 0.5) / 8.0, py as f32 + (j as f32 + 0.5) / 8.0) as u32;
                    }
                }
                if hits == 0 {
                    continue;
                }
                let a = hits * 255 / 64;
                let u = fb.get_pixel(sx as usize, sy as usize);
                let mix = |c: u8, b: u8| ((c as u32 * a + b as u32 * (255 - a) + 127) / 255) as u8;
                fb.put_pixel(sx as usize, sy as usize, Color::rgb(mix(color.r, u.r), mix(color.g, u.g), mix(color.b, u.b)));
            }
        }
    }
}
#[path = "../../../libs/libgfx/src/symbols.rs"]
pub mod symbols;
#[path = "../../../libs/libbui/src/pointer.rs"]
pub mod pointer;
#[path = "../../../libs/libbui/src/clipboard.rs"]
pub mod clipboard;
#[path = "../../../libs/libbui/src/clock.rs"]
pub mod clock;
#[path = "../../../libs/libbui/src/drawing.rs"]
pub mod drawing;
#[path = "../../../libs/libbui/src/focus.rs"]
pub mod focus;
#[path = "../../../libs/libbui/src/input.rs"]
pub mod input;
#[path = "../../../libs/libbui/src/layout.rs"]
pub mod layout;
#[path = "../../../libs/libbui/src/rect.rs"]
pub mod rect;
#[path = "../../../libs/libbui/src/secret_field.rs"]
pub mod secret_field;
#[path = "../../../libs/libbui/src/shortcut.rs"]
pub mod shortcut;
#[path = "../../../libs/libbui/src/text.rs"]
pub mod text;
#[path = "../../../libs/libbui/src/theme.rs"]
pub mod theme;
#[path = "../../../libs/libbui/src/tree.rs"]
pub mod tree;
#[path = "../../../libs/libbui/src/widget/mod.rs"]
pub mod widget;
#[path = "../../../libs/libicon/src/easing.rs"]
pub mod easing;
#[path = "../../../libs/libicon/src/icon.rs"]
pub mod icon;
#[path = "../../../libs/libicon/src/icons/mod.rs"]
pub mod icons;
#[path = "../../../libs/libicon/src/particles.rs"]
pub mod particles;
#[path = "../../../libs/libicon/src/physics.rs"]
pub mod physics;
pub use input::{InputState, Key, KeyInput, WidgetEvent};
pub use rect::Rect;
pub use theme::Theme;
#[path = "../../../userspace/programs/src/uitest_suite/proof_app_tree.rs"]
pub mod app_tree;
#[path = "../../../userspace/programs/src/uitest_widget_layout.rs"]
pub mod uitest_widget_layout;
pub mod widget_references;
#[path = "../../../userspace/programs/src/uitest_widgets.rs"]
pub mod widgets;

#[cfg(test)]
mod ui_wm_scenarios;
