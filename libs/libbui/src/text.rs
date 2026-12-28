//! Text for the widgets, and for an app that wants its words to match them.
//!
//! ```text
//! text::set_font(font, size)                             // breengel calls it: the desktop's display font
//! text::fit(text, width, size, theme) -> Cow<str>        // shortened with an ellipsis
//! text::wrap(text, width, size, theme) -> Vec<String>    // broken into lines
//! text::draw_in(fb, text, &rect, Align::Left, size, color, theme) // one line that stays in its box
//! text::em(size), text::text_width_at(..), text::line_height_at(..) // for layout
//! ```
//!
//! Sizes are the look's (`theme.text`), in logical units; the size the user chose scales them.
//! Until `set_font`, and for a character the user's font lacks, text is the pinned DejaVu Sans.
//! A font change reaches text at its next measure and draw; a widget that keeps measurements
//! (a menu bar, a dialog, a picker) is laid out again by its app on `Event::FontChanged`.
// The host reference renderer also loads this module by path.
#[path = "text/metrics.rs"]
mod metrics;
pub use metrics::ScaledText;
#[path = "text/runs.rs"]
mod runs;
pub use runs::Runs;

use alloc::{borrow::Cow, format, string::String, vec::Vec};
use libgfx::{bitmap_font, color::Color, surface::Surface, ttf_font::{self, CachedFont, Font}};
use crate::{rect::Rect, theme::Theme};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

// The pinned font is immutable input data; only its outlines/crossings reach the GPU.
const SANS: &[u8] = include_bytes!("../../../fonts/DejaVuSans.ttf");
/// The pinned font's ascender and capital height, in ems.
const ASCENT: f32 = 1901.0 / 2048.0;
const CAPS: f32 = 1493.0 / 2048.0;

/// The configured display size at which text has the look's own sizes (`/etc/fonts.conf` ships
/// it), and how far another size may scale them: past these, lines leave the look's rows.
const PLAIN_SIZE: f32 = 14.0;
const SCALES: (f32, f32) = (0.85, 1.25);
/// The scale in use, as `f32` bits.
static SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

/// The user's font, and the height of its capitals in ems.
struct UserFont { font: CachedFont, caps: f32 }
struct Fonts { user: Option<UserFont>, pinned: Option<CachedFont> }

impl UserFont {
    fn new(font: CachedFont) -> Self {
        let face = font.font();
        let caps = match (face.glyph_index('H'), face.units_per_em()) {
            (0, _) => CAPS,
            (h, upem) => face.glyph_metrics(h).map_or(CAPS, |m| m.y_max as f32 / upem as f32),
        };
        Self { font, caps: if (0.4..=1.0).contains(&caps) { caps } else { CAPS } }
    }
    /// How far below the pinned font's place this font's text starts, in ems, so that its
    /// capitals have the same middle whatever ascender the font declares.
    fn drop(&self, size: f32) -> f32 {
        (ASCENT - CAPS / 2.0 + self.caps / 2.0) * size - self.font.metrics(size).ascender
    }
}

fn round(v: f32) -> i32 { if v < 0.0 { -((0.5 - v) as i32) } else { (v + 0.5) as i32 } }

impl Fonts {
    const fn new() -> Self { Self { user: None, pinned: None } }
    fn pinned(&mut self) -> &mut CachedFont {
        self.pinned.get_or_insert_with(|| CachedFont::with_default_cache(Font::parse(SANS).expect("pinned DejaVu Sans")))
    }
    /// Give each stretch of `text` to `each`, with the user's font where it has the characters
    /// (and how far down its capitals sit), and the pinned font for the rest.
    fn stretches(&mut self, text: &[u8], size: f32, mut each: impl FnMut(&mut CachedFont, &[u8], i32)) {
        let Some(user) = &self.user else { return each(self.pinned(), text, 0); };
        let has = |c: char| c.is_control() || user.font.glyph_index(c) != 0;
        let text = String::from_utf8_lossy(text);
        let mut parts: Vec<(bool, usize)> = Vec::new();
        for (i, c) in text.char_indices() {
            let own = has(c);
            if parts.last().is_none_or(|p| p.0 != own) { parts.push((own, i)); }
        }
        // One baseline for both: the user font's, which the pinned font's text moves to.
        let (down, across) = (round(user.drop(size)), round((user.caps - CAPS) / 2.0 * size));
        for (n, &(own, start)) in parts.iter().enumerate() {
            let part = &text.as_bytes()[start..parts.get(n + 1).map_or(text.len(), |p| p.1)];
            if own { each(&mut self.user.as_mut().expect("checked above").font, part, down) }
            else { each(self.pinned(), part, across) }
        }
    }
    /// The width of `text` at `size`, in the same units.
    fn width(&mut self, text: &[u8], size: f32) -> i32 {
        let mut width = 0;
        self.stretches(text, size, |font, part, _| width += ttf_font::text_width_bytes(font, part, size));
        width
    }
    /// Draw `text` at device `size` with the pinned font's em box starting at device (`x`, `y`).
    fn draw(&mut self, fb: &mut Surface, text: &[u8], mut x: i32, y: i32, size: f32, c: Color) {
        self.stretches(text, size, |font, part, down| x += ttf_font::draw_text_bytes(fb, font, part, x, y + down, size, c));
    }
}

struct Slot { owner: AtomicU64, fonts: UnsafeCell<Fonts> }
unsafe impl Sync for Slot {}
static FONT: Slot = Slot { owner: AtomicU64::new(0), fonts: UnsafeCell::new(Fonts::new()) };
fn with_fonts<R>(f: impl FnOnce(&mut Fonts) -> R) -> R {
    let me = libgfx_pid();
    let mut seen = FONT.owner.load(Ordering::Relaxed);
    let before = loop {
        if seen & 1 == 0 || seen >> 1 != me {
            match FONT.owner.compare_exchange_weak(seen, me << 1 | 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => break seen,
                Err(n) => seen = n,
            }
        } else { core::hint::spin_loop(); seen = FONT.owner.load(Ordering::Relaxed); }
    };
    struct Held(u64);
    impl Drop for Held { fn drop(&mut self) { FONT.owner.store(self.0 << 1, Ordering::Release); } }
    let _held = Held(me);
    if before >> 1 != 0 && before >> 1 != me {
        // A forked child: the glyphs belong to its parent, so neither use nor free them. The
        // parsed font is plain memory, whole unless the fork came while the parent held it.
        unsafe {
            let old = core::mem::ManuallyDrop::new(FONT.fonts.get().read());
            let user = old.user.as_ref().filter(|_| before & 1 == 0)
                .map(|u| UserFont { font: CachedFont::with_default_cache(u.font.font().clone()), caps: u.caps });
            FONT.fonts.get().write(Fonts { user, pinned: None });
        }
    }
    f(unsafe { &mut *FONT.fonts.get() })
}
fn libgfx_pid()->u64 {
    #[cfg(target_os="breenix")] {libbreenix::process::getpid().map(|p|p.raw()).unwrap_or(0)}
    #[cfg(not(target_os="breenix"))] {unsafe extern "C" {fn getpid()->i32;} unsafe{getpid() as u64}}
}

/// Draw this process's text in `font` from now on, or in the pinned font without one, with the
/// look's sizes scaled for a configured display size of `size`. breengel calls it when a window
/// loads the desktop's fonts and again when they change, before `Event::FontChanged`.
pub fn set_font(font: Option<CachedFont>, size: f32) {
    let scale = if size.is_finite() { (size / PLAIN_SIZE).clamp(SCALES.0, SCALES.1) } else { 1.0 };
    let old = with_fonts(|fonts| {
        SCALE.store(scale.to_bits(), Ordering::Relaxed);
        core::mem::replace(&mut fonts.user, font.map(UserFont::new))
    });
    drop(old);
    crate::layout::layout_changed();
}
/// The look's logical em `size` at the size the user chose. The other functions here take the
/// look's size and do this themselves; an app that measures with its own font does it first.
pub fn em(size: f32) -> f32 { size * f32::from_bits(SCALE.load(Ordering::Relaxed)) }

/// The logical width of `text` in the look's body type.
pub fn text_width(text:&[u8],theme:&Theme)->i32 {text_width_at(text,theme.text.body,theme)}
/// The logical width of `text` at logical em `size` (one of the look's `text` sizes).
pub fn text_width_at(text:&[u8],size:f32,theme:&Theme)->i32 {
    if theme.use_bitmap_font {bitmap_font::text_width(text) as i32}
    else {with_fonts(|fonts|fonts.width(text,em(size)))}
}
/// The logical height a line of body text takes: its em, or the bitmap font's cell.
pub fn text_height(theme:&Theme)->i32 {
    if theme.use_bitmap_font {16} else {whole(em(theme.text.body))}
}
/// A logical length rounded up to whole units.
fn whole(size:f32)->i32 { let whole=size as i32; if (whole as f32)<size {whole+1} else {whole} }
/// Convert a logical font size to the surface's TTF size and bitmap raster.
pub fn scaled_font(logical_size: f32, ui_scale: u32) -> (f32, bitmap_font::RasterHeight) {
    let raster = if ui_scale == 2 { bitmap_font::RasterHeight::Size32 }
        else { bitmap_font::RasterHeight::Size16 };
    (logical_size * ui_scale as f32, raster)
}
/// Draw `text` in the look's body type, the top of its em at logical (`x`, `y`).
pub fn draw_text(fb:&mut Surface,text:&[u8],x:i32,y:i32,c:Color,theme:&Theme) {
    draw_text_at(fb,text,x,y,theme.text.body,c,theme);
}
/// Draw `text` at logical em `size` (one of the look's `text` sizes), the top of its em at
/// logical (`x`, `y`).
pub fn draw_text_at(fb:&mut Surface,text:&[u8],x:i32,y:i32,size:f32,c:Color,theme:&Theme) {
    let s=fb.ui_scale() as i32;
    let (size,height)=scaled_font(em(size),fb.ui_scale());
    if theme.use_bitmap_font {
        let advance=bitmap_font::metrics_at(height).char_width as i32;
        let (x,y)=(x.saturating_mul(s),y.saturating_mul(s));
        for (i,ch) in bitmap_font::chars(text).enumerate() {
            let px=x as i64+i as i64*advance as i64;
            if px>=0 && y>=0 {bitmap_font::draw_char_at(fb,ch,px as usize,y as usize,c,height);}
        }
    } else {
        with_fonts(|fonts|fonts.draw(fb,text,x.saturating_mul(s),y.saturating_mul(s),size,c));
    }
}
/// Draw `text` as `draw_text_at` does, in the look's title weight: struck twice a device pixel
/// apart at scale 2 or more when the look's titles are medium, as bwm's window title is.
pub fn draw_text_medium_at(fb:&mut Surface,text:&[u8],x:i32,y:i32,size:f32,c:Color,theme:&Theme) {
    draw_text_at(fb,text,x,y,size,c,theme);
    if theme.text.medium && !theme.use_bitmap_font && fb.ui_scale()>=2 {
        let s=fb.ui_scale() as i32;
        let (size,_)=scaled_font(em(size),fb.ui_scale());
        with_fonts(|fonts|fonts.draw(fb,text,x.saturating_mul(s)+1,y.saturating_mul(s),size,c));
    }
}
/// The logical height of a line of text of logical em `size`: the font's ascender and
/// descender each rounded up, or the bitmap font's cell.
pub fn line_height_at(size:f32,theme:&Theme)->i32 {
    if theme.use_bitmap_font {return 16;}
    with_fonts(|fonts| {
        let m=match &fonts.user {Some(u)=>u.font.metrics(em(size)),None=>fonts.pinned().metrics(em(size))};
        whole(m.ascender)+whole(-m.descender)
    })
}

/// Where `draw_in` puts a line across its box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align { Left, Center, Right }

/// `text` shortened with an ellipsis, at a character boundary, so it takes at most `width`
/// logical units at the look's em `size`; empty when the ellipsis itself does not fit.
pub fn fit<'a>(text: &'a str, width: i32, size: f32, theme: &Theme) -> Cow<'a, str> {
    // The bitmap font has no ellipsis glyph.
    fit_with(text, width, size, theme, if theme.use_bitmap_font { "..." } else { "\u{2026}" })
}
/// `fit` with the ellipsis in the middle, so names that begin alike still show how they differ:
/// "Sam… tab 12".
pub fn fit_middle<'a>(text: &'a str, width: i32, size: f32, theme: &Theme) -> Cow<'a, str> {
    let mark = if theme.use_bitmap_font { "..." } else { "\u{2026}" };
    let measure = |s: &str| text_width_at(s.as_bytes(), size, theme);
    if text.is_empty() || (width > 0 && measure(text) <= width) { return Cow::Borrowed(text); }
    if width <= 0 || measure(mark) > width { return Cow::Borrowed(""); }
    let mut starts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let count = starts.len();
    starts.push(text.len());
    // `n` characters kept: half from the start, and half, or one more, from the end.
    let short = |n: usize| format!("{}{mark}{}", text[..starts[n / 2]].trim_end(), &text[starts[count - n.div_ceil(2)]..]);
    let (mut lo, mut hi) = (0usize, count - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&short(mid)) <= width { lo = mid; } else { hi = mid - 1; }
    }
    Cow::Owned(short(lo))
}
/// The largest logical em up to `size` whose line is at most `height` logical units tall.
pub fn size_in(size: f32, height: i32, theme: &Theme) -> f32 {
    let line = line_height_at(size, theme);
    if theme.use_bitmap_font || line <= height || line <= 0 { return size; }
    size * height.max(1) as f32 / line as f32
}
/// `fit` with `mark` in the ellipsis's place.
pub(crate) fn fit_with<'a>(text: &'a str, width: i32, size: f32, theme: &Theme, mark: &str) -> Cow<'a, str> {
    fit_measured(text, width, mark, |s| text_width_at(s.as_bytes(), size, theme))
}
/// `fit` with `mark` in the ellipsis's place, for text the app draws in a font of its own:
/// `measure` gives a text's width in that font.
pub fn fit_measured<'a>(text: &'a str, width: i32, mark: &str, mut measure: impl FnMut(&str) -> i32) -> Cow<'a, str> {
    if text.is_empty() || (width > 0 && measure(text) <= width) { return Cow::Borrowed(text); }
    if width <= 0 || measure(mark) > width { return Cow::Borrowed(""); }
    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let short = |n: usize| format!("{}{mark}", text[..ends[n]].trim_end());
    // The most whole characters that fit with the mark after them.
    let (mut lo, mut hi) = (0usize, ends.len() - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&short(mid)) <= width { lo = mid; } else { hi = mid - 1; }
    }
    Cow::Owned(short(lo))
}

/// `text` broken at spaces, and at its newlines, into lines at most `width` logical units wide
/// at the look's em `size`. A word wider than that is broken between characters.
pub fn wrap(text: &str, width: i32, size: f32, theme: &Theme) -> Vec<String> {
    let fits = |s: &str| text_width_at(s.as_bytes(), size, theme) <= width;
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ').filter(|w| !w.is_empty()) {
            let joined = if line.is_empty() { String::from(word) } else { format!("{line} {word}") };
            if fits(&joined) { line = joined; continue; }
            if !line.is_empty() { lines.push(core::mem::take(&mut line)); }
            for c in word.chars() {
                line.push(c);
                if !fits(&line) && line.len() > c.len_utf8() {
                    line.pop();
                    lines.push(core::mem::replace(&mut line, String::from(c)));
                }
            }
        }
        lines.push(line);
    }
    lines
}

/// Draw `text` on one line in `rect` at the look's em `size`, its capitals centred on the
/// middle row, shortened by `fit` when the box is too narrow for it.
pub fn draw_in(fb:&mut Surface,text:&str,rect:&Rect,align:Align,size:f32,c:Color,theme:&Theme) {
    let text=fit(text,rect.w,size,theme);
    let slack=rect.w-text_width_at(text.as_bytes(),size,theme);
    match align {
        Align::Left=>draw_label_at(fb,text.as_bytes(),rect.x,rect,size,c,theme),
        Align::Right=>draw_label_at(fb,text.as_bytes(),rect.x+slack,rect,size,c,theme),
        Align::Center if theme.use_bitmap_font=>draw_text_centered(fb,text.as_bytes(),rect,c,theme),
        Align::Center=>{
            // Centred in device pixels, which at scale 2 are finer than logical units.
            let s=fb.ui_scale() as i32;
            let em=em(size)*s as f32;
            with_fonts(|fonts| {
                let x=rect.x.saturating_mul(s)+(rect.w.saturating_mul(s)-fonts.width(text.as_bytes(),em))/2;
                fonts.draw(fb,text.as_bytes(),x,label_top(rect,s,em),em,c);
            });
        }
    }
}
/// The device row the pinned font's em box starts at so that capitals at device `size` are
/// centred on `rect`'s middle row.
fn label_top(rect:&Rect,s:i32,size:f32)->i32 {
    let baseline=(rect.y*2+rect.h) as f32*s as f32/2.0+CAPS/2.0*size;
    (baseline-ASCENT*size+0.5) as i32
}
/// Draw a one-line label of logical `size` centred in `rect`, as [`draw_in`] does.
pub(crate) fn draw_label(fb:&mut Surface,text:&[u8],rect:&Rect,size:f32,c:Color,theme:&Theme) {
    draw_in(fb,&String::from_utf8_lossy(text),rect,Align::Center,size,c,theme);
}
/// Draw a one-line label of logical `size` starting at logical `x`, its capitals centred on
/// `rect`'s middle row (as [`draw_in`] centres them).
pub fn draw_label_at(fb:&mut Surface,text:&[u8],x:i32,rect:&Rect,size:f32,c:Color,theme:&Theme) {
    if theme.use_bitmap_font {return draw_text(fb,text,x,rect.y+(rect.h-16)/2,c,theme);}
    let s=fb.ui_scale() as i32;
    let size=em(size)*s as f32;
    with_fonts(|fonts|fonts.draw(fb,text,x.saturating_mul(s),label_top(rect,s,size),size,c));
}
/// Draw `text` in the look's body type with its em centred in `rect`, shortened by `fit` when
/// the box is too narrow for it.
pub fn draw_text_centered(fb:&mut Surface,text:&[u8],rect:&Rect,c:Color,theme:&Theme) {
    let text=String::from_utf8_lossy(text);
    let text=fit(&text,rect.w,theme.text.body,theme);
    let text=text.as_bytes();
    if theme.use_bitmap_font {
        draw_text(fb,text,rect.x+(rect.w-text_width(text,theme))/2,rect.y+(rect.h-16)/2,c,theme);
    } else {
        let s=fb.ui_scale() as i32;
        let size=em(theme.text.body)*s as f32;
        with_fonts(|fonts| {
            let width=fonts.width(text,size);
            fonts.draw(fb,text,rect.x.saturating_mul(s)+(rect.w.saturating_mul(s)-width)/2,
                rect.y.saturating_mul(s)+(rect.h.saturating_mul(s)-text_height(theme)*s)/2,size,c);
        });
    }
}
