//! The BGL command stream `SUBMIT` carries, and its validator.
//!
//! A stream is a sequence of 32-bit little-endian words. Each command starts with two
//! words, its [`cmd`] code and its length in words counting both; the command's index is
//! its position in the stream (0 for the first). The layouts are in
//! `docs/gui/gpu-abi.md`; this module is their single definition.
//!
//! [`validate`] walks a whole stream before anything is sent (`docs/gui/gpu.md` section
//! 1.4.1, validation atomicity): it resolves handles through the caller's
//! [`Resolver`], clips rectangles to their targets, totals draws, instances, named
//! buffer bytes, and work against [`crate::limits`], and returns the first refusal with
//! its command's index. Each limit is looked at before the work it bounds is done, so a
//! refused stream costs no more than a good one. Coverage tables are checked once per
//! distinct buffer, byte offset, and height. Blended rectangles use an endpoint sweep.
//!
//! BreenGL's other systems check the same stream by the same rules, and take and refuse
//! the same ones, but for [`cmd::PROBE`], which is Breenix's own, and [`limits::PIXEL`],
//! which is less here.

use crate::{limits, pipeline};

/// Command codes.
pub mod cmd {
    /// `[BEGIN, 4, target_lo, target_hi]`: later commands draw into this target.
    pub const BEGIN: u32 = 1;
    /// `[CLEAR, 3, colour]`: every pixel of the current target becomes `colour`.
    pub const CLEAR: u32 = 2;
    /// `[DRAW, 5 + 4n, pipeline, colour, n, (x0, y0, x1, y1) * n]`: `n` half-open
    /// rectangles of signed 32-bit coordinates.
    pub const DRAW: u32 = 3;
    /// `[DRAW_BUFFER, 8, pipeline, colour, buffer_lo, buffer_hi, offset, n]`: `n`
    /// rectangles read from a buffer at a byte offset (16 bytes each, as in `DRAW`).
    pub const DRAW_BUFFER: u32 = 4;
    /// `[COPY, 12, source_lo, source_hi, sx, sy, w, h, destination_lo, destination_hi, dx,
    /// dy]`: a region copy of the source rectangle to the destination point, unsigned.
    pub const COPY: u32 = 5;
    /// `[DRAW_SAMPLED, 6 + 6n, pipeline, texture_lo, texture_hi, n, (x0, y0, x1, y1, sx,
    /// sy) * n]`: `n` half-open rectangles of the current target drawn from the texture,
    /// pixel `(x, y)` reading texel `(sx + x - x0, sy + y - y0)`; signed 32-bit.
    pub const DRAW_SAMPLED: u32 = 6;
    /// G4's integer routine, result word, rectangle, and sixteen operands.
    pub const PROBE: u32 = 7;
    /// Set the half-open drawing scissor; BEGIN restores the target bounds.
    pub const SCISSOR: u32 = 8;
}

/// Why a stream was refused (`Submit::error`).
pub mod error {
    pub const NONE: u32 = 0;
    /// A command's length runs past the stream's end or is shorter than its layout.
    pub const TRUNCATED: u32 = 1;
    pub const UNKNOWN_COMMAND: u32 = 2;
    /// A drawing command other than `COPY` before any `BEGIN`.
    pub const NO_TARGET: u32 = 3;
    /// A handle that names nothing this process owns.
    pub const BAD_HANDLE: u32 = 4;
    /// A pipeline that is not in the catalogue or not built yet.
    pub const BAD_PIPELINE: u32 = 5;
    /// A rectangle with `x1 < x0` or `y1 < y0`.
    pub const BAD_RECT: u32 = 6;
    /// A command whose length disagrees with its rectangle count.
    pub const BAD_LENGTH: u32 = 7;
    /// A buffer range outside the buffer, or not 16-byte aligned.
    pub const BAD_RANGE: u32 = 8;
    pub const DRAW_LIMIT: u32 = 9;
    pub const INSTANCE_LIMIT: u32 = 10;
    pub const BUFFER_LIMIT: u32 = 11;
    /// The work estimate passed its cap (EDQUOT).
    pub const WORK_LIMIT: u32 = 12;
    /// The stream is longer than `limits::STREAM_BYTES`, empty, or not whole words.
    pub const STREAM_LENGTH: u32 = 13;
    /// A command that samples a target or texture the device left invalid (`docs/gui/gpu.md`
    /// section 1.4.1): a `COPY` source or a `DRAW_SAMPLED` texture. Drawing into an
    /// invalid target is allowed.
    pub const INVALID_TARGET: u32 = 14;
    /// A `COPY` between resources of different formats.
    pub const FORMAT_MISMATCH: u32 = 15;
    /// A sampling pipeline in `DRAW` or `DRAW_BUFFER`, or another pipeline in
    /// `DRAW_SAMPLED`.
    pub const WRONG_COMMAND: u32 = 16;
    /// A `DRAW_SAMPLED` whose texture is the target it draws into.
    pub const SAMPLES_TARGET: u32 = 17;
    pub const BAD_PROBE: u32 = 18;
    pub const FILTERED_SAMPLER: u32 = 19;
    /// Fallible validation scratch allocation failed (ENOMEM).
    pub const NO_MEMORY: u32 = 22;
    /// A source rectangle that is not inside its texture.
    pub const SOURCE_RECT: u32 = 23;
}

/// The words of a stream the kernel has copied out of user memory.
pub trait Words {
    fn len(&self) -> usize;
    fn word(&self, index: usize) -> u32;
}

impl Words for [u32] {
    fn len(&self) -> usize {
        <[u32]>::len(self)
    }
    fn word(&self, index: usize) -> u32 {
        self[index]
    }
}

/// A target as the validator needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetInfo {
    pub width: u32,
    pub height: u32,
    /// The device left it invalid: it may be drawn into, and sampling it is refused
    /// until a whole write completes OK.
    pub invalid: bool,
    /// Its BGL format.
    pub format: u32,
}

/// A target or texture a command reads from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceInfo {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    /// The device left it invalid, so it may not be sampled.
    pub invalid: bool,
}

/// The submitting process's resources, as the validator sees them.
pub trait Resolver {
    /// The target `handle` names, if the process owns one by that handle.
    fn target(&self, handle: u64) -> Option<TargetInfo>;
    /// The target or texture `handle` names, if the process owns one by that handle.
    fn source(&self, handle: u64) -> Option<SourceInfo>;
    /// The size of the buffer `handle` names, if the process owns one by that handle.
    fn buffer_size(&self, handle: u64) -> Option<u64>;
    /// The rectangle at byte `offset` of a buffer the resolver already named, read from
    /// the submission's one copy of that range, taken before validation
    /// (`docs/gui/gpu.md` section 1.4.1: buffers are snapshotted at submission).
    fn buffer_rect(&self, handle: u64, offset: u64) -> [i32; 4];
    fn buffer_word(&self, handle: u64, offset: u64) -> u32 {
        self.buffer_rect(handle, offset & !15)[((offset & 15) / 4) as usize] as u32
    }
}

/// What a valid stream will do, for the counters and the translator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub commands: u32,
    pub draws: u64,
    pub instances: u64,
    /// Pixels written, after clipping.
    pub area: u64,
    /// Rectangles that keep pixels after clipping: the ones the device draws.
    pub drawn: u64,
    /// Copies that keep pixels after clipping, which some devices draw too.
    pub copied: u64,
    /// The largest copy that goes through a scratch texture, per target format
    /// (B8G8R8A8, R8G8B8A8): width and height, 0 when no copy in that format is staged.
    pub scratch: [[u32; 2]; 2],
    /// Fragment-steps (section 1.4.1).
    pub estimate: u64,
    /// The steps of commands, instances, and passes (`limits::COMMAND` and the two after it).
    pub overhead: u64,
    /// Bytes of the distinct buffers the stream names.
    pub buffer_bytes: u64,
    /// Largest snapshotted parameter buffer encoded as a device data texture.
    pub data_bytes: u32,
}

/// A refusal: the command's index and its [`error`] code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub index: u32,
    pub error: u32,
}

impl Refusal {
    /// Whether the refusal is the work cap's (EDQUOT) rather than EINVAL.
    pub fn is_work_limit(&self) -> bool {
        self.error == error::WORK_LIMIT
    }
}

/// A rectangle clipped to a `width` x `height` target, or `None` when nothing remains.
pub fn clip(rect: [i32; 4], width: u32, height: u32) -> Option<[u32; 4]> {
    let [x0, y0, x1, y1] = rect;
    let cx0 = (x0 as i64).clamp(0, width as i64);
    let cy0 = (y0 as i64).clamp(0, height as i64);
    let cx1 = (x1 as i64).clamp(0, width as i64);
    let cy1 = (y1 as i64).clamp(0, height as i64);
    if cx1 <= cx0 || cy1 <= cy0 {
        return None;
    }
    Some([cx0 as u32, cy0 as u32, cx1 as u32, cy1 as u32])
}

/// A `COPY`'s rectangle after clipping: the source rectangle, which [`validate`] found inside its source, `[sx, sx + w) x [sy, sy + h)`
/// clipped to a `source` sized resource, then, anchored at `(dx, dy)`, to a `destination`
/// sized one. Returns `(sx, sy, w, h, dx, dy)`, or no rectangle when the clipped one is empty.
pub fn copy_clip(r: [u32; 6], source: [u32; 2], destination: [u32; 2]) -> Option<[u32; 6]> {
    let [sx, sy, w, h, dx, dy] = r.map(|v| v as u64);
    let (sw, sh, dw, dh) = (source[0] as u64, source[1] as u64, destination[0] as u64, destination[1] as u64);
    if sx >= sw || sy >= sh || dx >= dw || dy >= dh {
        return None;
    }
    let w = w.min(sw - sx).min(dw - dx);
    let h = h.min(sh - sy).min(dh - dy);
    if w == 0 || h == 0 {
        return None;
    }
    Some([sx as u32, sy as u32, w as u32, h as u32, dx as u32, dy as u32])
}

/// Whether a copy within one resource reads pixels it also writes.
pub fn copy_overlaps(c: [u32; 6]) -> bool {
    let [sx, sy, w, h, dx, dy] = c;
    sx < dx + w && dx < sx + w && sy < dy + h && dy < sy + h
}

/// A `DRAW_SAMPLED` instance `(x0, y0, x1, y1, sx, sy)` clipped to a `width` x `height`
/// target and to the footprint of a `tw` x `th` texture placed so pixel `(x0, y0)` reads
/// texel `(sx, sy)`, or no rectangle when the clipped one is empty.
pub fn sampled_clip(i: [i32; 6], width: u32, height: u32, tw: u32, th: u32) -> Option<[u32; 4]> {
    let [x0, y0, x1, y1, sx, sy] = i.map(|v| v as i64);
    let fx0 = x0 - sx;
    let fy0 = y0 - sy;
    let x0 = x0.max(fx0).clamp(0, width as i64);
    let y0 = y0.max(fy0).clamp(0, height as i64);
    let x1 = x1.min(fx0 + tw as i64).clamp(0, width as i64);
    let y1 = y1.min(fy0 + th as i64).clamp(0, height as i64);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

fn handle_at(words: &(impl Words + ?Sized), at: usize) -> u64 {
    words.word(at) as u64 | (words.word(at + 1) as u64) << 32
}

/// Fallibly allocated open-addressed set of immutable coverage tables.
#[cfg(any(feature = "alloc", test))]
#[derive(Default)]
struct CoverageTables {
    slots: alloc::vec::Vec<Option<[u64; 3]>>,
    len: usize,
}
#[cfg(any(feature = "alloc", test))]
impl CoverageTables {
    fn hash(key: [u64; 3]) -> usize {
        let mut h = 0x9e3779b97f4a7c15u64;
        for v in key { h = (h ^ v).wrapping_mul(0xbf58476d1ce4e5b9); h ^= h >> 31; }
        h as usize
    }
    fn insert(&mut self, key: [u64; 3]) -> Result<bool, alloc::collections::TryReserveError> {
        if self.slots.is_empty() || self.len * 2 >= self.slots.len() {
            let size = (self.slots.len() * 2).max(16);
            let mut slots = alloc::vec::Vec::new();
            slots.try_reserve_exact(size)?;
            slots.resize(size, None);
            for k in self.slots.iter().flatten() {
                let mut i = Self::hash(*k) & (size-1);
                while slots[i].is_some() { i = (i+1) & (size-1); }
                slots[i] = Some(*k);
            }
            self.slots = slots;
        }
        let mut i = Self::hash(key) & (self.slots.len()-1);
        while let Some(k) = self.slots[i] {
            if k == key { return Ok(false); }
            i = (i+1) & (self.slots.len()-1);
        }
        self.slots[i] = Some(key);
        self.len += 1;
        Ok(true)
    }
}

/// Walk `words` and return its plan, or the first refusal.
pub fn validate(words: &(impl Words + ?Sized), resolver: &impl Resolver) -> Result<Plan, Refusal> {
    let mut plan = Plan::default();
    match walk(words, resolver, &mut plan) {
        Ok(()) => Ok(plan),
        Err(error) => Err(Refusal { index: plan.commands, error }),
    }
}

impl Plan {
    /// Every step that the stream is counted with.
    pub fn work(&self) -> u64 {
        self.estimate.saturating_add(self.overhead)
    }
    fn within(&self) -> Result<(), u32> {
        if self.work() > limits::WORK { Err(error::WORK_LIMIT) } else { Ok(()) }
    }
    /// Count steps that are not a pixel's.
    fn price(&mut self, steps: u64) -> Result<(), u32> {
        self.overhead = self.overhead.saturating_add(steps);
        self.within()
    }
    fn pixels(&mut self, steps: u64) -> Result<(), u32> {
        self.estimate = self.estimate.saturating_add(steps);
        self.within()
    }
    /// Count one draw with its instances, before any of them is read.
    fn draw(&mut self, instances: usize) -> Result<(), u32> {
        self.draws += 1;
        if self.draws > limits::DRAWS {
            return Err(error::DRAW_LIMIT);
        }
        self.instances += instances as u64;
        if self.instances > limits::INSTANCES {
            return Err(error::INSTANCE_LIMIT);
        }
        self.price(limits::INSTANCE * instances as u64)
    }
    /// Count the boxes that `rect` names, clipped to `bounds`, with `weight` steps a pixel. Frames have thousands
    /// of them, so what is the same for all is worked out once.
    #[inline(always)]
    fn boxes(&mut self, count: usize, weight: u64, bounds: Option<[u32; 4]>, at_it: &mut bool, rect: impl Fn(usize) -> Result<[i32; 4], u32>) -> Result<(), u32> {
        let bounds = bounds.unwrap_or_default().map(|v| v as i32);
        let room = |plan: &Plan| (limits::WORK - plan.work()) / weight;
        let (mut most, mut pixels, mut drawn) = (room(self), 0, 0);
        for n in 0..count {
            let r = rect(n)?;
            if r[2] < r[0] || r[3] < r[1] {
                return Err(error::BAD_RECT);
            }
            let (x0, y0) = (r[0].max(bounds[0]), r[1].max(bounds[1]));
            let (x1, y1) = (r[2].min(bounds[2]), r[3].min(bounds[3]));
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            if !*at_it {
                self.begin(at_it)?;
                most = room(self);
            }
            pixels += (x1 - x0) as u64 * (y1 - y0) as u64;
            if pixels > most {
                return Err(error::WORK_LIMIT);
            }
            drawn += 1;
        }
        self.estimate += pixels * weight;
        self.area += pixels;
        self.drawn += drawn;
        Ok(())
    }
    /// Count that the device begins on a target, if it is not at it.
    fn begin(&mut self, at_it: &mut bool) -> Result<(), u32> {
        if core::mem::replace(at_it, true) { Ok(()) } else { self.price(limits::PASS) }
    }
}

/// The distinct buffers of a stream.
struct Named {
    handles: [u64; limits::BUFFERS],
    count: usize,
}
impl Named {
    fn add(&mut self, plan: &mut Plan, buffer: u64, size: u64) -> Result<(), u32> {
        if self.handles[..self.count].contains(&buffer) {
            return Ok(());
        }
        if self.count == limits::BUFFERS {
            return Err(error::BUFFER_LIMIT);
        }
        self.handles[self.count] = buffer;
        self.count += 1;
        plan.buffer_bytes = plan.buffer_bytes.saturating_add(size);
        if plan.buffer_bytes > limits::BUFFER_BYTES { Err(error::BUFFER_LIMIT) } else { Ok(()) }
    }
}

fn area([x0, y0, x1, y1]: [u32; 4]) -> u64 {
    (x1 - x0) as u64 * (y1 - y0) as u64
}

/// The walk itself. On a refusal, `plan.commands` is the index of the command.
fn walk(words: &(impl Words + ?Sized), resolver: &impl Resolver, plan: &mut Plan) -> Result<(), u32> {
    let total = words.len();
    if total == 0 || total as u64 * 4 > limits::STREAM_BYTES {
        return Err(error::STREAM_LENGTH);
    }
    #[cfg(any(feature = "alloc", test))]
    let mut coverage_tables = CoverageTables::default();
    let mut target: Option<TargetInfo> = None;
    let mut target_handle = 0u64;
    let mut scissor = None;
    // Whether the device is at the target: it went there, and no copy or other target came since.
    let mut at_it = false;
    // Whether a blended draw came since BEGIN, whose copy a later one may share, and what the
    // draws were charged for the pixels between their boxes.
    #[cfg(any(feature = "alloc", test))]
    let mut blended = false;
    #[cfg(any(feature = "alloc", test))]
    let mut between = 0u64;
    let mut named = Named { handles: [0; limits::BUFFERS], count: 0 };
    #[cfg(any(feature = "alloc", test))]
    let mut data_buffers = [(0u64, 0u32); limits::BUFFERS];
    #[cfg(any(feature = "alloc", test))]
    let mut data_count = 0usize;
    // The bytes of the distinct coverage tables named in each data buffer: together at most
    // its data_bytes (`docs/gui/gpu-abi.md`, G5), so tables cannot reread the snapshot.
    #[cfg(any(feature = "alloc", test))]
    let mut table_bytes = [0u64; limits::BUFFERS];
    let mut at = 0usize;
    while at < total {
        if total - at < 2 {
            return Err(error::TRUNCATED);
        }
        let code = words.word(at);
        let len = words.word(at + 1) as usize;
        if len < 2 || len > total - at {
            return Err(error::TRUNCATED);
        }
        plan.price(limits::COMMAND)?;
        match code {
            #[cfg(any(feature = "alloc", test))]
            crate::draw::COMMAND => {
                use crate::draw as d;
                if len < d::HEADER { return Err(error::BAD_LENGTH); }
                let t = target.ok_or(error::NO_TARGET)?;
                let pipe = words.word(at + 2);
                if pipe & 0x8000_0000 != 0 { return Err(error::FILTERED_SAMPLER); }
                let weight = d::steps(pipe).ok_or(error::BAD_PIPELINE)?;
                let texture = handle_at(words, at + 4);
                let buffer = handle_at(words, at + 6);
                let bytes = words.word(at + 8);
                let count = words.word(at + 9) as usize;
                if len as u64 != d::HEADER as u64 + d::INSTANCE as u64 * count as u64 { return Err(error::BAD_LENGTH); }
                plan.draw(count)?;
                let source = if d::sampled(pipe) {
                    let s = resolver.source(texture).ok_or(error::BAD_HANDLE)?;
                    if texture == target_handle { return Err(error::SAMPLES_TARGET); }
                    if s.invalid { return Err(error::INVALID_TARGET); }
                    Some(s)
                } else {
                    if texture != 0 { return Err(d::PARAMETERS); }
                    None
                };
                // The data buffer's slot, for a coverage_spans draw.
                let data_slot = if pipe == pipeline::COVERAGE_SPANS {
                    let size = resolver.buffer_size(buffer).ok_or(error::BAD_HANDLE)?;
                    if bytes == 0 || bytes % 4 != 0 || bytes as u64 > size { return Err(error::BAD_RANGE); }
                    named.add(plan, buffer, size)?;
                    let i = if let Some(i) = data_buffers[..data_count].iter().position(|&(h,_)| h == buffer) { i }
                        else { let i = data_count; data_count += 1; data_buffers[i].0 = buffer; i };
                    let previous = data_buffers[i].1;
                    data_buffers[i].1 = previous.max(bytes);
                    plan.data_bytes += data_buffers[i].1 - previous;
                    i
                } else if buffer != 0 || bytes != 0 { return Err(d::PARAMETERS); } else { 0 };
                let mut union: Option<[u32; 4]> = None;
                let mut blend_rects = alloc::vec::Vec::new();
                for n in 0..count {
                    let base = at + d::HEADER + d::INSTANCE * n;
                    let rect = core::array::from_fn(|k| words.word(base + k) as i32);
                    let a: [u32; 16] = core::array::from_fn(|k| words.word(base + 4 + k));
                    if rect[2] < rect[0] || rect[3] < rect[1] { return Err(error::BAD_RECT); }
                    if !d::valid(pipe, &a, source) { return Err(d::PARAMETERS); }
                    if source.is_some_and(|s| !d::inside(pipe, rect, &a, s)) { return Err(error::SOURCE_RECT); }
                    if pipe == pipeline::COVERAGE_SPANS {
                        let start = a[4] as u64;
                        let rows = 8 * a[3] as u64;
                        if start + 4*(rows+1) > bytes as u64 { return Err(error::BAD_RANGE); }
                        let read = |i| resolver.buffer_word(buffer, start + 4*i);
                        let end = read(rows) as u64;
                        if start + 4*(rows+1) + 8*end > bytes as u64 { return Err(error::BAD_RANGE); }
                        if coverage_tables.insert([buffer, a[4] as u64, a[3] as u64]).map_err(|_| error::NO_MEMORY)? {
                            if read(0) != 0 { return Err(error::BAD_RANGE); }
                            table_bytes[data_slot] += 4*(rows+1) + 8*end;
                            if table_bytes[data_slot] > data_buffers[data_slot].1 as u64 { return Err(error::BAD_RANGE); }
                            for row in 0..rows {
                                let (lo, hi) = (read(row), read(row+1));
                                if lo > hi || hi as u64 > end { return Err(d::PARAMETERS); }
                                let mut previous = None;
                                for j in lo..hi {
                                    let offset = start + 4*(rows+1) + 8*j as u64;
                                    let x = resolver.buffer_word(buffer, offset);
                                    let winding = resolver.buffer_word(buffer, offset+4);
                                    if x & 0x7f800000 == 0x7f800000 || !matches!(winding, 1 | u32::MAX) { return Err(d::PARAMETERS); }
                                    let ordered = if x & 0x7fffffff == 0 { 0x80000000 } else if x >> 31 != 0 { !x } else { x ^ 0x80000000 };
                                    if previous.is_some_and(|p| p > ordered) { return Err(d::PARAMETERS); }
                                    previous = Some(ordered);
                                }
                            }
                        }
                    }
                    let Some(r) = d::clip(pipe, d::Instance { rect, params: a }, t.width, t.height, scissor) else { continue };
                    let steps = if pipe == pipeline::COVERAGE_SPANS {
                        let mut steps = 0u64;
                        for y in r[1]..r[3] {
                            // The clip is inside the glyph's box.
                            let row = a[4] as u64 + (y as i64 - a[1] as i32 as i64) as u64 * 32;
                            let crossings = (resolver.buffer_word(buffer, row + 32) - resolver.buffer_word(buffer, row)) as u64;
                            let one = (1 + crossings) * weight;
                            if one > limits::PIXEL { return Err(error::WORK_LIMIT); }
                            steps = steps.saturating_add(one * (r[2]-r[0]) as u64);
                        }
                        steps
                    } else if pipe == pipeline::BOX_FILTER {
                        let bin = (a[6] as u64).div_ceil(a[2] as u64) * (a[7] as u64).div_ceil(a[3] as u64);
                        let one = 16384 + bin * weight;
                        if one > limits::PIXEL { return Err(error::WORK_LIMIT); }
                        area(r).saturating_mul(one)
                    } else { area(r) * weight };
                    plan.begin(&mut at_it)?;
                    plan.pixels(steps)?;
                    plan.area += area(r);
                    plan.drawn += 1;
                    if d::blended(pipe) {
                        union = Some(match union { None => r, Some(u) => [u[0].min(r[0]),u[1].min(r[1]),u[2].max(r[2]),u[3].max(r[3])] });
                        blend_rects.try_reserve(1).map_err(|_| error::NO_MEMORY)?;
                        blend_rects.push(r);
                    }
                }
                if !d::disjoint(&blend_rects).map_err(|_| error::NO_MEMORY)? { return Err(d::OVERLAP); }
                if let Some(u) = union {
                    let slot = usize::from(t.format == crate::format::R8G8B8A8);
                    // Preserve pixel coordinates in the destination view.
                    plan.scratch[slot][0] = plan.scratch[slot][0].max(u[2]);
                    plan.scratch[slot][1] = plan.scratch[slot][1].max(u[3]);
                    let mut copied = area(u);
                    if core::mem::replace(&mut blended, true) {
                        let more = (t.width as u64 * t.height as u64).min(limits::COPY_BETWEEN).min(limits::COPIES_BETWEEN - between);
                        between += more;
                        copied += more;
                    }
                    plan.pixels(copied)?;
                }
            }
            cmd::BEGIN => {
                if len != 4 {
                    return Err(error::BAD_LENGTH);
                }
                let handle = handle_at(words, at + 2);
                target = Some(resolver.target(handle).ok_or(error::BAD_HANDLE)?);
                at_it &= handle == target_handle;
                target_handle = handle;
                scissor = None;
                #[cfg(any(feature = "alloc", test))]
                { blended = false; }
            }
            cmd::CLEAR => {
                if len != 3 {
                    return Err(error::BAD_LENGTH);
                }
                let t = target.ok_or(error::NO_TARGET)?;
                plan.draw(1)?;
                if let Some(rect) = clipped([0, 0, t.width as i32, t.height as i32], t.width, t.height, scissor) {
                    if scissor.is_some() {
                        plan.drawn += 1;
                    } else {
                        // The device begins again, with a target of that color.
                        at_it = false;
                    }
                    plan.begin(&mut at_it)?;
                    plan.pixels(area(rect))?;
                    plan.area += area(rect);
                }
            }
            cmd::DRAW | cmd::DRAW_BUFFER | cmd::DRAW_SAMPLED => {
                let header = match code { cmd::DRAW => 5, cmd::DRAW_BUFFER => 8, _ => 6 };
                if len < header {
                    return Err(if code == cmd::DRAW_BUFFER && len >= 5 { error::BAD_LENGTH } else { error::TRUNCATED });
                }
                let t = target.ok_or(error::NO_TARGET)?;
                let raw = words.word(at + 2);
                let pipe = raw & 0x7FFF_FFFF;
                let weight = pipeline::steps(pipe).ok_or(error::BAD_PIPELINE)?;
                if raw & 0x8000_0000 != 0 {
                    return Err(error::FILTERED_SAMPLER);
                }
                if pipe == pipeline::PROBE_INT || pipeline::samples(pipe) != (code == cmd::DRAW_SAMPLED) {
                    return Err(error::WRONG_COMMAND);
                }
                // Words of an instance that are in the stream.
                let (each, count) = match code { cmd::DRAW => (4, words.word(at + 4)), cmd::DRAW_BUFFER => (0, words.word(at + 7)), _ => (6, words.word(at + 5)) };
                let count = count as usize;
                if len as u64 != header as u64 + each as u64 * count as u64 {
                    return Err(error::BAD_LENGTH);
                }
                let (mut source, mut buffer, mut offset) = (None, 0, 0);
                if code == cmd::DRAW_BUFFER {
                    buffer = handle_at(words, at + 4);
                    offset = words.word(at + 6) as u64;
                    let size = resolver.buffer_size(buffer).ok_or(error::BAD_HANDLE)?;
                    if offset % 16 != 0 || offset + 16 * count as u64 > size {
                        return Err(error::BAD_RANGE);
                    }
                    named.add(plan, buffer, size)?;
                } else if code == cmd::DRAW_SAMPLED {
                    let texture = handle_at(words, at + 3);
                    let s = resolver.source(texture).ok_or(error::BAD_HANDLE)?;
                    if texture == target_handle {
                        return Err(error::SAMPLES_TARGET);
                    }
                    if s.invalid {
                        return Err(error::INVALID_TARGET);
                    }
                    source = Some(s);
                }
                plan.draw(count)?;
                let bounds = clipped([0, 0, t.width as i32, t.height as i32], t.width, t.height, scissor);
                let named = |n: usize, k: usize| words.word(at + header + each * n + k) as i32;
                match source {
                    None if code == cmd::DRAW => plan.boxes(count, weight, bounds, &mut at_it, |n| Ok(core::array::from_fn(|k| named(n, k))))?,
                    None => plan.boxes(count, weight, bounds, &mut at_it, |n| Ok(resolver.buffer_rect(buffer, offset + 16 * n as u64)))?,
                    Some(s) => plan.boxes(count, weight, bounds, &mut at_it, |n| {
                        let rect: [i32; 4] = core::array::from_fn(|k| named(n, k));
                        let inside = |k: usize, side: u32| {
                            let first = named(n, 4 + k);
                            first >= 0 && first as i64 + rect[k + 2] as i64 - rect[k] as i64 <= side as i64
                        };
                        // A box without a pixel reads none, and `boxes` refuses one that is turned around.
                        if rect[2] > rect[0] && rect[3] > rect[1] && !(inside(0, s.width) && inside(1, s.height)) {
                            return Err(error::SOURCE_RECT);
                        }
                        Ok(rect)
                    })?,
                }
            }
            cmd::COPY => {
                if len != 12 {
                    return Err(error::BAD_LENGTH);
                }
                let source = handle_at(words, at + 2);
                let destination = handle_at(words, at + 8);
                let s = resolver.source(source).ok_or(error::BAD_HANDLE)?;
                let d = resolver.target(destination).ok_or(error::BAD_HANDLE)?;
                if s.format != d.format {
                    return Err(error::FORMAT_MISMATCH);
                }
                if s.invalid {
                    return Err(error::INVALID_TARGET);
                }
                let r = [4, 5, 6, 7, 10, 11].map(|k| words.word(at + k));
                let inside = |first: u32, count: u32, side: u32| first as u64 + count as u64 <= side as u64;
                if r[2] > 0 && r[3] > 0 && !(inside(r[0], r[2], s.width) && inside(r[1], r[3], s.height)) {
                    return Err(error::SOURCE_RECT);
                }
                plan.draw(1)?;
                if let Some(c) = copy_clip(r, [s.width, s.height], [d.width, d.height]) {
                    let staged = source == destination && copy_overlaps(c);
                    if staged {
                        let slot = &mut plan.scratch[usize::from(d.format == crate::format::R8G8B8A8)];
                        slot[0] = slot[0].max(c[2]);
                        slot[1] = slot[1].max(c[3]);
                    }
                    // A copy stands by itself, and a draw after it begins on its target again.
                    at_it = false;
                    plan.price(limits::PASS)?;
                    let pixels = c[2] as u64 * c[3] as u64;
                    plan.pixels(if staged { 2 * pixels } else { pixels })?;
                    plan.area += pixels;
                    plan.copied += 1;
                }
            }
            cmd::SCISSOR => {
                if len != 6 {
                    return Err(error::BAD_LENGTH);
                }
                if target.is_none() {
                    return Err(error::NO_TARGET);
                }
                let r = [2, 3, 4, 5].map(|k| words.word(at + k) as i32);
                if r[2] < r[0] || r[3] < r[1] {
                    return Err(error::BAD_RECT);
                }
                scissor = Some(r);
            }
            cmd::PROBE => {
                if len != 24 {
                    return Err(error::BAD_LENGTH);
                }
                let t = target.ok_or(error::NO_TARGET)?;
                let a = core::array::from_fn(|i| words.word(at + 8 + i));
                if !crate::probe::valid(words.word(at + 2), words.word(at + 3), &a) {
                    return Err(error::BAD_PROBE);
                }
                let r = [4, 5, 6, 7].map(|k| words.word(at + k) as i32);
                if r[2] < r[0] || r[3] < r[1] {
                    return Err(error::BAD_RECT);
                }
                plan.draw(1)?;
                if let Some(r) = clipped(r, t.width, t.height, scissor) {
                    plan.begin(&mut at_it)?;
                    plan.pixels(area(r) * crate::probe::STEPS)?;
                    plan.area += area(r);
                    plan.drawn += 1;
                }
            }
            _ => return Err(error::UNKNOWN_COMMAND),
        }
        at += len;
        plan.commands += 1;
    }
    Ok(())
}

/// Encoders for the commands, for userspace and tests.
pub mod encode {
    use super::cmd;

    pub fn begin(out: &mut impl Extend<u32>, target: u64) {
        out.extend([cmd::BEGIN, 4, target as u32, (target >> 32) as u32]);
    }

    pub fn clear(out: &mut impl Extend<u32>, colour: u32) {
        out.extend([cmd::CLEAR, 3, colour]);
    }

    /// `rects` are `(x0, y0, x1, y1)`.
    pub fn draw(out: &mut impl Extend<u32>, pipeline: u32, colour: u32, rects: &[[i32; 4]]) {
        out.extend([cmd::DRAW, 5 + 4 * rects.len() as u32, pipeline, colour, rects.len() as u32]);
        for r in rects {
            out.extend(r.iter().map(|&v| v as u32));
        }
    }

    pub fn draw_buffer(out: &mut impl Extend<u32>, pipeline: u32, colour: u32, buffer: u64, offset: u32, count: u32) {
        out.extend([cmd::DRAW_BUFFER, 8, pipeline, colour, buffer as u32, (buffer >> 32) as u32, offset, count]);
    }

    /// `rect` is `(sx, sy, w, h)` of `source`; it lands at `point` of `destination`.
    pub fn copy(out: &mut impl Extend<u32>, source: u64, rect: [u32; 4], destination: u64, point: [u32; 2]) {
        out.extend([cmd::COPY, 12, source as u32, (source >> 32) as u32, rect[0], rect[1], rect[2], rect[3]]);
        out.extend([destination as u32, (destination >> 32) as u32, point[0], point[1]]);
    }

    /// `instances` are `(x0, y0, x1, y1, sx, sy)`.
    pub fn draw_sampled(out: &mut impl Extend<u32>, pipeline: u32, texture: u64, instances: &[[i32; 6]]) {
        out.extend([cmd::DRAW_SAMPLED, 6 + 6 * instances.len() as u32, pipeline, texture as u32, (texture >> 32) as u32, instances.len() as u32]);
        for i in instances {
            out.extend(i.iter().map(|&v| v as u32));
        }
    }
}

/// Target and scissor intersection, shared by validation and geometry translation.
pub fn clipped(
    r: [i32; 4],
    width: u32,
    height: u32,
    scissor: Option<[i32; 4]>,
) -> Option<[u32; 4]> {
    let r = if let Some(s) = scissor {
        [
            r[0].max(s[0]),
            r[1].max(s[1]),
            r[2].min(s[2]),
            r[3].min(s[3]),
        ]
    } else {
        r
    };
    clip(r, width, height)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    struct One {
        target: u64,
        width: u32,
        height: u32,
        invalid: bool,
        buffers: Vec<(u64, u64)>,
        textures: Vec<(u64, SourceInfo)>,
    }

    impl Resolver for One {
        fn target(&self, handle: u64) -> Option<TargetInfo> {
            (handle == self.target).then_some(TargetInfo { width: self.width, height: self.height, invalid: self.invalid, format: crate::format::B8G8R8A8 })
        }
        fn source(&self, handle: u64) -> Option<SourceInfo> {
            if handle == self.target {
                return Some(SourceInfo { width: self.width, height: self.height, format: crate::format::B8G8R8A8, invalid: self.invalid });
            }
            self.textures.iter().find(|t| t.0 == handle).map(|t| t.1)
        }
        fn buffer_size(&self, handle: u64) -> Option<u64> {
            self.buffers.iter().find(|b| b.0 == handle).map(|b| b.1)
        }
        fn buffer_rect(&self, _handle: u64, _offset: u64) -> [i32; 4] {
            [0, 0, 1, 1]
        }
    }

    fn one() -> One {
        One { target: 0x1234_5678_9abc, width: 64, height: 32, invalid: false, buffers: Vec::new(), textures: Vec::new() }
    }

    #[test]
    fn a_clear_and_a_draw_are_planned() {
        let r = one();
        let mut s = Vec::new();
        encode::begin(&mut s, r.target);
        encode::clear(&mut s, 0xff00_00ff);
        encode::draw(&mut s, pipeline::SOLID, 1, &[[-5, -5, 10, 10], [60, 30, 100, 100], [3, 3, 3, 9]]);
        let plan = validate(&s[..], &r).unwrap();
        assert_eq!(plan.commands, 3);
        assert_eq!(plan.draws, 2);
        assert_eq!(plan.instances, 4);
        assert_eq!(plan.area, 64 * 32 + 100 + 8);
        assert_eq!(plan.estimate, plan.area);
        // The third rectangle is empty: two of the three keep pixels.
        assert_eq!(plan.drawn, 2);
    }

    #[test]
    fn refusals_name_their_command() {
        let r = one();
        let mut s = Vec::new();
        encode::begin(&mut s, r.target);
        encode::clear(&mut s, 0);
        encode::draw(&mut s, pipeline::SOLID, 1, &[[5, 5, 4, 9]]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 2, error: error::BAD_RECT }));

        let mut s = Vec::new();
        encode::clear(&mut s, 0);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::NO_TARGET }));

        let mut s = Vec::new();
        encode::begin(&mut s, r.target + 1);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::BAD_HANDLE }));

        let mut s = Vec::new();
        encode::begin(&mut s, r.target);
        s.extend([99, 2]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 1, error: error::UNKNOWN_COMMAND }));

        let mut s = Vec::new();
        encode::begin(&mut s, r.target);
        s.extend([cmd::CLEAR, 9, 0]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 1, error: error::TRUNCATED }));

        let mut s = Vec::new();
        encode::begin(&mut s, r.target);
        encode::draw(&mut s, pipeline::LINE, 1, &[[0, 0, 1, 1]]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 1, error: error::BAD_PIPELINE }));
        assert_eq!(validate(&[][..], &r), Err(Refusal { index: 0, error: error::STREAM_LENGTH }));
    }

    #[test]
    fn limits_refuse_the_command_that_passes_them() {
        let r = One { target: 7, width: 16_384, height: 16_384, invalid: false, buffers: std::vec![(9, 40 << 20), (10, 30 << 20)], textures: Vec::new() };
        let mut s = Vec::new();
        encode::begin(&mut s, 7);
        for _ in 0..limits::DRAWS {
            encode::draw(&mut s, pipeline::SOLID, 0, &[]);
        }
        assert!(validate(&s[..], &r).is_ok());
        encode::draw(&mut s, pipeline::SOLID, 0, &[]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: limits::DRAWS as u32 + 1, error: error::DRAW_LIMIT }));

        let mut s = Vec::new();
        encode::begin(&mut s, 7);
        for _ in 0..7 {
            encode::clear(&mut s, 0);
        }
        // Eight 16384x16384 clears are 2^31 fragment-steps, and then there are the commands.
        assert_eq!(validate(&s[..], &r).unwrap().estimate, limits::WORK / 8 * 7);
        encode::clear(&mut s, 0);
        let refusal = validate(&s[..], &r).unwrap_err();
        assert_eq!(refusal, Refusal { index: 8, error: error::WORK_LIMIT });
        assert!(refusal.is_work_limit());

        let mut s = Vec::new();
        encode::begin(&mut s, 7);
        encode::draw_buffer(&mut s, pipeline::SOLID, 0, 9, 0, 1);
        encode::draw_buffer(&mut s, pipeline::SOLID, 0, 9, 16, 1);
        assert_eq!(validate(&s[..], &r).unwrap().buffer_bytes, 40 << 20);
        encode::draw_buffer(&mut s, pipeline::SOLID, 0, 10, 0, 1);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 3, error: error::BUFFER_LIMIT }));

        let mut s = Vec::new();
        encode::begin(&mut s, 7);
        encode::draw_buffer(&mut s, pipeline::SOLID, 0, 9, 8, 1);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 1, error: error::BAD_RANGE }));
    }

    #[test]
    fn an_invalid_target_may_be_drawn_into() {
        let r = One { invalid: true, ..one() };
        let mut s = Vec::new();
        encode::begin(&mut s, r.target);
        encode::draw(&mut s, pipeline::SOLID, 1, &[[0, 0, 4, 4]]);
        encode::clear(&mut s, 0);
        encode::draw(&mut s, pipeline::SOLID, 1, &[[1, 1, 2, 2]]);
        let plan = validate(&s[..], &r).unwrap();
        assert_eq!(plan.draws, 3);
        assert_eq!(plan.area, 16 + 64 * 32 + 1);
    }

    fn with_textures() -> One {
        let tex = |w, h, format, invalid| SourceInfo { width: w, height: h, format, invalid };
        One {
            textures: std::vec![
                (0x51, tex(10, 6, crate::format::B8G8R8A8, false)),
                (0x52, tex(4, 4, crate::format::R8G8B8A8, false)),
                (0x53, tex(4, 4, crate::format::B8G8R8A8, true)),
                (0x54, tex(64, 2, crate::format::R8, false)),
            ],
            ..one()
        }
    }

    #[test]
    fn copies_are_clipped_counted_and_staged_when_they_overlap() {
        let r = with_textures();
        let mut s = Vec::new();
        // Before any BEGIN: at x 60 clipped by the target to 4x5.
        encode::copy(&mut s, 0x51, [3, 1, 7, 5], r.target, [60, 0]);
        // Within the target, overlapping: staged.
        encode::copy(&mut s, r.target, [0, 0, 10, 10], r.target, [5, 5]);
        // Within the target, disjoint: direct.
        encode::copy(&mut s, r.target, [0, 0, 4, 4], r.target, [10, 0]);
        // Clipped away: counted, with no pixel copied.
        encode::copy(&mut s, 0x51, [6, 0, 4, 4], r.target, [64, 0]);
        let plan = validate(&s[..], &r).unwrap();
        assert_eq!(plan.draws, 4);
        assert_eq!(plan.instances, 4);
        assert_eq!(plan.area, 4 * 5 + 100 + 16);
        assert_eq!(plan.estimate, 20 + 2 * 100 + 16);
        assert_eq!(plan.scratch, [[10, 10], [0, 0]]);
        assert_eq!(plan.drawn, 0);
        assert_eq!(copy_clip([3, 1, 8, 9, 60, 0], [10, 6], [64, 32]), Some([3, 1, 4, 5, 60, 0]));
        assert_eq!(copy_clip([0, 0, 8, 8, 0, 0], [10, 6], [64, 32]), Some([0, 0, 8, 6, 0, 0]));
        assert_eq!(copy_clip([10, 0, 1, 1, 0, 0], [10, 6], [64, 32]), None);
        assert_eq!(copy_clip([0, 0, 1, 1, 64, 0], [10, 6], [64, 32]), None);
        assert_eq!(copy_clip([u32::MAX, 0, u32::MAX, 1, 0, 0], [10, 6], [64, 32]), None);
        assert!(copy_overlaps([0, 0, 10, 10, 5, 5]) && !copy_overlaps([0, 0, 4, 4, 4, 0]) && copy_overlaps([1, 0, 4, 1, 0, 0]));
    }

    #[test]
    fn copy_refusals() {
        let r = with_textures();
        let mut s = Vec::new();
        encode::copy(&mut s, 0x52, [0, 0, 1, 1], r.target, [0, 0]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::FORMAT_MISMATCH }));
        let mut s = Vec::new();
        encode::copy(&mut s, 0x53, [0, 0, 1, 1], r.target, [0, 0]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::INVALID_TARGET }));
        let mut s = Vec::new();
        encode::copy(&mut s, r.target, [0, 0, 1, 1], 0x51, [0, 0]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::BAD_HANDLE }));
        let mut s = Vec::new();
        encode::copy(&mut s, 0x99, [0, 0, 1, 1], r.target, [0, 0]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::BAD_HANDLE }));
        let mut s = Vec::new();
        s.extend([cmd::COPY, 11, 0x51, 0, 0, 0, 1, 1, r.target as u32, (r.target >> 32) as u32, 0]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::BAD_LENGTH }));
    }

    #[test]
    fn sampled_draws_clip_to_the_target() {
        let r = with_textures();
        let mut s = Vec::new();
        encode::begin(&mut s, r.target);
        // 10x6 texture placed at (-2, 3): pixel (x, y) reads texel (x + 2, y - 3). The second has no pixel.
        encode::draw_sampled(&mut s, pipeline::COPY, 0x51, &[[-2, 3, 8, 9, 0, 0], [0, 0, 0, 5, 90, 90]]);
        let plan = validate(&s[..], &r).unwrap();
        assert_eq!(plan.area, 8 * 6);
        assert_eq!(plan.drawn, 1);
        assert_eq!(plan.instances, 2);
        assert_eq!(sampled_clip([-100, -100, 100, 100, -98, -103], 64, 32, 10, 6), Some([0, 3, 8, 9]));
        assert_eq!(sampled_clip([60, 30, 70, 40, 0, 0], 64, 32, 10, 6), Some([60, 30, 64, 32]));
        assert_eq!(sampled_clip([0, 0, 4, 4, 10, 0], 64, 32, 10, 6), None);
        assert_eq!(sampled_clip([i32::MIN, i32::MIN, i32::MAX, i32::MAX, i32::MAX, i32::MAX], 64, 32, 10, 6), None);
    }

    #[test]
    fn sampled_draw_refusals() {
        let r = with_textures();
        let refusal = |body: &dyn Fn(&mut Vec<u32>)| {
            let mut s = Vec::new();
            encode::begin(&mut s, r.target);
            body(&mut s);
            validate(&s[..], &r).unwrap_err()
        };
        let at1 = |error| Refusal { index: 1, error };
        assert_eq!(refusal(&|s| encode::draw_sampled(s, pipeline::SOLID, 0x51, &[])), at1(error::WRONG_COMMAND));
        assert_eq!(refusal(&|s| encode::draw(s, pipeline::COPY, 0, &[[0, 0, 1, 1]])), at1(error::WRONG_COMMAND));
        assert_eq!(refusal(&|s| encode::draw_buffer(s, pipeline::COPY, 0, 9, 0, 1)), at1(error::WRONG_COMMAND));
        assert_eq!(refusal(&|s| encode::draw_sampled(s, pipeline::COPY_SCALED, 0x51, &[])), at1(error::BAD_PIPELINE));
        assert_eq!(refusal(&|s| encode::draw_sampled(s, pipeline::COPY, r.target, &[])), at1(error::SAMPLES_TARGET));
        assert_eq!(refusal(&|s| encode::draw_sampled(s, pipeline::COPY, 0x53, &[])), at1(error::INVALID_TARGET));
        assert_eq!(refusal(&|s| encode::draw_sampled(s, pipeline::COPY, 0x77, &[])), at1(error::BAD_HANDLE));
        assert_eq!(refusal(&|s| encode::draw_sampled(s, pipeline::COPY, 0x51, &[[3, 0, 2, 1, 0, 0]])), at1(error::BAD_RECT));
        assert_eq!(refusal(&|s| s.extend([cmd::DRAW_SAMPLED, 7, pipeline::COPY, 0x51, 0, 1, 0])), at1(error::BAD_LENGTH));
        let mut s = Vec::new();
        encode::draw_sampled(&mut s, pipeline::COPY, 0x51, &[]);
        assert_eq!(validate(&s[..], &r), Err(Refusal { index: 0, error: error::NO_TARGET }));
    }

    #[test]
    fn clipping_keeps_only_the_target() {
        assert_eq!(clip([-10, -10, 5, 5], 4, 4), Some([0, 0, 4, 4]));
        assert_eq!(clip([4, 0, 9, 9], 4, 4), None);
        assert_eq!(clip([i32::MIN, i32::MIN, i32::MAX, i32::MAX], 7, 3), Some([0, 0, 7, 3]));
    }
}

#[cfg(test)]
mod profile_tests {
    extern crate std;
    use self::std::vec::Vec;
    use super::*;
    struct Resources;
    impl Resolver for Resources {
        fn target(&self, h: u64) -> Option<TargetInfo> {
            if h == 1 {
                Some(TargetInfo {
                    width: 16384,
                    height: 3,
                    format: 0,
                    invalid: false,
                })
            } else {
                None
            }
        }
        fn source(&self, h: u64) -> Option<SourceInfo> {
            if h == 2 {
                Some(SourceInfo {
                    width: 16384,
                    height: 3,
                    format: 0,
                    invalid: false,
                })
            } else {
                None
            }
        }
        fn buffer_size(&self, h: u64) -> Option<u64> {
            if h == 3 {
                Some(16)
            } else {
                None
            }
        }
        fn buffer_rect(&self, _h: u64, _o: u64) -> [i32; 4] {
            [0, 0, 16384, 3]
        }
    }
    fn probe(s: &mut Vec<u32>, r: [u32; 4]) {
        s.extend([7, 24, 0, 0]);
        s.extend(r);
        s.extend([0; 16]);
    }
    #[test]
    fn scissor_accounts_for_clear_draw_and_probe_geometry() {
        let mut s = Vec::new();
        encode::begin(&mut s, 1);
        s.extend([8, 6, 3, 1, 10, 3]);
        encode::clear(&mut s, 0);
        encode::draw(&mut s, 0, 0, &[[0, 0, 16384, 3]]);
        probe(&mut s, [0, 0, 16384, 3]);
        let p = validate(&s[..], &Resources).unwrap();
        assert_eq!((p.draws, p.instances, p.area, p.drawn), (3, 3, 42, 3));
        assert_eq!(p.estimate, 14 * 65536 + 28);
        encode::begin(&mut s, 1);
        encode::clear(&mut s, 0);
        let p = validate(&s[..], &Resources).unwrap();
        assert_eq!(p.area, 42 + 49152);
        assert_eq!(p.drawn, 3);
    }
    #[test]
    fn filtered_modifier_is_refused_for_drawing_commands() {
        for (cmd, tail) in [
            (3, &[0, 1, 0, 0, 1, 1][..]),
            (4, &[0, 3, 0, 0, 1][..]),
            (6, &[2, 0, 1, 0, 0, 1, 1, 0, 0][..]),
        ] {
            let mut s = Vec::new();
            encode::begin(&mut s, 1);
            s.extend([
                cmd,
                3 + tail.len() as u32,
                0x80000000 | if cmd == 6 { 1 } else { 0 },
            ]);
            s.extend_from_slice(tail);
            let r = validate(&s[..], &Resources).unwrap_err();
            assert_eq!((r.index, r.error), (1, 19));
        }
    }
    #[test]
    fn probe_work_limit_is_exact_and_invalid_operands_are_refused() {
        // Two rows of 16384 pixels are 2^31 steps. Two commands, an instance, and a pass take nine of the pixels.
        let mut s = Vec::new();
        encode::begin(&mut s, 1);
        probe(&mut s, [0, 0, 16384, 1]);
        let plan = validate(&s[..], &Resources).unwrap();
        assert_eq!((plan.estimate, plan.overhead), (1 << 30, limits::PASS + 2 * limits::COMMAND + limits::INSTANCE));
        probe(&mut s, [0, 1, 16375, 2]);
        assert!(validate(&s[..], &Resources).is_ok());
        s.truncate(28);
        probe(&mut s, [0, 1, 16376, 2]);
        assert_eq!(
            validate(&s[..], &Resources),
            Err(Refusal {
                index: 2,
                error: 12
            })
        );
        s.truncate(28);
        s[6] = 25;
        assert_eq!(
            validate(&s[..], &Resources),
            Err(Refusal {
                index: 1,
                error: 18
            })
        );
        s[6] = 0;
        s[27] = 1;
        assert_eq!(
            validate(&s[..], &Resources),
            Err(Refusal {
                index: 1,
                error: 18
            })
        );
    }
}
