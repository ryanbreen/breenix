//! Blits (docs/gui/breengel.md section 5.8): a GPU region copy (`copy`), source-over of a
//! premultiplied source (`over`), of a straight-alpha source premultiplied once (`over_straight`),
//! and integer scaling (`copy_scaled`). A source is a surface or a texture; each blit clips
//! the destination rectangle in i64 and anchors the pipeline's origins at the visible box, so
//! the parameters stay small whatever the coordinates.

use bgl::{pipeline, DeclaredFixture, Instance};
use libbreenix::gpu::{self, abi};

use crate::device;
use crate::surface::{Box64, Format, Rect, Surface, SurfaceError};
use crate::work;

/// A resource a blit can sample.
pub trait Source {
    /// The resource handle.
    fn resource(&self) -> u64;
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn format(&self) -> Format;
}

impl Source for Surface {
    fn format(&self) -> Format { Surface::format(self) }
    fn resource(&self) -> u64 {
        self.handle()
    }
    fn width(&self) -> usize {
        Surface::width(self)
    }
    fn height(&self) -> usize {
        Surface::height(self)
    }
}

/// A sampled image uploaded from a declared static table: the only CPU pixels a blit source
/// is made from (docs/gui/gpu.md section 2.4).
pub struct Texture {
    handle: u64,
    width: usize,
    height: usize,
    owner: u64,
    format: Format,
}

impl Texture {
    /// Upload only decoder-owned pixels through BGL's sanctioned image site.
    pub fn from_decoded(image: libimg::Decoded) -> Result<Texture, SurfaceError> {
        let texture=device::with(|d| bgl::Texture::from_decoded(&d.context, image)).map_err(SurfaceError::Device)?;
        let (handle,width,height)=texture.into_resource();
        Ok(Texture {handle,width:width as usize,height:height as usize,owner:device::pid(),format:Format::BGRA_PREMULTIPLIED})
    }

    /// A `width × height` texture holding `table`, whose rows are `width × layout.bpp` bytes
    /// in `layout` (straight or premultiplied as the blit that samples it expects).
    pub fn from_fixture(table: DeclaredFixture, width: usize, height: usize, layout: Format) -> Result<Texture, SurfaceError> {
        Surface::validate_layout(width, height, width * layout.bpp, layout)?;
        if table.len() != width * height * layout.bpp {
            return Err(SurfaceError::SizeOverflow);
        }
        let handle = gpu::texture_create(abi::format::B8G8R8A8, width as u32, height as u32).map_err(SurfaceError::Device)?;
        let texture = Texture { handle, width, height, owner: device::pid(), format: layout };
        let rect = [0, 0, width as u32, height as u32];
        let stride = (width * layout.bpp) as u32;
        device::with(|d| {
            bgl::fixture_upload(table, &d.context, handle, rect, stride, layout.upload_source())?;
            d.declared += (width * height * layout.bpp) as u64;
            Ok(())
        })
        .map_err(SurfaceError::Device)?;
        Ok(texture)
    }
}

impl Source for Texture {
    fn format(&self) -> Format { self.format }
    fn resource(&self) -> u64 {
        self.handle
    }
    fn width(&self) -> usize {
        self.width
    }
    fn height(&self) -> usize {
        self.height
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        if self.owner == device::pid() {
            device::settle();
            gpu::resource_destroy(self.handle);
        }
    }
}

/// The visible destination box of `src` placed at `(x, y)`, scaled by `n`, and that box.
fn placed(dst: &Surface, src: &dyn Source, x: i32, y: i32, n: i64) -> (Box64, Box64) {
    let whole = Box64::wide(x as i64, y as i64, src.width() as i64 * n, src.height() as i64 * n);
    (whole, whole.intersect(&dst.clip_box()))
}

/// One instance of a sampling pipeline: `params` are its origins, already anchored.
fn sampled(dst: &mut Surface, pipe: u32, texture: u64, visible: Box64, params: &[i64], flags: u32) {
    let mut p = [0u32; 16];
    for (slot, v) in p.iter_mut().zip(params) {
        *slot = *v as i32 as u32;
    }
    dst.submit(|c| c.draw(pipe, flags, texture, 0, 0, &[Instance { rect: visible.corners(), params: p }]));
}

/// Destination pixel `(x + i, y + j)` becomes source pixel `(i, j)`, converted by channel,
/// for each source pixel whose destination is visible: one `copy` instance.
pub fn blit(dst: &mut Surface, src: &dyn Source, x: i32, y: i32) {
    let (whole, v) = placed(dst, src, x, y, 1);
    if v.is_empty() {
        return;
    }
    work::add(1);
    let (sx, sy) = ((v.x0 - x as i64) as i32, (v.y0 - y as i64) as i32);
    let [x0, y0, _, _] = v.corners();
    let force_opaque = !(src.format().premultiplied && dst.format().premultiplied);
    sampled(dst, pipeline::COPY, src.resource(), v,
        &[(sx as i64) - x0 as i64, (sy as i64) - y0 as i64, i64::from(force_opaque)], 0);
    dst.mark(whole);
}

/// Source-over of a premultiplied BGRA source (section 2): one `over` instance.
pub fn blit_over(dst: &mut Surface, src: &dyn Source, x: i32, y: i32) {
    blend(dst, src, x, y, pipeline::OVER);
}

/// Source-over of a straight-alpha source, each pixel premultiplied once: one `over_straight`
/// instance.
pub fn blit_straight(dst: &mut Surface, src: &dyn Source, x: i32, y: i32) {
    blend(dst, src, x, y, pipeline::OVER_STRAIGHT);
}

fn over_flags(dst: &Surface, src: &dyn Source) -> u32 {
    (if src.format().premultiplied { 0 } else { gpu::abi::draw::SOURCE_OPAQUE }) | if dst.format().premultiplied { 0 } else { gpu::abi::draw::DESTINATION_OPAQUE }
}

fn blend(dst: &mut Surface, src: &dyn Source, x: i32, y: i32, pipe: u32) {
    let (whole, v) = placed(dst, src, x, y, 1);
    if v.is_empty() {
        return;
    }
    work::add(1);
    let flags = if pipe == pipeline::OVER { over_flags(dst, src) } else if dst.format().premultiplied { 0 } else { gpu::abi::draw::DESTINATION_OPAQUE };
    sampled(dst, pipe, src.resource(), v, &[v.x0, v.y0, v.x0 - x as i64, v.y0 - y as i64], flags);
    dst.mark(whole);
}

/// Source pixel `(i, j)` fills the `n × n` square at `(x + i·n, y + j·n)`, `n ≥ 1`.
/// A `copy_scaled` origin moves by whole source pixels to the visible box's first
/// covered pixel. Large visible boxes use row bands, each below
/// the core's work cap, keeping the original source-pixel grid.
pub fn blit_scaled(dst: &mut Surface, src: &dyn Source, x: i32, y: i32, n: i32) {
    if n < 1 {
        return;
    }
    let n64 = n as i64;
    let (whole, v) = placed(dst, src, x, y, n64);
    if v.is_empty() {
        return;
    }
    let flags = if src.format().premultiplied && dst.format().premultiplied { 0 } else { gpu::abi::draw::SOURCE_OPAQUE };
    let pixels = abi::limits::WORK / 2 / abi::draw::steps(pipeline::COPY_SCALED).expect("scaled copy weight");
    let rows = (pixels as i64 / (v.x1 - v.x0)).max(1);
    let mut top = v.y0;
    while top < v.y1 {
        let bottom = (top + rows).min(v.y1);
        let band = Box64 { y0: top, y1: bottom, ..v };
        let (kx, ky) = ((band.x0 - x as i64) / n64, (top - y as i64) / n64);
        let (ox, oy) = (x as i64 + kx * n64, y as i64 + ky * n64);
        work::add(1);
        sampled(dst, pipeline::COPY_SCALED, src.resource(), band, &[ox, oy, kx, ky, n64], flags);
        top = bottom;
    }
    dst.mark(whole);
}

/// The part `from` of the source fills the rectangle `to`, whatever the two sizes are: a larger one repeats pixels,
/// and one that is smaller both ways has the mean of those that fall on each of its own, which is opaque. Which these are
/// depends on the two rectangles alone and not on the clip, so a part that is drawn again meets what is round it.
pub fn blit_stretched(dst: &mut Surface, src: &dyn Source, to: Rect, from: Rect) {
    if to.w < 1 || to.h < 1 || from.w < 1 || from.h < 1 {
        return;
    }
    // The box filter writes no alpha, so a plain copy, which a transparent source may need, is not its work.
    let shrinks = from.w >= to.w && from.h >= to.h && (from.w, from.h) != (to.w, to.h);
    let (pipe, cost) = if shrinks {
        let bin = (from.w as u64).div_ceil(to.w as u64) * (from.h as u64).div_ceil(to.h as u64);
        (pipeline::BOX_FILTER, 16384 + bin * abi::draw::steps(pipeline::BOX_FILTER).expect("box filter weight"))
    } else {
        (pipeline::NEAREST_SCALED, abi::draw::steps(pipeline::NEAREST_SCALED).expect("nearest weight"))
    };
    let whole = Box64::of(to.x, to.y, to.w, to.h);
    let v = whole.intersect(&dst.clip_box());
    if v.is_empty() {
        return;
    }
    let flags = if src.format().premultiplied && dst.format().premultiplied { 0 } else { gpu::abi::draw::SOURCE_OPAQUE };
    let params = [to.x, to.y, to.w, to.h, from.x, from.y, from.w, from.h].map(i64::from);
    let rows = ((abi::limits::WORK / 2 / cost) as i64 / (v.x1 - v.x0)).max(1);
    let mut top = v.y0;
    while top < v.y1 {
        let band = Box64 { y0: top, y1: (top + rows).min(v.y1), ..v };
        work::add(1);
        sampled(dst, pipe, src.resource(), band, &params, flags);
        top = band.y1;
    }
    dst.mark(whole);
}

/// Copy parts of `src`: each rectangle takes the pixels from the source place beside it on, each of
/// them an `n × n` square. They share a draw as far as its work allows, so a shape of many rows
/// filled from one picture costs little more than a rectangle. A part leaves out what the
/// source does not have.
pub fn blit_parts(dst: &mut Surface, src: &dyn Source, parts: &[(Rect, (i32, i32))], n: i32) {
    if n < 1 {
        return;
    }
    let premultiplied = src.format().premultiplied && dst.format().premultiplied;
    let (pipe, flags) = if n == 1 { (pipeline::COPY, 0) } else { (pipeline::COPY_SCALED, if premultiplied { 0 } else { gpu::abi::draw::SOURCE_OPAQUE }) };
    sample_parts(dst, src, parts, n, pipe, flags, |[x, y], [ox, oy], [sx, sy]| {
        if n == 1 { [sx - x, sy - y, i64::from(!premultiplied), 0, 0] } else { [ox, oy, sx, sy, n as i64] }
    });
}

/// Source-over of parts of a premultiplied source, each as `blit_parts` takes it, in their order:
/// where two of them meet the later one lies over the earlier.
pub fn blit_over_parts(dst: &mut Surface, src: &dyn Source, parts: &[(Rect, (i32, i32))]) {
    let flags = over_flags(dst, src);
    sample_parts(dst, src, parts, 1, pipeline::OVER, flags, |_, [ox, oy], [sx, sy]| [ox, oy, sx, sy, 0]);
}

/// Draw parts of `src` with one pipeline. `values` makes an instance's parameters from the place of
/// its rectangle, the first pixel it draws, and the source's pixel there.
fn sample_parts(dst: &mut Surface, src: &dyn Source, parts: &[(Rect, (i32, i32))], n: i32, pipe: u32, flags: u32,
                values: impl Fn([i64; 2], [i64; 2], [i64; 2]) -> [i64; 5]) {
    let (n, clip) = (n as i64, dst.clip_box());
    let most = (abi::limits::WORK / 2 / abi::draw::steps(pipe).expect("copy weight")) as i64;
    let texture = src.resource();
    let draw = |dst: &mut Surface, instances: &mut alloc::vec::Vec<Instance>, whole: &mut Box64| {
        if !instances.is_empty() {
            work::add(instances.len() as u64);
            dst.submit(|c| c.draw(pipe, flags, texture, 0, 0, instances));
            dst.mark(*whole);
        }
        instances.clear();
        *whole = Box64::EMPTY;
    };
    let (mut instances, mut whole, mut taken) = (alloc::vec::Vec::new(), Box64::EMPTY, 0);
    for &(r, (sx, sy)) in parts {
        let (x, y, sx, sy) = (r.x as i64, r.y as i64, sx as i64, sy as i64);
        // What the source has, on the destination.
        let there = Box64 { x0: x - sx * n, y0: y - sy * n, x1: x + (src.width() as i64 - sx) * n, y1: y + (src.height() as i64 - sy) * n };
        let v = Box64::of(r.x, r.y, r.w, r.h).intersect(&there).intersect(&clip);
        if v.is_empty() {
            continue;
        }
        let rows = (most / (v.x1 - v.x0)).max(1);
        let mut top = v.y0;
        while top < v.y1 {
            let band = Box64 { y0: top, y1: (top + rows).min(v.y1), ..v };
            let area = (band.x1 - band.x0) * (band.y1 - band.y0);
            if taken + area > most {
                draw(dst, &mut instances, &mut whole);
                taken = 0;
            }
            let (kx, ky) = ((band.x0 - x) / n, (band.y0 - y) / n);
            let mut params = [0u32; 16];
            for (slot, v) in params.iter_mut().zip(values([x, y], [x + kx * n, y + ky * n], [sx + kx, sy + ky])) {
                *slot = v as i32 as u32;
            }
            instances.push(Instance { rect: band.corners(), params });
            whole = if whole.is_empty() { band } else { whole.union(&band) };
            taken += area;
            top = band.y1;
        }
    }
    draw(dst, &mut instances, &mut whole);
}
