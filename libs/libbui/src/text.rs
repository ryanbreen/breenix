// The host reference renderer also loads this module by path.
#[path = "text/metrics.rs"]
mod metrics;
pub use metrics::ScaledText;

use libgfx::{bitmap_font, color::Color, surface::Surface, ttf_font::{self, CachedFont, Font}};
use crate::{rect::Rect, theme::Theme};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering};

// The pinned font is immutable input data; only its outlines/crossings reach the GPU.
const SANS: &[u8] = include_bytes!("../../../fonts/DejaVuSans.ttf");
struct Slot { owner: AtomicU64, font: UnsafeCell<Option<CachedFont>> }
unsafe impl Sync for Slot {}
static FONT: Slot = Slot { owner: AtomicU64::new(0), font: UnsafeCell::new(None) };
fn with_font<R>(f:impl FnOnce(&mut CachedFont)->R)->R {
    let me=libgfx_pid();
    let mut seen=FONT.owner.load(Ordering::Relaxed);
    let inherited=loop {
        if seen&1==0 || seen>>1!=me {
            match FONT.owner.compare_exchange_weak(seen,me<<1|1,Ordering::Acquire,Ordering::Relaxed) {
                Ok(_)=>break seen>>1!=0 && seen>>1!=me, Err(n)=>seen=n,
            }
        } else { core::hint::spin_loop();seen=FONT.owner.load(Ordering::Relaxed); }
    };
    struct Held(u64); impl Drop for Held {fn drop(&mut self){FONT.owner.store(self.0<<1,Ordering::Release);}}
    let _held=Held(me);
    if inherited { unsafe { FONT.font.get().write(None); } }
    let slot=unsafe{&mut *FONT.font.get()};
    let font=slot.get_or_insert_with(|| CachedFont::with_default_cache(Font::parse(SANS).expect("pinned DejaVu Sans")));
    f(font)
}
fn libgfx_pid()->u64 {
    #[cfg(target_os="breenix")] {libbreenix::process::getpid().map(|p|p.raw()).unwrap_or(0)}
    #[cfg(not(target_os="breenix"))] {unsafe extern "C" {fn getpid()->i32;} unsafe{getpid() as u64}}
}
/// The logical width of `text` in the look's body type.
pub fn text_width(text:&[u8],theme:&Theme)->i32 {text_width_at(text,theme.text.body,theme)}
/// The logical width of `text` at logical em `size` (one of the look's `text` sizes).
pub fn text_width_at(text:&[u8],size:f32,theme:&Theme)->i32 {
    if theme.use_bitmap_font {bitmap_font::text_width(text) as i32}
    else {with_font(|font|ttf_font::text_width_bytes(font,text,size))}
}
/// The logical height a line of body text takes: its em, or the bitmap font's cell.
pub fn text_height(theme:&Theme)->i32 {
    if theme.use_bitmap_font {16} else {em(theme.text.body)}
}
/// A logical em rounded up to whole units.
fn em(size:f32)->i32 { let whole=size as i32; if (whole as f32)<size {whole+1} else {whole} }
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
    let (size,height)=scaled_font(size,fb.ui_scale());
    if theme.use_bitmap_font {
        let advance=bitmap_font::metrics_at(height).char_width as i32;
        let (x,y)=(x.saturating_mul(s),y.saturating_mul(s));
        for (i,&ch) in text.iter().enumerate() {
            let px=x as i64+i as i64*advance as i64;
            if px>=0 && y>=0 {bitmap_font::draw_char_at(fb,ch as char,px as usize,y as usize,c,height);}
        }
    } else {
        with_font(|font|{ttf_font::draw_text_bytes(fb,font,text,x.saturating_mul(s),y.saturating_mul(s),size,c);});
    }
}
/// Draw `text` as `draw_text_at` does, in the look's title weight: struck twice a device pixel
/// apart at scale 2 or more when the look's titles are medium, as bwm's window title is.
pub fn draw_text_medium_at(fb:&mut Surface,text:&[u8],x:i32,y:i32,size:f32,c:Color,theme:&Theme) {
    draw_text_at(fb,text,x,y,size,c,theme);
    if theme.text.medium && !theme.use_bitmap_font && fb.ui_scale()>=2 {
        let s=fb.ui_scale() as i32;
        let (size,_)=scaled_font(size,fb.ui_scale());
        with_font(|font|{ttf_font::draw_text_bytes(fb,font,text,x.saturating_mul(s)+1,y.saturating_mul(s),size,c);});
    }
}
/// The logical height of a line of text of logical em `size`: the pinned font's ascender and
/// descender each rounded up, or the bitmap font's cell.
pub fn line_height_at(size:f32,theme:&Theme)->i32 {
    if theme.use_bitmap_font {return 16;}
    with_font(|font|{let m=font.metrics(size);em(m.ascender)+em(-m.descender)})
}
/// Draw a one-line label of logical `size` in `rect`, its capitals centred on the middle row.
pub(crate) fn draw_label(fb:&mut Surface,text:&[u8],rect:&Rect,size:f32,c:Color,theme:&Theme) {
    if theme.use_bitmap_font {return draw_text_centered(fb,text,rect,c,theme);}
    let s=fb.ui_scale() as i32;
    with_font(|font| {
        let size=size*s as f32;
        let width=ttf_font::text_width_bytes(font,text,size);
        // DejaVu Sans capitals are 0.729 em tall.
        let baseline=(rect.y*2+rect.h) as f32*s as f32/2.0+0.3645*size;
        let y=(baseline-font.metrics(size).ascender+0.5) as i32;
        ttf_font::draw_text_bytes(fb,font,text,rect.x.saturating_mul(s)+(rect.w.saturating_mul(s)-width)/2,y,size,c);
    });
}
/// Draw a one-line label of logical `size` starting at logical `x`, its capitals centred on
/// `rect`'s middle row (as [`draw_label`] centres them).
pub fn draw_label_at(fb:&mut Surface,text:&[u8],x:i32,rect:&Rect,size:f32,c:Color,theme:&Theme) {
    if theme.use_bitmap_font {return draw_text(fb,text,x,rect.y+(rect.h-16)/2,c,theme);}
    let s=fb.ui_scale() as i32;
    with_font(|font| {
        let size=size*s as f32;
        let baseline=(rect.y*2+rect.h) as f32*s as f32/2.0+0.3645*size;
        let y=(baseline-font.metrics(size).ascender+0.5) as i32;
        ttf_font::draw_text_bytes(fb,font,text,x.saturating_mul(s),y,size,c);
    });
}
pub fn draw_text_centered(fb:&mut Surface,text:&[u8],rect:&Rect,c:Color,theme:&Theme) {
    if theme.use_bitmap_font {
        draw_text(fb,text,rect.x+(rect.w-text_width(text,theme))/2,rect.y+(rect.h-16)/2,c,theme);
    } else {
        let s=fb.ui_scale() as i32;
        let size=theme.text.body*s as f32;
        with_font(|font| {
            let width=ttf_font::text_width_bytes(font,text,size);
            ttf_font::draw_text_bytes(fb,font,text,rect.x.saturating_mul(s)+(rect.w.saturating_mul(s)-width)/2,
                rect.y.saturating_mul(s)+(rect.h.saturating_mul(s)-em(theme.text.body)*s)/2,size,c);
        });
    }
}
