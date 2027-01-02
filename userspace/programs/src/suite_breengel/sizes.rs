//! The sizes category: each drawing call of libgfx on one pixel, on a small window, and on one wider than 4K, where every
//! pipeline that costs more than a copy is too much work for one draw and is cut into bands. The device takes each
//! call, and its pixels are the reference renderer's.

use crate::*;
use libgfx::{blit, font, shapes, smooth, surface::{Format, Rect, Surface}, ttf_font};
use libgfx_ref::{self as cpu, framebuf::FrameBuf};

const WINDOWS: [(usize, usize); 3] = [(1, 1), (800, 600), (4096, 2160)];
const LIMIT_MS: u64 = 9_000;
/// The largest outline drawn here. The device counts an outline's coverage for each pixel and each edge beside it, so
/// one as high as the largest window takes seconds.
const OUTLINE: i32 = 540;

fn cpu_color(c: Color) -> cpu::color::Color { cpu::color::Color::rgb(c.r, c.g, c.b) }

/// The rows of `surface`, in two halves: a readback of the largest window in one piece is, with what blending keeps
/// of it, more than a process may hold on a screen of 2560 by 1600.
fn read(surface: &Surface, w: usize, h: usize, pixels: &mut [u8]) -> Result<(), i64> {
    let high = h.div_ceil(2);
    for (n, rows) in pixels.chunks_mut(high * w * 4).enumerate() {
        surface.read_rect([0, n * high, w, rows.len() / (w * 4)], rows, w * 4)?;
    }
    Ok(())
}

struct Window { w: i32, h: i32, device: Surface, reference: FrameBuf, got: Vec<u8> }

impl Window {
    fn new(w: usize, h: usize) -> Result<Window, String> {
        Ok(Window {
            w: w as i32,
            h: h as i32,
            device: Surface::new(w, h, Format::BGRX).map_err(|e| format!("the target: {e}"))?,
            reference: FrameBuf::new(w, h, cpu::framebuf::Format::BGRX).map_err(|e| format!("the reference: {e:?}"))?,
            got: vec![0; w * h * 4],
        })
    }

    fn draw(&mut self, what: &str, f: impl FnOnce(&mut Surface)) -> Result<(), String> {
        self.device.clear(PAPER);
        f(&mut self.device);
        let named = |e: i64| format!("{what} at {} x {}: error {e}", self.w, self.h);
        self.device.wait().map_err(named)?;
        read(&self.device, self.w as usize, self.h as usize, &mut self.got).map_err(named)
    }

    fn both(&mut self, what: &str, f: impl FnOnce(&mut Surface), g: impl FnOnce(&mut FrameBuf)) -> Result<(), String> {
        self.draw(what, f)?;
        self.reference.clear(cpu_color(PAPER));
        g(&mut self.reference);
        let wide = self.w as usize;
        for (n, got) in self.got.chunks_exact(4).enumerate() {
            let want = self.reference.get_bgra(n % wide, n / wide);
            if got != want {
                return Err(format!("{what} at {} x {}: pixel ({}, {}) is {got:?}, not {want:?}", self.w, self.h, n % wide, n / wide));
            }
        }
        Ok(())
    }
}

fn shapes_of(win: &mut Window) -> Result<(), String> {
    let (w, h, ink) = (win.w, win.h, cpu_color(INK));
    let (x, y, r, wide) = (w / 2, h / 2, (w.min(h) - 1) / 2, w * 9 / 16);
    macro_rules! both { ($name:literal, $call:ident, $($arg:expr),*; $($more:expr),*) => {
        win.both($name, |fb| shapes::$call(fb, $($arg,)* INK $(, $more)*), |fb| cpu::shapes::$call(fb, $($arg,)* ink $(, $more)*))?
    } }
    both!("fill_rect", fill_rect, 0, 0, w, h;);
    both!("draw_line, down", draw_line, 0, 0, w - 1, h - 1;);
    both!("draw_line, up", draw_line, 0, h - 1, w - 1, 0;);
    both!("fill_circle", fill_circle, x, y, r;);
    both!("fill_circle, past the edges", fill_circle, x, y, wide;);
    both!("draw_circle, past the edges", draw_circle, x, y, wide;);
    both!("rounded_rect", rounded_rect, 0, 0, w, h, h / 2;);
    both!("shade", shade, 0, 0, w, h; 120);
    both!("shade_rounded", shade_rounded, 0, 0, w, h, 24, [0; 4]; 120);
    win.both("gradient_v", |fb| shapes::gradient_v(fb, 0, 0, w, h, INK, PAPER), |fb| cpu::shapes::gradient_v(fb, 0, 0, w, h, ink, cpu_color(PAPER)))?;
    // The smooth shapes have no reference. A disc is the color inside and the paper outside.
    let side = w.min(h).min(OUTLINE);
    win.draw("smooth::disc", |fb| smooth::disc(fb, 0, 0, side, INK))?;
    let at = |x: i32, y: i32| &win.got[(y * w + x) as usize * 4..][..3];
    if side > 1 && (at(side / 2, side / 2) != [INK.b, INK.g, INK.r] || at(0, 0) != [PAPER.b, PAPER.g, PAPER.r]) {
        return Err(format!("smooth::disc at {w} x {h} has {:?} in the middle and {:?} in the corner", at(side / 2, side / 2), at(0, 0)));
    }
    Ok(())
}

/// A picture with transparent, opaque, and half transparent pixels, on the device and for the reference.
fn picture(w: usize, h: usize) -> Result<(Surface, FrameBuf), String> {
    let mut device = Surface::new(w, h, Format::BGRA_PREMULTIPLIED).map_err(|e| format!("the picture: {e}"))?;
    let (w32, h32) = (w as i32, h as i32);
    shapes::shade(&mut device, 0, 0, w32, h32, INK, 120);
    let step = (w32 / 16).max(1);
    let stripes: Vec<Rect> = (0..16).map(|n| Rect::new(n * step, n * h32 / 16, step / 2 + 1, h32)).collect();
    shapes::fill_rects(&mut device, &stripes[..8], PAPER);
    shapes::clear_rects(&mut device, &stripes[8..]);
    let mut bytes = vec![0; w * h * 4];
    device.wait().and_then(|()| read(&device, w, h, &mut bytes)).map_err(|e| format!("the picture: error {e}"))?;
    let mut reference = FrameBuf::new(w, h, cpu::framebuf::Format::BGRA_PREMULTIPLIED).map_err(|e| format!("the picture: {e:?}"))?;
    for (y, row) in bytes.chunks_exact(w * 4).enumerate() {
        reference.copy_row_from(0, y, row, w * 4);
    }
    Ok((device, reference))
}

fn pictures_of(win: &mut Window) -> Result<(), String> {
    let (w, h) = (win.w, win.h);
    {
        let (device, reference) = picture(w as usize, h as usize)?;
        win.both("blit", |fb| blit::blit(fb, &device, 0, 0), |fb| cpu::blit::blit(fb, &reference, 0, 0))?;
        win.both("blit_over", |fb| blit::blit_over(fb, &device, 0, 0), |fb| cpu::blit::blit_over(fb, &reference, 0, 0))?;
        win.both("blit_straight", |fb| blit::blit_straight(fb, &device, 0, 0), |fb| cpu::blit::blit_straight(fb, &reference, 0, 0))?;
        // Shrunk to one pixel, a picture is its mean. A large one goes there in two steps, which each round.
        let mut sum = [0u64; 3];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = reference.get_bgra(x, y);
                for (s, v) in sum.iter_mut().zip(p) { *s += u64::from(v); }
            }
        }
        let mean = sum.map(|s| (s as f64 / (f64::from(w) * f64::from(h))).round() as i32);
        win.draw("blit_stretched, to a pixel", |fb| blit::blit_stretched(fb, &device, Rect::new(0, 0, 1, 1), Rect::new(0, 0, w, h)))?;
        if (0..3).any(|k| (i32::from(win.got[k]) - mean[k]).abs() > 1) {
            return Err(format!("blit_stretched of {w} x {h} to a pixel is {:?}, and its mean {mean:?}", &win.got[..3]));
        }
    }
    let (device, reference) = picture((w as usize).div_ceil(2), (h as usize).div_ceil(2))?;
    win.both("blit_scaled", |fb| blit::blit_scaled(fb, &device, 0, 0, 2), |fb| cpu::blit::blit_scaled(fb, &reference, 0, 0, 2))
}

fn text_of(win: &mut Window) -> Result<(), String> {
    let (w, h, ink) = (win.w, win.h, cpu_color(INK));
    let scale = (w / 5).max(1) as usize;
    win.both("font::draw_char", |fb| font::draw_char(fb, b'M', 0, 0, INK, scale), |fb| cpu::font::draw_char(fb, b'M', 0, 0, ink, scale))?;
    let file = std::fs::read("/usr/share/fonts/DejaVuSans.ttf").map_err(|e| e.to_string())?;
    let mut device = ttf_font::CachedFont::with_default_cache(ttf_font::Font::parse(&file).map_err(|e| format!("{e:?}"))?);
    let mut reference = cpu::ttf_font::CachedFont::new(cpu::ttf_font::Font::parse(&file).map_err(|e| format!("{e:?}"))?, 256);
    let size = (h as f32 * 0.9).clamp(12.0, OUTLINE as f32);
    win.both("ttf_font::draw_text", |fb| { ttf_font::draw_text(fb, &mut device, "MW&@", 0, 0, size, INK); },
        |fb| { cpu::ttf_font::draw_text(fb, &mut reference, "MW&@", 0, 0, size, ink); })
}

fn at_sizes(draw: fn(&mut Window) -> Result<(), String>) -> CaseResult {
    for (w, h) in WINDOWS {
        // A process of its own gives back what a size took before the next one begins.
        step("7", isolated(&format!("{w} x {h}"), LIMIT_MS, || draw(&mut Window::new(w, h)?)))?;
    }
    Ok(())
}

pub(crate) const SIZES: &[breenix_suite::suite::Case] = &[
    breenix_suite::suite::case("shapes", "Every shape gives the reference renderer's pixels on one pixel, on a small window, and on one wider than 4K", || at_sizes(shapes_of)),
    breenix_suite::suite::case("pictures", "Every way to draw a picture gives the reference renderer's pixels on one pixel, on a small window, and on one wider than 4K", || at_sizes(pictures_of)),
    breenix_suite::suite::case("text", "Text gives the reference renderer's pixels on one pixel, on a small window, and on one wider than 4K", || at_sizes(text_of)),
];
