//! VirGL command buffers: the context's fixed state, the catalogue's programs, and the
//! translation of a validated BGL stream (`gpu_abi::stream`).
//!
//! Every command is encoded from the VirGL protocol header's layout for it (field
//! positions named in the comments). The state objects are Breenix's deterministic
//! rendering profile (`docs/gui/gpu.md` section 1.5): single sample, no blending, no
//! dithering, every colour channel written, no depth or stencil test, no culling, pixel
//! centres at half-integers. Programs are written from the TGSI documentation's
//! instruction, declaration and semantic definitions, in the text form the device was
//! seen to accept; each records how many tokens it translates to, counted from the
//! one-token-per-structure layout of TGSI's binary form (`p_shader_tokens.h`). Each
//! program's derivation and each grammar fact it relies on, with the experiment that
//! showed it, is in `docs/gui/provenance/gpu-core.md`.

#[cfg(any(target_os = "none", target_os = "breenix"))]
use crate::gpu::rows::Rows;
#[cfg(not(any(target_os = "none", target_os = "breenix")))]
#[allow(dead_code)]
#[path = "../rows.rs"]
mod host_rows;
#[cfg(not(any(target_os = "none", target_os = "breenix")))]
use host_rows::Rows;
use alloc::vec::Vec;

use gpu_abi::float::{ratio_bits, scaled_int_bits};
use gpu_abi::breengel::{blend::Group, paint};
use gpu_abi::stream::{self, cmd as bgl, TargetInfo, Words};

use super::wire::{self, ccmd, cmd0, obj, pipe};
#[path = "pipelines/mod.rs"]
mod pipelines;
#[path = "paints/mod.rs"]
mod paints;
#[path = "profile/mod.rs"]
mod profile;
#[path = "shader_chunks.rs"]
mod shader_chunks;
/// The catalogue's fragment programs and `probe_int`'s, which the SVGA backend translates.
pub use pipelines::CATALOGUE as PIPELINE_PROGRAMS;
pub use profile::PROGRAMS as PROFILE_PROGRAMS;
use crate::gpu::dma::WordBuf;

/// The most words one SUBMIT_3D carries: 16 frames.
pub const CHUNK_WORDS: usize = 16 * 1024;

/// Rectangles per inline vertex write: six two-float vertices each, 48 KiB in all.
pub const RECTS_PER_WRITE: usize = 1024;
/// The vertex buffer's size in bytes.
pub const VERTEX_BUFFER_BYTES: u32 = (RECTS_PER_WRITE * 48) as u32;
/// The catalogue occupies bytes 0..16*48 in the context's fixed vertex buffer.
pub const FIXED_QUAD_OFFSET: u32 = RENDERING_PIPELINES * 48;

/// Viewport half-size: the viewport spans [0, 16384) on both axes, so a vertex at
/// integer pixel coordinate `p` has the clip coordinate `(p - 8192) / 8192`, which
/// binary32 holds exactly, and the viewport maps back to exactly `p`.
const HALF: i64 = 8192;
const HALF_SHIFT: u32 = 13;

/// A VirGL command buffer split into SUBMIT_3D-sized chunks, never splitting a command.
pub struct Enc {
    chunks: Vec<WordBuf>,
    cur: WordBuf,
    oom: bool,
    sizing: Option<(usize, u64)>,
    prefix_bytes: u64,
    vertices: Option<WordBuf>,
    vertex_words: usize,
    fixed_quad: bool,
}

impl Enc {
    pub fn new() -> Enc {
        Enc { chunks: Vec::new(), cur: WordBuf::new(), oom: false, sizing: None, prefix_bytes: 0, vertices: None, vertex_words: 0, fixed_quad: false }
    }

    /// Count the same command boundaries without allocating command frames.
    pub fn size_only() -> Enc {
        let mut enc = Self::new();
        enc.sizing = Some((0, 0));
        enc
    }

    /// Draw short unflipped streams with a fixed six-vertex quad. The viewport
    /// places each rectangle while the geometry stays immutable.
    pub fn fixed_quads(&mut self) { self.fixed_quad = true; }

    /// Rounded frame bytes for a sizing pass, or failure for an unencodable command.
    pub fn backing_bytes(&self) -> Option<u64> {
        let (words, bytes) = self.sizing?;
        (!self.oom).then_some(self.prefix_bytes + bytes + (words * 4).div_ceil(super::super::PAGE) as u64 * super::super::PAGE as u64)
    }

    /// Complete the preceding rendering before its vertex storage is reused. TRANSFER3D
    /// has the inline-write layout through box depth, then backing offset and direction
    /// (virgl_protocol.h, VIRGL_TRANSFER3D_*). Read the last written target: reading an
    /// earlier target does not complete later draws on Parallels (provenance B23).
    pub fn completion_read(&mut self, target: u32, pitch: u32) {
        self.cmd(ccmd::TRANSFER3D, 0, &[
            target, 0, wire::transfer::READ, pitch, 0, 0, 0, 0, 1, 1, 1,
            0, wire::transfer::FROM_HOST,
        ]);
        self.cmd(ccmd::END_TRANSFERS, 0, &[]);
    }

    /// Append one command: its header and `payload` (at most `CMD0_MAX_LEN` words).
    fn cmd(&mut self, command: u32, object: u32, payload: &[u32]) {
        self.cmd_with(command, object, payload, &[]);
    }

    /// Append one command whose payload is `head` then `tail`.
    fn cmd_with(&mut self, command: u32, object: u32, head: &[u32], tail: &[u32]) {
        let Some(len) = head.len().checked_add(tail.len()) else { self.oom = true; return; };
        self.cmd_iter(command, object, len, head.iter().chain(tail).copied());
    }

    fn cmd_iter(&mut self, command: u32, object: u32, len: usize, payload: impl Iterator<Item = u32>) {
        let Some(len) = (len <= wire::CMD0_MAX_LEN as usize).then_some(len) else {
            self.oom = true;
            return;
        };
        if 1 + len > CHUNK_WORDS {
            self.oom = true;
            return;
        }
        if let Some((words, bytes)) = self.sizing.as_mut() {
            if *words > 0 && *words + 1 + len > CHUNK_WORDS {
                *bytes += (*words * 4).div_ceil(super::super::PAGE) as u64 * super::super::PAGE as u64;
                *words = 0;
            }
            *words += 1 + len;
            return;
        }
        if self.cur.len() > 0 && self.cur.len() + 1 + len > CHUNK_WORDS {
            if self.chunks.try_reserve(1).is_err() {
                self.oom = true;
                return;
            }
            let full = core::mem::replace(&mut self.cur, WordBuf::new());
            self.chunks.push(full);
        }
        let mut ok = self.cur.push(cmd0(command, object, len as u32));
        for w in payload {
            ok &= self.cur.push(w);
        }
        if !ok {
            self.oom = true;
        }
    }

    /// Collect a submission's vertices and upload them before any of its draws. Commands
    /// cannot consume a region while a later inline write is still changing that region.
    /// Range discard also separates a reused region from the renderer's prior vertex reads;
    /// on Parallels, usage 0 can overwrite those reads even after its native fence.
    fn begin_vertices(&mut self) {
        self.vertices = Some(WordBuf::new());
        self.vertex_words = 0;
    }

    fn end_vertices(&mut self, resource: u32, offset: u32) {
        let Some(vertices) = self.vertices.take() else { return };
        if self.oom || self.vertex_words == 0 { return; }
        let mut prefix = if self.sizing.is_some() { Enc::size_only() } else { Enc::new() };
        let mut first = 0;
        while first < self.vertex_words {
            let count = (self.vertex_words - first).min(RECTS_PER_WRITE * 12);
            let usage = wire::transfer::WRITE | if self.fixed_quad { 0 } else { wire::transfer::DISCARD_RANGE };
            let head = [resource, 0, usage, 0, 0, offset + first as u32 * 4, 0, 0, count as u32 * 4, 1, 1];
            prefix.cmd_iter(ccmd::RESOURCE_INLINE_WRITE, 0, head.len() + count,
                head.into_iter().chain((first..first + count).map(|i| vertices.word(i))));
            first += count;
        }
        self.oom |= prefix.oom;
        if self.sizing.is_some() {
            let (words, bytes) = self.sizing.unwrap();
            let (prefix_words, prefix_bytes) = prefix.sizing.unwrap();
            if bytes == 0 && prefix_bytes == 0 && words + prefix_words <= CHUNK_WORDS {
                self.sizing = Some((words + prefix_words, 0));
            } else {
                self.prefix_bytes += prefix.backing_bytes().unwrap_or(0);
            }
        } else if self.chunks.is_empty() && prefix.chunks.is_empty()
            && self.cur.len() + prefix.cur.len() <= CHUNK_WORDS {
            for i in 0..self.cur.len() {
                if !prefix.cur.push(self.cur.word(i)) { self.oom = true; break; }
            }
            self.cur = prefix.cur;
        } else if let Some(mut chunks) = prefix.finish() {
            chunks.append(&mut self.chunks);
            self.chunks = chunks;
        } else {
            self.oom = true;
        }
    }

    /// The chunks, or `None` when a frame could not be allocated.
    pub fn finish(mut self) -> Option<Vec<WordBuf>> {
        if self.oom {
            return None;
        }
        if self.cur.len() > 0 {
            self.chunks.try_reserve(1).ok()?;
            self.chunks.push(self.cur);
        }
        Some(self.chunks)
    }
}

/// A program's TGSI text and token capacity (including optional flow-label tokens).
pub struct Program {
    pub kind: u32,
    pub text: &'static [u8],
    pub tokens: u32,
}

/// `solid`'s vertex program: input 0 moves to the POSITION output, then END.
///
/// Tokens: header and processor (2); `DCL IN[0]`, a declaration and its range (2);
/// `DCL OUT[0], POSITION`, a declaration, its range and its semantic (3); `MOV`, an
/// instruction with one destination and one source register (3); `END` (1). 11 in all.
pub const SOLID_VS: Program = Program {
    kind: pipe::SHADER_VERTEX,
    text: b"VERT\nDCL IN[0]\nDCL OUT[0], POSITION\nMOV OUT[0], IN[0]\nEND\n\0",
    tokens: 11,
};

/// `solid`'s fragment program: constant 0, the draw's colour, moves to the COLOR output,
/// then END.
///
/// Tokens: header and processor (2); `DCL OUT[0], COLOR` (3); `DCL CONST[0]` (2); `MOV`
/// with one destination and one source (3); `END` (1). 11 in all.
pub const SOLID_FS: Program = Program {
    kind: pipe::SHADER_FRAGMENT,
    text: include_bytes!("pipelines/solid.frag.tgsi"),
    tokens: 11,
};

/// `copy`'s vertex program: the same pass-through as `solid`'s, derived the same way; each
/// pipeline is its own pair of programs (`docs/gui/gpu.md` section 1.3). 11 tokens.
pub const COPY_VS: Program = Program {
    kind: pipe::SHADER_VERTEX,
    text: b"VERT\nDCL IN[0]\nDCL OUT[0], POSITION\nMOV OUT[0], IN[0]\nEND\n\0",
    tokens: 11,
};

/// `copy`'s fragment program: the fragment's window position, truncated to integers (its
/// pixel, since centres are at half-integers), plus the draw's integer offset in constant 0,
/// is the texel fetched without filtering from sampler view 0 and written as the colour.
///
/// Tokens: header and processor (2); `DCL IN[0], POSITION, LINEAR`, a declaration, its range,
/// its interpolation and its semantic (4); `DCL OUT[0], COLOR` (3); `DCL SAMP[0]` (2);
/// `DCL SVIEW[0], 2D, FLOAT`, a declaration, its range and its sampler-view token (3);
/// `DCL CONST[0]` (2); `DCL TEMP[0]` (2); `IMM[0] INT32 {0, 0, 0, 0}`, an immediate and four
/// values (5); `MOV` with a destination and a source (3); `F2I` (3); `UADD` with two
/// sources (4); `TXF`, an instruction, its texture token, a destination and two sources (5);
/// `END` (1), plus the opaque-output immediate (5), UIF with label (3), MOV (3),
/// and ENDIF with label (2): 52 tokens.
pub const COPY_FS: Program = Program {
    kind: pipe::SHADER_FRAGMENT,
    text: include_bytes!("pipelines/copy.frag.tgsi"),
    tokens: 52,
};

/// The fixed rendering catalogue's pipelines, `solid` (0) to `triangle` (15); the
/// profile-only `probe_int` is not one of them.
pub const RENDERING_PIPELINES: u32 = 2 + pipelines::CATALOGUE.len() as u32;
/// A context's warm-up mask with each rendering pipeline's bit set. The catalogue's
/// asynchronous warm-up compiles and warms a pair of programs per rendering pipeline; each
/// profile-only `probe_int` routine's pair is created by that routine's first PROBE in the
/// context (`docs/gui/gpu.md` section 1.4.1, program warm-up; ruling 48).
pub const ALL_WARM: u32 = (1 << RENDERING_PIPELINES) - 1;
/// The `probe_int` routines, one program pair each.
const PROBE_ROUTINES: usize = profile::PROGRAMS.len();
const _: () = assert!(PROBE_ROUTINES == gpu_abi::probe::COUNT as usize);

/// The per-context VirGL object handles, from one allocator that never reuses a handle
/// across object types (`docs/gui/gpu.md` section 1.6, VirGL object handles).
pub struct Objects {
    next: u32,
    pub blend: u32,
    pub dsa: u32,
    pub rasterizer: u32,
    pub vs: u32,
    pub fs: u32,
    pub copy_vs: u32,
    pub copy_fs: u32,
    pub catalogue: [(u32, u32); 14],
    /// The pipelines from `pipeline::SHARED` on.
    over: [(u32, u32); 2],
    /// `PAINT`'s, one for each source.
    paints: [(u32, u32); gpu_abi::breengel::paint::source::COUNT as usize],
    /// The pipelines as they are where clips hold, and how the ones that read no target are blended.
    clipped: [(u32, u32); gpu_abi::pipeline::COUNT as usize],
    blend_clipped: u32,
    /// Each `probe_int` routine's pair, 0 until that routine's first PROBE.
    pub probe: [(u32, u32); PROBE_ROUTINES],
    pub sampler: u32,
    pub elements: u32,
    /// The surface object of each target resource this context has drawn into.
    pub surfaces: Rows<u32, u32>,
    /// The sampler view of each resource this context has sampled.
    pub views: Rows<u32, u32>,
}

impl Objects {
    pub fn new() -> Objects {
        Objects {
            next: 1,
            blend: 0,
            dsa: 0,
            rasterizer: 0,
            vs: 0,
            fs: 0,
            copy_vs: 0,
            copy_fs: 0,
            catalogue: [(0,0); 14],
            over: [(0, 0); 2],
            paints: [(0, 0); gpu_abi::breengel::paint::source::COUNT as usize],
            clipped: [(0, 0); gpu_abi::pipeline::COUNT as usize],
            blend_clipped: 0,
            probe: [(0, 0); PROBE_ROUTINES],
            sampler: 0,
            elements: 0,
            surfaces: Rows::new(),
            views: Rows::new(),
        }
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    pub fn try_copy(&self) -> Option<Self> {
        Some(Self {
            next: self.next,
            blend: self.blend,
            dsa: self.dsa,
            rasterizer: self.rasterizer,
            vs: self.vs,
            fs: self.fs,
            copy_vs: self.copy_vs,
            copy_fs: self.copy_fs,
            catalogue: self.catalogue,
            over: self.over,
            paints: self.paints,
            clipped: self.clipped,
            blend_clipped: self.blend_clipped,
            probe: self.probe,
            sampler: self.sampler,
            elements: self.elements,
            surfaces: self.surfaces.try_copy().ok()?,
            views: self.views.try_copy().ok()?,
        })
    }

    /// The resources whose surfaces or views this context keeps.
    pub fn resources(&self) -> impl Iterator<Item = u32> + '_ {
        self.surfaces.keys().chain(self.views.keys()).copied()
    }

    /// The programs PROBEs have created in this context: a pair per routine probed.
    pub fn probe_programs(&self) -> u32 {
        2 * self.probe.iter().filter(|&&(_, fs)| fs != 0).count() as u32
    }

    fn take(&mut self) -> u32 {
        let h = self.next;
        self.next += 1;
        h
    }
}

/// Create and bind the context's fixed state and its vertex buffer. Programs are created
/// by the first command that binds them (`bind_programs`).
fn setup(enc: &mut Enc, o: &mut Objects, vertex_buffer: u32) {
    o.blend = o.take();
    // Blend (VIRGL_OBJ_BLEND_SIZE = 11): handle, S0 (no independent blend, no logic op,
    // no dither, no alpha-to-coverage), S1 (logic op unused), then one S2 per colour
    // buffer: blending off, all four channels written.
    let mut blend = [0u32; 11];
    blend[0] = o.blend;
    for s2 in blend[3..].iter_mut() {
        *s2 = wire::blend_s2_colormask(pipe::MASK_RGBA);
    }
    enc.cmd(ccmd::CREATE_OBJECT, obj::BLEND, &blend);
    o.dsa = o.take();
    // DSA (VIRGL_OBJ_DSA_SIZE = 5): handle, S0 (no depth test or write, no alpha test),
    // S1 and S2 (no stencil), alpha reference 0.
    enc.cmd(ccmd::CREATE_OBJECT, obj::DSA, &[o.dsa, 0, 0, 0, 0]);
    o.rasterizer = o.take();
    // Rasterizer (VIRGL_OBJ_RS_SIZE = 9): handle; S0 with only half-pixel centres (fill
    // both faces, cull none, no scissor, no multisample, no smoothing); point size 1.0;
    // no sprite coordinates; S3 (no stipple, no clip planes); line width 1.0; no offset.
    let one = 0x3F80_0000;
    enc.cmd(
        ccmd::CREATE_OBJECT,
        obj::RASTERIZER,
        &[o.rasterizer, wire::RS_S0_HALF_PIXEL_CENTER, one, 0, 0, one, 0, 0, 0],
    );
    o.sampler = o.take();
    // Sampler state (VIRGL_OBJ_SAMPLER_STATE_SIZE = 9): handle, S0 (clamp to edge, nearest,
    // no mip filter, no compare), LOD bias, minimum and maximum LOD 0, border colour 0. `TXF`
    // ignores it (the TGSI documentation, TXF); the state names no filtering either.
    let s0 = wire::sampler_s0(pipe::TEX_WRAP_CLAMP_TO_EDGE, pipe::TEX_FILTER_NEAREST, pipe::TEX_MIPFILTER_NONE);
    enc.cmd(ccmd::CREATE_OBJECT, obj::SAMPLER_STATE, &[o.sampler, s0, 0, 0, 0, 0, 0, 0, 0]);
    o.elements = o.take();
    // Vertex elements (4 words per element after the handle): offset 0, no instance
    // divisor, vertex buffer 0, two 32-bit floats.
    enc.cmd(ccmd::CREATE_OBJECT, obj::VERTEX_ELEMENTS, &[o.elements, 0, 0, 0, wire::format::R32G32_FLOAT]);
    enc.cmd(ccmd::BIND_OBJECT, obj::BLEND, &[o.blend]);
    enc.cmd(ccmd::BIND_OBJECT, obj::DSA, &[o.dsa]);
    enc.cmd(ccmd::BIND_OBJECT, obj::RASTERIZER, &[o.rasterizer]);
    enc.cmd(ccmd::BIND_OBJECT, obj::VERTEX_ELEMENTS, &[o.elements]);
    // BIND_SAMPLER_STATES: shader type, start slot, then the states.
    enc.cmd(ccmd::BIND_SAMPLER_STATES, 0, &[pipe::SHADER_FRAGMENT, 0, o.sampler, o.sampler, o.sampler]);
    // SET_VERTEX_BUFFERS: stride, offset, resource, per buffer.
    enc.cmd(ccmd::SET_VERTEX_BUFFERS, 0, &[8, 0, vertex_buffer]);
}

/// CREATE_OBJECT SHADER: handle, type, offset word (its value the text's whole length in
/// bytes initially, then continuation offsets), token count, no stream-output, then text.
fn shader(enc: &mut Enc, handle: u32, p: &Program) {
    shader_text(enc, handle, p.kind, p.text, p.tokens);
}
fn shader_text(enc: &mut Enc, handle: u32, kind: u32, source: &[u8], tokens: u32) {
    let terminated = source.ends_with(&[0]);
    let bytes = source.len() + usize::from(!terminated);
    let mut text = Vec::new();
    if text.try_reserve_exact(bytes.div_ceil(4)).is_err() {
        enc.oom = true;
        return;
    }
    for chunk in source.chunks(4) {
        let mut b = [0u8; 4];
        b[..chunk.len()].copy_from_slice(chunk);
        text.push(u32::from_le_bytes(b));
    }
    if !terminated && source.len() % 4 == 0 {
        text.push(0);
    }
    // P:273–282: the first offset carries the entire byte length; following
    // commands carry the byte offset and OFFSET_CONT. Leave room for the header.
    for (offset, part) in shader_chunks::fragments(&text, bytes) {
        enc.cmd_with(
            ccmd::CREATE_OBJECT,
            obj::SHADER,
            &[handle, kind, offset, tokens, 0],
            part,
        );
    }
}

/// A program of the catalog as it is where clips hold: what it hands out goes into a register, and the end that
/// `tools/gpu-profile/paints.rs` wrote takes it from there. `None` when there is no memory for it.
fn clipped_text(program: &Program, [declared, end]: [&Program; 2]) -> Option<Vec<u8>> {
    let name = b"OUT[0]";
    // `solid`'s does not ask where its pixel is, and the end does.
    let place = b"DCL IN[0], POSITION, LINEAR\n";
    let text = program.text.strip_suffix(&[0]).unwrap_or(program.text);
    let lines = || text.split(|&b| b == b'\n').filter(|l| !l.is_empty() && *l != b"END");
    let outputs = text.windows(name.len()).filter(|w| w == name).count();
    let mut out = Vec::new();
    out.try_reserve_exact(text.len() + 1 + place.len() + outputs * paints::COLOR.len() + declared.text.len() + end.text.len()).ok()?;
    let mut head = true;
    for line in lines() {
        if head && !line.starts_with(b"FRAG") && !line.starts_with(b"DCL") {
            if !out.windows(place.len()).any(|w| w == place) { out.extend_from_slice(place); }
            out.extend_from_slice(declared.text);
            head = false;
        }
        let mut rest = line;
        while let Some(at) = rest.windows(name.len()).position(|w| w == name).filter(|_| !head) {
            out.extend_from_slice(&rest[..at]);
            out.extend_from_slice(paints::COLOR);
            rest = &rest[at + name.len()..];
        }
        out.extend_from_slice(rest);
        out.push(b'\n');
    }
    out.extend_from_slice(end.text);
    Some(out)
}

/// The four binary32 channel values of a BGRA-packed colour, in RGBA order.
fn rgba_floats(colour: u32) -> [u32; 4] {
    let b = colour & 0xFF;
    let g = (colour >> 8) & 0xFF;
    let r = (colour >> 16) & 0xFF;
    let a = colour >> 24;
    [ratio_bits(r, 255), ratio_bits(g, 255), ratio_bits(b, 255), ratio_bits(a, 255)]
}

/// The clip coordinate of integer pixel coordinate `p` (0..=16384).
fn clip_coord(p: u32) -> u32 {
    scaled_int_bits(p as i64 - HALF, HALF_SHIFT)
}

/// The surface by which resource `id` is drawn into, made on first use. None is for want of memory, which `enc` has noted.
fn surface_of(enc: &mut Enc, o: &mut Objects, id: u32, format: u32) -> Option<u32> {
    if let Some(&s) = o.surfaces.get(&id) { return Some(s); }
    let s = o.take();
    // CREATE_OBJECT SURFACE: handle, resource, format, level 0, layers 0.
    enc.cmd(ccmd::CREATE_OBJECT, obj::SURFACE, &[s, id, format, 0, 0]);
    if o.surfaces.try_insert(id, s).is_err() {
        enc.oom = true;
        return None;
    }
    Some(s)
}

/// Draw into `surface`: framebuffer and viewport.
fn bind_target(enc: &mut Enc, surface: u32, flip_y: bool) {
    // SET_FRAMEBUFFER_STATE: colour buffer count, depth surface (none), colour surfaces.
    enc.cmd(ccmd::SET_FRAMEBUFFER_STATE, 0, &[1, 0, surface]);
    let half = gpu_abi::float::int_bits(HALF);
    let y_scale = if flip_y { half | (1 << 31) } else { half };
    let point_five = 0x3F00_0000;
    // SET_VIEWPORT_STATE: first slot, then scale x, y, z and translate x, y, z.
    enc.cmd(ccmd::SET_VIEWPORT_STATE, 0, &[0, half, y_scale, point_five, half, half, point_five]);
}

/// Destroy the surface and sampler-view objects of resources in `stale`, which no longer
/// exist, so a context caches them only for live resources.
pub fn forget_surfaces(enc: &mut Enc, o: &mut Objects, stale: &[u32]) {
    for id in stale {
        if let Some(surface) = o.surfaces.remove(id) {
            // DESTROY_OBJECT: the object's handle; the header names its type.
            enc.cmd(ccmd::DESTROY_OBJECT, obj::SURFACE, &[surface]);
        }
        if let Some(view) = o.views.remove(id) {
            enc.cmd(ccmd::DESTROY_OBJECT, obj::SAMPLER_VIEW, &[view]);
        }
    }
}

/// Which pipeline's programs a translation has bound.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bound {
    None,
    Solid,
    Copy,
    Probe(u32),
    Catalogue(u32),
    Over(u32),
    Paint(u32),
    /// A pipeline where clips hold.
    Clipped(u32),
}

impl Bound {
    /// The program of a pipeline that commands draw with.
    fn of(pipeline: u32, clips: &Clips) -> Bound {
        use gpu_abi::pipeline as p;
        match pipeline {
            _ if clips.count > 0 => Bound::Clipped(pipeline),
            p::SOLID => Bound::Solid,
            p::COPY => Bound::Copy,
            p::SHARED.. => Bound::Over(pipeline - p::SHARED),
            _ => Bound::Catalogue(pipeline),
        }
    }
    /// Whether the device mixes what it hands out with the target. One that blends reads a copy of the target, and
    /// does the clips' part with it too.
    fn mixes(self) -> bool {
        matches!(self, Bound::Clipped(p) if !gpu_abi::draw::blended(p))
    }
}

/// The clips that hold, as the constants of a program: five of four floats for each.
#[derive(Default)]
struct Clips {
    count: u32,
    constants: Vec<u32>,
}
/// The constants of a program of the catalog before those of its clips.
const CATALOGUE_CONSTANTS: usize = 8 * 4;
impl Clips {
    /// Take the clips of the `CLIP` at `at`. Returns whether there was memory for them.
    fn take(&mut self, words: &(impl Words + ?Sized), at: usize) -> bool {
        self.constants.clear();
        self.count = words.word(at + 2);
        let each = gpu_abi::breengel::paint::block::SHAPE;
        if self.constants.try_reserve(each * self.count as usize).is_err() { return false; }
        for n in 0..self.count as usize {
            self.constants.extend(shape_constants(|i| words.word(at + 3 + each * n + i)));
        }
        true
    }
    fn none(&mut self) {
        self.count = 0;
        self.constants.clear();
    }
    /// What a program needs to go through them, where they begin at the constant `first`.
    fn header(&self, first: u32) -> [u32; 8] {
        use gpu_abi::float::int_bits;
        [int_bits(self.count.into()), int_bits(255), HALF_BITS, ratio_bits(1, 255),
         ratio_bits(1, 256), int_bits(1), int_bits(first.into()), int_bits(128)]
    }
}
const HALF_BITS: u32 = 0x3F00_0000;
/// The words of a shape in the order of a program's constants: each row of its matrix, then its scale that way.
fn shape_constants(word: impl Fn(usize) -> u32) -> [u32; 20] {
    [0, 1, 2, 18, 3, 4, 5, 19, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17].map(word)
}

/// SET_CONSTANT_BUFFER for a program of the catalog: shader type, index, then the data, and the clips that hold.
fn catalogue_constants(enc: &mut Enc, own: &[u32], clips: &Clips) {
    if clips.count == 0 {
        return enc.cmd_with(ccmd::SET_CONSTANT_BUFFER, 0, &[pipe::SHADER_FRAGMENT, 0], own);
    }
    let mut head = [0; 2 + CATALOGUE_CONSTANTS + 12];
    head[0] = pipe::SHADER_FRAGMENT;
    head[2..2 + own.len()].copy_from_slice(own);
    let tail = &mut head[2 + CATALOGUE_CONSTANTS..];
    tail[..8].copy_from_slice(&clips.header(CATALOGUE_CONSTANTS as u32 / 4 + 3));
    tail[11] = gpu_abi::float::int_bits(5);
    enc.cmd_with(ccmd::SET_CONSTANT_BUFFER, 0, &head, &clips.constants);
}

/// The constants of the `PAINT` at `at`, as `tools/gpu-profile/paints.rs` lists them, into `out` after the two words of
/// their command. Returns whether there was memory for them.
fn paint_constants(words: &(impl Words + ?Sized), at: usize, clips: &Clips, out: &mut Vec<u32>) -> bool {
    use gpu_abi::{breengel::paint::{self, block as b, flags as f, source as s}, float::int_bits};
    const HEAD: usize = 2 + 17 * 4;
    let [source, flags] = [2, 3].map(|k| words.word(at + k));
    let block = at + paint::HEADER + 4 * words.word(at + 6) as usize;
    let word = |i: usize| words.word(block + i);
    let number = |v: u32| int_bits(v.into());
    let channels = |c: u32| [c >> 16 & 255, c >> 8 & 255, c & 255, c >> 24].map(number);
    let count = word(b::COUNT) as usize;
    let more = if (s::LINEAR..=s::CONIC).contains(&source) { 8 * count } else if source == s::BLUR { 4 * count } else { 0 };
    out.clear();
    if out.try_reserve(HEAD + more + clips.constants.len()).is_err() { return false; }
    out.extend([pipe::SHADER_FRAGMENT, 0]);
    out.extend(shape_constants(word));
    out.extend((b::HOLE..b::MATRIX).map(word));
    out.extend(clips.header(17 + more as u32 / 4));
    let m = |i: usize| word(b::MATRIX + i);
    out.extend([m(0), m(1), m(2), int_bits(5), m(3), m(4), m(5), 0]);
    out.extend(channels(word(b::COLOR)));
    let from = [0, 1, 2, 3].map(|i| word(b::FROM + i));
    out.extend(if source == s::SHADOW { from } else { from.map(number) });
    let on = |flag: u32| if flags & flag != 0 { int_bits(1) } else { 0 };
    out.extend([number(word(b::TAPS)), number(word(b::COUNT)), number(word(b::OPACITY)), on(f::HOLE)]);
    out.extend([number(flags & f::BLEND), on(f::REPEAT), on(f::NEAREST), on(f::SOLID)]);
    let much = if flags & f::ALPHA != 0 { int_bits(2) } else { on(f::RED) };
    out.extend([much, on(f::INSIDE), on(f::DOWN), on(f::OPAQUE)]);
    for i in 0..if more == 0 { 0 } else { count } {
        if source == s::BLUR {
            out.extend([number(word(b::WORDS + i)), 0, 0, 0]);
        } else {
            let stop = b::WORDS + b::STOP * i;
            out.extend([word(stop), word(stop + 1), 0, 0]);
            out.extend(channels(word(stop + 2)));
        }
    }
    out.extend_from_slice(&clips.constants);
    true
}

/// The handles of `want`'s programs in this context, 0 while they are not created.
fn handles(o: &Objects, want: Bound) -> (u32, u32) {
    match want {
        Bound::Copy => (o.copy_vs, o.copy_fs),
        Bound::Probe(r) => o.probe[r as usize],
        Bound::Catalogue(p) => o.catalogue[(p - 2) as usize],
        Bound::Over(p) => o.over[p as usize],
        Bound::Paint(s) => o.paints[s as usize],
        Bound::Clipped(p) => o.clipped[p as usize],
        _ => (o.vs, o.fs),
    }
}

/// Have the device blend as a program needs that `mixes`, where it did as `before` says. The context's own state does not
/// blend, and holds from one submission to the next.
fn bind_blend(enc: &mut Enc, o: &mut Objects, before: bool, mixes: bool) {
    if before == mixes { return; }
    if mixes && o.blend_clipped == 0 {
        o.blend_clipped = o.take();
        let mut blend = [0u32; 11];
        blend[0] = o.blend_clipped;
        blend[3..].fill(wire::blend_s2_by_second(pipe::MASK_RGBA));
        enc.cmd(ccmd::CREATE_OBJECT, obj::BLEND, &blend);
    }
    enc.cmd(ccmd::BIND_OBJECT, obj::BLEND, &[if mixes { o.blend_clipped } else { o.blend }]);
}

/// Bind `want`'s programs unless they are bound already, creating them first when no
/// earlier command of this context did: a draw needs only its own pipeline's programs,
/// whatever the catalogue's warm-up has reached (`docs/gui/gpu.md` section 1.4.1, program
/// warm-up). Each pipeline is its own pair of programs (section 1.3).
fn bind_programs(enc: &mut Enc, o: &mut Objects, bound: &mut Bound, want: Bound) {
    if *bound == want {
        return;
    }
    let (mut vs, mut fs) = handles(o, want);
    if fs == 0 {
        let (vp, fp): (&Program, &Program) = match want {
            Bound::Copy => (&COPY_VS, &COPY_FS),
            Bound::Probe(r) => (&SOLID_VS, &profile::PROGRAMS[r as usize]),
            Bound::Catalogue(p) | Bound::Clipped(p @ 2..gpu_abi::pipeline::SHARED) => (&SOLID_VS, &pipelines::CATALOGUE[(p - 2) as usize].1),
            Bound::Over(p) => (&SOLID_VS, &paints::OVER[p as usize]),
            Bound::Clipped(p @ gpu_abi::pipeline::SHARED..) => (&SOLID_VS, &paints::OVER[(p - gpu_abi::pipeline::SHARED) as usize]),
            Bound::Clipped(gpu_abi::pipeline::COPY) => (&COPY_VS, &COPY_FS),
            Bound::Paint(s) => (&SOLID_VS, &paints::PAINTS[s as usize]),
            _ => (&SOLID_VS, &SOLID_FS),
        };
        vs = o.take();
        shader(enc, vs, vp);
        fs = o.take();
        if let Bound::Clipped(p) = want {
            let (declared, end) = &paints::ENDS[usize::from(gpu_abi::draw::blended(p))];
            match clipped_text(fp, [declared, end]) {
                Some(text) => shader_text(enc, fs, fp.kind, &text, fp.tokens + 4 + end.tokens),
                None => enc.oom = true,
            }
        } else {
            shader(enc, fs, fp);
        }
        match want {
            Bound::Copy => (o.copy_vs, o.copy_fs) = (vs, fs),
            Bound::Probe(r) => o.probe[r as usize] = (vs, fs),
            Bound::Catalogue(p) => o.catalogue[(p - 2) as usize] = (vs, fs),
            Bound::Over(p) => o.over[p as usize] = (vs, fs),
            Bound::Paint(s) => o.paints[s as usize] = (vs, fs),
            Bound::Clipped(p) => o.clipped[p as usize] = (vs, fs),
            _ => (o.vs, o.fs) = (vs, fs),
        }
    }
    bind_blend(enc, o, bound.mixes(), want.mixes());
    // BIND_SHADER: handle, shader type.
    enc.cmd(ccmd::BIND_SHADER, 0, &[vs, pipe::SHADER_VERTEX]);
    enc.cmd(ccmd::BIND_SHADER, 0, &[fs, pipe::SHADER_FRAGMENT]);
    *bound = want;
}

/// Sample `res` from fragment sampler view slot 0, creating its view on first use.
fn bind_view(enc: &mut Enc, o: &mut Objects, res: &SourceRes) {
    bind_view_at(enc,o,res,0);
}
fn bind_view_at(enc: &mut Enc, o: &mut Objects, res: &SourceRes, slot: u32) {
    let view = match o.views.get(&res.id) {
        Some(&v) => v,
        None => {
            let v = o.take();
            // CREATE_OBJECT SAMPLER_VIEW: handle, resource, format, first and last layer 0,
            // first and last level 0, the identity swizzle.
            enc.cmd(ccmd::CREATE_OBJECT, obj::SAMPLER_VIEW, &[v, res.id, res.format, 0, 0, wire::SWIZZLE_IDENTITY]);
            if o.views.try_insert(res.id, v).is_err() {
                enc.oom = true;
                return;
            }
            v
        }
    };
    // SET_SAMPLER_VIEWS: shader type, start slot, then the views.
    enc.cmd(ccmd::SET_SAMPLER_VIEWS, 0, &[pipe::SHADER_FRAGMENT, slot, view]);
}

/// RESOURCE_COPY_REGION of a `w` x `h` box at level 0, layer 0: destination resource,
/// level, x, y, z, then source resource, level, x, y, z, width, height and depth.
fn copy_region(enc: &mut Enc, dst: u32, dx: u32, dy: u32, src: u32, sx: u32, sy: u32, w: u32, h: u32) {
    enc.cmd(ccmd::RESOURCE_COPY_REGION, 0, &[dst, 0, dx, dy, 0, src, 0, sx, sy, 0, w, h, 1]);
}

/// What translation needs of the device's view of a target.
pub struct TargetRes {
    pub id: u32,
    pub format: u32,
    pub info: TargetInfo,
}

/// What translation needs of a resource a command reads.
#[derive(Clone, Copy)]
pub struct SourceRes {
    pub id: u32,
    /// Its VirGL format.
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

/// The submitting context's resources, for translation.
pub trait Bindings {
    fn target(&self, handle: u64) -> Option<TargetRes>;
    fn source(&self, handle: u64) -> Option<SourceRes>;
    fn buffer_rect(&self, handle: u64, offset: u64) -> [i32; 4];
    fn buffer_word(&self, handle: u64, offset: u64) -> u32;
}

/// What a translation is given besides the stream: the submission's vertex buffer, its
/// scratch textures for staged copies (one per target format, B8G8R8A8 and R8G8B8A8; 0 when
/// the submission stages no copy in that format), and the test points reserved for it.
pub struct Extras {
    pub vertex_buffer: u32,
    pub scratch: [u32; 2],
    /// Which of `scratch` and `data` are emptied before the stream's first command.
    pub clears: [bool; 3],
    pub data: u32,
    pub data_width: u32,
    pub flip_y: bool,
    /// The target handle test point 22 fired for.
    pub corrupt: Option<u64>,
    /// The target handle whose next DRAW or DRAW_BUFFER test point 28 omits.
    pub suppress: Option<u64>,
    /// Test point 29: the word offset of the DRAW_SAMPLED that samples this resource
    /// instead of its own.
    pub swap: Option<(usize, SourceRes)>,
}

/// Translate a validated stream into `enc`, writing a draw's vertices into its own region
/// of its reserved vertex arena range. Vertex uploads precede drawing: the device has been
/// seen to let a later write to a region change what an earlier draw of the same
/// submission read from it, so no region is written twice. `flip_y` selects the viewport's
/// vertical direction so that row 0 is the target's top row on this device. The target
/// test point 22 fired for gets one extra draw of its pixel (0,0) after the stream's
/// commands for it; point 28 omits one draw and point 29 swaps one draw's texture, each
/// counted as fired only once the submission is queued. The programs, sampler view and
/// constants a draw uses are bound by the draw's own commands, so a draw does not depend on
/// what an earlier submission left bound. Returns the device ids of the targets the stream writes.
pub fn translate(enc: &mut Enc, o: &mut Objects, words: &(impl Words + ?Sized), b: &impl Bindings, x: Extras) -> Vec<u32> {
    translate_at(enc, o, words, b, x, 0)
}

/// As `translate`, in a reserved byte range of the context's reusable arena.
pub fn translate_at(enc: &mut Enc, o: &mut Objects, words: &(impl Words + ?Sized), b: &impl Bindings, x: Extras, vertex_offset: u32) -> Vec<u32> {
    let Extras { vertex_buffer, scratch, clears, data, data_width, flip_y, corrupt, mut suppress, swap } = x;
    enc.begin_vertices();
    let mut written: Vec<u32> = Vec::new();
    let mut current: Option<TargetRes> = None;
    let mut current_handle = 0u64;
    let mut scissor = None;
    let mut corrupted = false;
    let own = [(scratch[0], wire::format::B8G8R8A8_UNORM), (scratch[1], wire::format::R8G8B8A8_UNORM), (data, wire::format::R8G8B8A8_UNORM)];
    for ((id, format), _) in own.into_iter().zip(clears).filter(|&(_, clear)| clear) {
        let Some(surface) = surface_of(enc, o, id, format) else { return Vec::new() };
        enc.cmd(ccmd::SET_FRAMEBUFFER_STATE, 0, &[1, 0, surface]);
        enc.cmd(ccmd::CLEAR, 0, &[pipe::CLEAR_COLOR0, 0, 0, 0, 0, 0, 0, 0]);
    }
    // Pack each distinct crossing buffer once, before any draw can sample it.
    let mut tables = [(0u64, 0u32, 0u32); gpu_abi::limits::BUFFERS];
    let mut table_count = 0;
    let mut scan = 0;
    while scan < words.len() {
        if words.word(scan) == gpu_abi::draw::COMMAND && words.word(scan+2) == gpu_abi::pipeline::COVERAGE_SPANS {
            let h = words.word(scan+6) as u64 | (words.word(scan+7) as u64)<<32;
            let bytes = words.word(scan+8);
            let i = tables[..table_count].iter().position(|&(v,_,_)|v==h).unwrap_or_else(|| {
                let i=table_count; table_count+=1; tables[i].0=h; i
            });
            tables[i].1 = tables[i].1.max(bytes);
        }
        scan += words.word(scan+1) as usize;
    }
    let mut data_words = 0;
    for entry in &mut tables[..table_count] {
        entry.2 = data_words;
        let (h, bytes, base) = *entry;
        let mut first = 0;
        while first < bytes/4 {
            let dest = base+first;
            let n = (bytes/4-first).min(1024).min(data_width-dest%data_width);
            let mut values = [0u32;1024];
            for i in 0..n { values[i as usize] = b.buffer_word(h,((first+i)*4) as u64); }
            enc.cmd_with(ccmd::RESOURCE_INLINE_WRITE,0,&[data,0,0,data_width*4,0,dest%data_width,dest/data_width,0,n,1,1],&values[..n as usize]);
            first += n;
        }
        data_words += bytes/4;
    }
    let mut at = 0usize;
    let mut verts = Vec::new();
    if verts.try_reserve_exact(RECTS_PER_WRITE * 12).is_err() {
        enc.oom = true;
        return Vec::new();
    }
    let mut offset = vertex_offset;
    let mut bound = false;
    let mut programs = Bound::None;
    let mut alike: [Alike; 4] = core::array::from_fn(|_| Alike { params: [0; 16], round: [0; 4], verts: Vec::new() });
    // The blended draws before this word have what they blend with in the scratch texture.
    let mut staged = 0;
    // Which blended draws share a copy: the rule that the stream's price was counted with.
    let mut group = Group::new();
    let mut clips = Clips::default();
    let mut constants = Vec::new();
    while at < words.len() {
        let code = words.word(at);
        let len = words.word(at + 1) as usize;
        match code {
            bgl::BEGIN => {
                clips.none();
                let handle = words.word(at + 2) as u64 | (words.word(at + 3) as u64) << 32;
                if !corrupted && current.is_some() && corrupt == Some(current_handle) {
                    offset = corrupt_pixel(enc, o, &mut programs, &mut bound, vertex_buffer, offset);
                    corrupted = true;
                }
                if let Some(t) = b.target(handle) {
                    let Some(surface) = surface_of(enc, o, t.id, t.format) else { return Vec::new() };
                    bind_target(enc, surface, flip_y);
                    if !written.contains(&t.id) {
                        if written.try_reserve(1).is_err() { enc.oom = true; return Vec::new(); }
                        written.push(t.id);
                    }
                    current = Some(t);
                    current_handle = handle;
                    scissor = None;
                }
            }
            bgl::CLEAR => {
                let f = rgba_floats(words.word(at + 2));
                // CLEAR: buffers, colour (four words), depth (a double), stencil.
                if scissor.is_none() && clips.count == 0 {
                    enc.cmd(
                        ccmd::CLEAR,
                        0,
                        &[pipe::CLEAR_COLOR0, f[0], f[1], f[2], f[3], 0, 0, 0],
                    );
                } else if let Some(t) = current.as_ref() {
                    if let Some(r) = stream::clipped(
                        [0, 0, t.info.width as i32, t.info.height as i32],
                        t.info.width,
                        t.info.height,
                        scissor,
                    ) {
                        bind_programs(enc, o, &mut programs, Bound::of(gpu_abi::pipeline::SOLID, &clips));
                        catalogue_constants(enc, &f, &clips);
                        bind_vertices(enc, &mut bound, vertex_buffer);
                        offset = draw_vertices(enc, vertex_buffer, offset, &quad(r), 1);
                    }
                }
            }
            bgl::DRAW | bgl::DRAW_BUFFER => {
                if current.is_some() && suppress == Some(current_handle) {
                    suppress = None;
                    at += len;
                    continue;
                }
                let Some(t) = current.as_ref() else {
                    at += len;
                    continue;
                };
                bind_programs(enc, o, &mut programs, Bound::of(gpu_abi::pipeline::SOLID, &clips));
                catalogue_constants(enc, &rgba_floats(words.word(at + 3)), &clips);
                // A DRAW without rectangles ends before the places of a buffer's words.
                let (count, buffer, source) = if code == bgl::DRAW {
                    (words.word(at + 4) as usize, 0, 0)
                } else {
                    (words.word(at + 7) as usize, words.word(at + 4) as u64 | (words.word(at + 5) as u64) << 32, words.word(at + 6) as u64)
                };
                verts.clear();
                let mut rects = 0usize;
                for r in 0..count {
                    let rect = if code == bgl::DRAW {
                        let base = at + 5 + 4 * r;
                        [words.word(base) as i32, words.word(base + 1) as i32, words.word(base + 2) as i32, words.word(base + 3) as i32]
                    } else {
                        b.buffer_rect(buffer, source + 16 * r as u64)
                    };
                    let Some(clipped) = stream::clipped(rect, t.info.width, t.info.height, scissor)
                    else {
                        continue;
                    };
                    verts.extend_from_slice(&quad(clipped));
                    rects += 1;
                    if rects == RECTS_PER_WRITE {
                        bind_vertices(enc, &mut bound, vertex_buffer);
                        offset = draw_vertices(enc, vertex_buffer, offset, &verts, rects);
                        verts.clear();
                        rects = 0;
                    }
                }
                if rects > 0 {
                    bind_vertices(enc, &mut bound, vertex_buffer);
                    offset = draw_vertices(enc, vertex_buffer, offset, &verts, rects);
                }
            }
            bgl::COPY => {
                let source = words.word(at + 2) as u64 | (words.word(at + 3) as u64) << 32;
                let destination = words.word(at + 8) as u64 | (words.word(at + 9) as u64) << 32;
                let (Some(s), Some(d)) = (b.source(source), b.target(destination)) else {
                    at += len;
                    continue;
                };
                let r = [4, 5, 6, 7, 10, 11].map(|k| words.word(at + k));
                if let Some(c) = stream::copy_clip(r, [s.width, s.height], [d.info.width, d.info.height]) {
                    let [sx, sy, w, h, dx, dy] = c;
                    let via = scratch[usize::from(d.info.format == gpu_abi::format::R8G8B8A8)];
                    if source == destination && stream::copy_overlaps(c) && via != 0 {
                        // Through the scratch texture, so the destination receives the source
                        // as it was before the copy (`docs/gui/gpu.md` section 1.3).
                        copy_region(enc, via, 0, 0, s.id, sx, sy, w, h);
                        copy_region(enc, d.id, dx, dy, via, 0, 0, w, h);
                    } else if source != destination && current.is_some() && destination == current_handle && s.format == d.format {
                        // Into the target being drawn: a draw of the same texels, for a copy
                        // command would end the device's render pass.
                        bind_programs(enc, o, &mut programs, Bound::Copy);
                        bind_view(enc, o, &s);
                        enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &[pipe::SHADER_FRAGMENT, 0, sx.wrapping_sub(dx), sy.wrapping_sub(dy), 0, 0]);
                        bind_vertices(enc, &mut bound, vertex_buffer);
                        offset = draw_vertices(enc, vertex_buffer, offset, &quad([dx, dy, dx + w, dy + h]), 1);
                    } else {
                        copy_region(enc, d.id, dx, dy, s.id, sx, sy, w, h);
                    }
                    if !written.contains(&d.id) {
                        if written.try_reserve(1).is_err() { enc.oom = true; return Vec::new(); }
                        written.push(d.id);
                    }
                }
            }
            bgl::DRAW_SAMPLED => {
                let Some(t) = current.as_ref() else {
                    at += len;
                    continue;
                };
                let texture = words.word(at + 3) as u64 | (words.word(at + 4) as u64) << 32;
                let named = b.source(texture);
                let used = match swap {
                    Some((word, other)) if word == at => Some(other),
                    _ => named,
                };
                let (Some(tex), Some(own)) = (used, named) else {
                    at += len;
                    continue;
                };
                bind_programs(enc, o, &mut programs, Bound::of(gpu_abi::pipeline::COPY, &clips));
                bind_view(enc, o, &tex);
                let count = words.word(at + 5) as usize;
                let mut done = 0usize;
                while done < count {
                    // Up to a vertex write's worth of instances, then one draw per instance,
                    // each with its own texel offset.
                    let mut batch: Vec<(u32, u32)> = Vec::new();
                    if batch.try_reserve_exact((count - done).min(RECTS_PER_WRITE)).is_err() {
                        enc.oom = true;
                        return Vec::new();
                    }
                    verts.clear();
                    while done < count && batch.len() < RECTS_PER_WRITE {
                        let base = at + 6 + 6 * done;
                        let i = [0, 1, 2, 3, 4, 5].map(|k| words.word(base + k) as i32);
                        done += 1;
                        // Preserve validation's named bounds and also bound fetches in a substitute.
                        let Some(clipped) = stream::sampled_clip(
                            i,
                            t.info.width,
                            t.info.height,
                            own.width.min(tex.width),
                            own.height.min(tex.height),
                        )
                        .and_then(|r| {
                            stream::clipped(
                                r.map(|v| v as i32),
                                t.info.width,
                                t.info.height,
                                scissor,
                            )
                        }) else {
                            continue;
                        };
                        verts.extend_from_slice(&quad(clipped));
                        // The texel of pixel (x, y) is (x + sx - x0, y + sy - y0); the true
                        // texel is inside the texture, so 32-bit wrapping sums are exact.
                        batch.push((i[4].wrapping_sub(i[0]) as u32, i[5].wrapping_sub(i[1]) as u32));
                    }
                    if batch.is_empty() {
                        continue;
                    }
                    bind_vertices(enc, &mut bound, vertex_buffer);
                    if !enc.fixed_quad { offset = write_vertices(enc, vertex_buffer, offset, &verts); }
                    let first = if enc.fixed_quad { 0 } else { (offset - 48 * batch.len() as u32) / 8 };
                    for (n, (ox, oy)) in batch.into_iter().enumerate() {
                        catalogue_constants(enc, &[ox, oy, 0, 0], &clips);
                        if enc.fixed_quad {
                            offset = draw_vertices(enc, vertex_buffer, offset, &verts[n*12..(n+1)*12], 1);
                        } else {
                            draw_range(enc, first + 6 * n as u32, 6);
                        }
                    }
                }
            }
            gpu_abi::draw::COMMAND => {
                use gpu_abi::draw as d;
                let Some(t) = current.as_ref() else { at += len; continue; };
                let p = words.word(at+2);
                let texture = words.word(at+4) as u64 | (words.word(at+5) as u64)<<32;
                let buffer = words.word(at+6) as u64 | (words.word(at+7) as u64)<<32;
                let bytes = words.word(at+8);
                let count = words.word(at+9) as usize;
                bind_programs(enc, o, &mut programs, Bound::of(p, &clips));
                let tex = b.source(texture);
                if let Some(tex) = tex { bind_view_at(enc,o,&tex,0); }
                if let Some(drawn) = d::blended(p).then(|| drawn_box(words, at, b, &t.info, scissor)).flatten() {
                    bind_copy(enc, o, &mut group, &mut staged, drawn, words, at, b, (current_handle, t), scissor, scratch);
                }
                if p == gpu_abi::pipeline::COVERAGE_SPANS && bytes != 0 {
                    bind_view_at(enc,o,&SourceRes{id:data,format:wire::format::R8G8B8A8_UNORM,width:data_width,height:data_words.div_ceil(data_width)},2);
                }
                let colour = if p >= 10 && p != gpu_abi::pipeline::GRADIENT_V {
                    rgba_floats(words.word(at + 3))
                } else {
                    [words.word(at + 3), 0, 0, 0]
                };
                let table = tables[..table_count].iter().find(|&&(h, _, _)| h == buffer).map_or(0, |e| e.2);
                let mut send = |enc: &mut Enc, alike: &mut Alike| {
                    let mut constants = [0; CATALOGUE_CONSTANTS];
                    constants[..16].copy_from_slice(&alike.params);
                    constants[20..24].copy_from_slice(&colour);
                    constants[24] = tex.map_or(0, |x| x.width);
                    constants[25] = tex.map_or(0, |x| x.height);
                    constants[26] = table;
                    constants[27] = data_width.trailing_zeros();
                    catalogue_constants(enc, &constants, &clips);
                    bind_vertices(enc,&mut bound,vertex_buffer);
                    offset=draw_vertices(enc,vertex_buffer,offset,&alike.verts,alike.verts.len()/12);
                    alike.verts.clear();
                };
                let mut open = 0;
                for n in 0..count {
                    let base=at+d::HEADER+d::INSTANCE*n;
                    let i=d::Instance { rect:core::array::from_fn(|k|words.word(base+k) as i32), params:core::array::from_fn(|k|words.word(base+4+k)) };
                    let params = i.params;
                    let Some(r)=d::source_clip(p,i,tex.map(|s|stream::SourceInfo{width:s.width,height:s.height,format:0,invalid:false})).and_then(|i|d::clip(p,i,t.info.width,t.info.height,scissor)) else {continue;};
                    // With the draw of an earlier one like it, unless that draws it before
                    // something that it covers.
                    let mut to = alike[..open].iter().position(|a| a.params == params && a.verts.len() < RECTS_PER_WRITE * 12)
                        .filter(|&g| !alike[g + 1..open].iter().any(|a| meets(a.round, r)));
                    if to.is_none() {
                        if open == alike.len() {
                            for one in &mut alike { send(enc, one); }
                            open = 0;
                        }
                        (alike[open].params, alike[open].round) = (params, r);
                        to = Some(open);
                        open += 1;
                    }
                    let one = &mut alike[to.unwrap_or(0)];
                    one.round = union(one.round, r);
                    if one.verts.try_reserve(12).is_err() { enc.oom = true; return Vec::new(); }
                    one.verts.extend_from_slice(&quad(r));
                }
                for one in &mut alike[..open] { send(enc, one); }
            }
            bgl::SCISSOR => scissor = Some([2, 3, 4, 5].map(|k| words.word(at + k) as i32)),
            paint::CLIP => {
                if !clips.take(words, at) { enc.oom = true; return Vec::new(); }
            }
            paint::PAINT => {
                let Some(t) = current.as_ref() else { at += len; continue; };
                let Some(drawn) = painted_box(words, at, &t.info, scissor) else { at += len; continue; };
                let source = words.word(at + 2);
                bind_programs(enc, o, &mut programs, Bound::Paint(source));
                if let Some(tex) = b.source(words.word(at + 4) as u64 | (words.word(at + 5) as u64) << 32) {
                    bind_view(enc, o, &tex);
                }
                bind_copy(enc, o, &mut group, &mut staged, drawn, words, at, b, (current_handle, t), scissor, scratch);
                if !paint_constants(words, at, &clips, &mut constants) { enc.oom = true; return Vec::new(); }
                enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &constants);
                bind_vertices(enc, &mut bound, vertex_buffer);
                // Its boxes lie apart, so the device may draw them together.
                verts.clear();
                for r in painted(words, at, &t.info, scissor) {
                    if verts.len() == RECTS_PER_WRITE * 12 {
                        offset = draw_vertices(enc, vertex_buffer, offset, &verts, RECTS_PER_WRITE);
                        verts.clear();
                    }
                    verts.extend_from_slice(&quad(r));
                }
                offset = draw_vertices(enc, vertex_buffer, offset, &verts, verts.len() / 12);
            }
            bgl::PROBE => {
                let Some(t) = current.as_ref() else {
                    at += len;
                    continue;
                };
                let r = [4, 5, 6, 7].map(|k| words.word(at + k) as i32);
                if let Some(r) = stream::clipped(r, t.info.width, t.info.height, scissor) {
                    // A routine's first PROBE in the context compiles its program; this draw
                    // warms it. The objects are kept only if the submission is sent.
                    // Validation admitted only defined routines (`gpu_abi::probe::valid`).
                    bind_programs(enc, o, &mut programs, Bound::Probe(words.word(at + 2)));
                    let constants = probe_constants(words, at);
                    enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &constants);
                    bind_vertices(enc, &mut bound, vertex_buffer);
                    offset = draw_vertices(enc, vertex_buffer, offset, &quad(r), 1);
                }
            }
            _ => {}
        }
        at += len;
    }
    if !corrupted && current.is_some() && corrupt == Some(current_handle) {
        corrupt_pixel(enc, o, &mut programs, &mut bound, vertex_buffer, offset);
    }
    bind_blend(enc, o, programs.mixes(), false);
    enc.end_vertices(vertex_buffer, vertex_offset);
    written
}

/// Bind the copy of the target that the blended command at `at` reads, which draws into `drawn`. The first of a group
/// has it made, for all of them.
#[allow(clippy::too_many_arguments)]
fn bind_copy(enc: &mut Enc, o: &mut Objects, group: &mut Group, staged: &mut usize, drawn: [u32; 4], words: &(impl Words + ?Sized), at: usize,
             b: &impl Bindings, (handle, t): (u64, &TargetRes), scissor: Option<[i32; 4]>, scratch: [u32; 2]) {
    let via = scratch[usize::from(t.info.format == gpu_abi::format::R8G8B8A8)];
    if at >= *staged {
        group.begin(drawn);
        *staged = group_end(group, words, at + words.word(at + 1) as usize, b, handle, &t.info, scissor);
        for &[x0, y0, x1, y1] in group.copies() {
            copy_region(enc, via, x0, y0, t.id, x0, y0, x1 - x0, y1 - y0);
        }
    }
    bind_view_at(enc, o, &SourceRes { id: via, format: t.format, width: t.info.width, height: t.info.height }, 1);
}

/// The boxes of the `PAINT` at `at`, clipped.
fn painted<'a>(words: &'a (impl Words + ?Sized), at: usize, target: &'a TargetInfo, scissor: Option<[i32; 4]>) -> impl Iterator<Item = [u32; 4]> + 'a {
    (0..words.word(at + 6) as usize)
        .map(move |n| core::array::from_fn(|k| words.word(at + paint::HEADER + 4 * n + k) as i32))
        .filter_map(move |r| stream::clipped(r, target.width, target.height, scissor))
}

/// The box round them, or none when all of it is clipped.
fn painted_box(words: &(impl Words + ?Sized), at: usize, target: &TargetInfo, scissor: Option<[i32; 4]>) -> Option<[u32; 4]> {
    painted(words, at, target, scissor).reduce(union)
}

/// A draw's instances with the same parameters, which the device draws at once: their quads,
/// and the box round them.
struct Alike {
    params: [u32; 16],
    round: [u32; 4],
    verts: Vec<u32>,
}

fn meets(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// The box round what the DRAW command at `at` draws, or none when all of it is clipped.
fn drawn_box(words: &(impl Words + ?Sized), at: usize, b: &impl Bindings, target: &TargetInfo, scissor: Option<[i32; 4]>) -> Option<[u32; 4]> {
    use gpu_abi::draw as d;
    let p = words.word(at + 2);
    let texture = words.word(at + 4) as u64 | (words.word(at + 5) as u64) << 32;
    let source = b.source(texture).map(|s| stream::SourceInfo { width: s.width, height: s.height, format: 0, invalid: false });
    let mut round = None;
    for n in 0..words.word(at + 9) as usize {
        let base = at + d::HEADER + d::INSTANCE * n;
        let i = d::Instance { rect: core::array::from_fn(|k| words.word(base + k) as i32), params: core::array::from_fn(|k| words.word(base + 4 + k)) };
        if let Some(r) = d::source_clip(p, i, source).and_then(|i| d::clip(p, i, target.width, target.height, scissor)) {
            round = Some(round.map_or(r, |u| union(u, r)));
        }
    }
    round
}

/// The word up to which the draws from `at` on are in `group`, which began with the blended draw before them. Their copies
/// are made before that draw: a copy ends the device's render pass.
fn group_end(group: &mut Group, words: &(impl Words + ?Sized), mut at: usize, b: &impl Bindings, handle: u64, target: &TargetInfo, mut scissor: Option<[i32; 4]>) -> usize {
    while at < words.len() {
        let goes_on = match words.word(at) {
            bgl::SCISSOR => {
                scissor = Some([2, 3, 4, 5].map(|k| words.word(at + k) as i32));
                true
            }
            bgl::DRAW => {
                let rects = (0..words.word(at + 4) as usize).map(|n| [0, 1, 2, 3].map(|k| words.word(at + 5 + 4 * n + k) as i32));
                rects.filter_map(|r| stream::clipped(r, target.width, target.height, scissor)).all(|r| group.plain(r))
            }
            bgl::COPY => {
                let [source, destination] = [2, 8].map(|k| words.word(at + k) as u64 | (words.word(at + k + 1) as u64) << 32);
                let r = [4, 5, 6, 7, 10, 11].map(|k| words.word(at + k));
                match b.source(source).filter(|_| source != destination && destination == handle) {
                    Some(from) => stream::copy_clip(r, [from.width, from.height], [target.width, target.height])
                        .is_none_or(|[_, _, w, h, x, y]| group.plain([x, y, x + w, y + h])),
                    None => false,
                }
            }
            gpu_abi::draw::COMMAND => drawn_box(words, at, b, target, scissor).is_none_or(|r| {
                if gpu_abi::draw::blended(words.word(at + 2)) { group.blended(r).is_some() } else { group.plain(r) }
            }),
            paint::CLIP => true,
            paint::PAINT => painted_box(words, at, target, scissor).is_none_or(|r| group.blended(r).is_some()),
            _ => false,
        };
        if !goes_on {
            break;
        }
        at += words.word(at + 1) as usize;
    }
    at
}

/// The two triangles of a clipped rectangle, as clip coordinates.
fn quad([x0, y0, x1, y1]: [u32; 4]) -> [u32; 12] {
    let (cx0, cy0, cx1, cy1) = (clip_coord(x0), clip_coord(y0), clip_coord(x1), clip_coord(y1));
    [cx0, cy0, cx1, cy0, cx0, cy1, cx1, cy0, cx1, cy1, cx0, cy1]
}

/// Point 22: an extra GPU draw of the current target's pixel (0,0) with the solid program.
/// No CPU write reaches device pixels. Returns the next free vertex offset.
fn corrupt_pixel(enc: &mut Enc, o: &mut Objects, programs: &mut Bound, bound: &mut bool, vertex_buffer: u32, offset: u32) -> u32 {
    bind_programs(enc, o, programs, Bound::Solid);
    let f = rgba_floats(!super::super::POISON);
    enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &[pipe::SHADER_FRAGMENT, 0, f[0], f[1], f[2], f[3]]);
    bind_vertices(enc, bound, vertex_buffer);
    draw_vertices(enc, vertex_buffer, offset, &quad([0, 0, 1, 1]), 1)
}

/// Context creation's part of the warm-up: the fixed state, and the surface of the 1x1
/// scratch target `scratch` the catalogue's warm-up draws into. It compiles no program
/// (`docs/gui/gpu.md` section 1.4.1, program warm-up).
pub fn warm_base(enc: &mut Enc, o: &mut Objects, vertex_buffer: u32, scratch: u32, format: u32) {
    setup(enc, o, vertex_buffer);
    let s = o.take();
    enc.cmd(ccmd::CREATE_OBJECT, obj::SURFACE, &[s, scratch, format, 0, 0]);
    enc.oom |= o.surfaces.try_insert(scratch, s).is_err();
}

/// One step of the catalogue's asynchronous warm-up: rendering pipeline `p`'s programs,
/// created unless a submission already did, and one draw with them into the scratch target
/// `scratch` (its surface made by `warm_base`), sampling slots 0 to 2 reading the 1x1 texture
/// `scratch_texture`. Each pipeline draws in its own region of the vertex buffer, so no
/// step rewrites another's vertices. Like a submission, the step binds everything its draw
/// uses.
#[allow(clippy::too_many_arguments)]
pub fn warm_pipeline(
    enc: &mut Enc,
    o: &mut Objects,
    vertex_buffer: u32,
    scratch: u32,
    scratch_texture: u32,
    format: u32,
    flip_y: bool,
    p: u32,
) {
    let Some(&surface) = o.surfaces.get(&scratch) else {
        enc.oom = true;
        return;
    };
    bind_target(enc, surface, flip_y);
    let mut programs = Bound::None;
    let want = match p {
        gpu_abi::pipeline::SOLID => Bound::Solid,
        gpu_abi::pipeline::COPY => Bound::Copy,
        p => Bound::Catalogue(p),
    };
    bind_programs(enc, o, &mut programs, want);
    let texel = SourceRes { id: scratch_texture, format, width: 1, height: 1 };
    for slot in 0..3 {
        bind_view_at(enc, o, &texel, slot);
    }
    match want {
        Bound::Solid => {
            let f = rgba_floats(0xFF00_0000);
            enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &[pipe::SHADER_FRAGMENT, 0, f[0], f[1], f[2], f[3]]);
        }
        Bound::Copy => enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &[pipe::SHADER_FRAGMENT, 0, 0, 0, 0, 0]),
        _ => {
            // Valid, minimal constants exercise shader compilation on a one-pixel quad.
            let mut constants = [0u32; 34];
            constants[0] = pipe::SHADER_FRAGMENT;
            let params: &[u32] = match p {
                2 => &[0, 0, 0, 0, 1],
                3 | 4 => &[0, 0, 1, 1, 0, 0, 1, 1],
                // This off-glyph fragment reaches the coverage predicate's discard
                // before the dummy data-view fetch.
                8 => &[2, 2, 1, 1, 0],
                9 => &[0, 0, 0, 0, 1, 1, 1, 1],
                13 => &[0, 0, 1, 1, 0],
                14 => &[0, 1, 0],
                15 => &[0, 0, 1, 0, 0, 1],
                _ => &[],
            };
            constants[2..2 + params.len()].copy_from_slice(params);
            constants[26] = 1;
            constants[27] = 1;
            enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &constants);
        }
    }
    let mut bound = false;
    bind_vertices(enc, &mut bound, vertex_buffer);
    draw_vertices(enc, vertex_buffer, p * 48, &quad([0, 0, 1, 1]), 1);
}

fn probe_constants(words: &(impl Words + ?Sized), at: usize) -> [u32; 22] {
    let mut constants = [0; 22];
    constants[0] = pipe::SHADER_FRAGMENT;
    for (offset, slot) in constants[2..18].iter_mut().enumerate() {
        *slot = words.word(at + offset + 8);
    }
    constants[18] = words.word(at + 3);
    constants[19] = words.word(at + 2);
    constants
}

/// Compile and draw one first-use PROBE on private scratch, under its own fence.
pub fn warm_probe(enc: &mut Enc, o: &mut Objects, vertex_buffer: u32, scratch: u32,
    words: &(impl Words + ?Sized), at: usize, flip_y: bool) {
    let Some(&surface) = o.surfaces.get(&scratch) else {
        enc.oom = true;
        return;
    };
    bind_target(enc, surface, flip_y);
    bind_programs(enc, o, &mut Bound::None, Bound::Probe(words.word(at + 2)));
    enc.cmd(ccmd::SET_CONSTANT_BUFFER, 0, &probe_constants(words, at));
    bind_vertices(enc, &mut false, vertex_buffer);
    draw_vertices(enc, vertex_buffer, 0, &quad([0, 0, 1, 1]), 1);
}

/// Bytes of vertex data a stream with `drawn` drawn rectangles needs.
pub fn vertex_bytes(drawn: u64) -> u64 {
    drawn * 48
}

/// Bind the submission's vertex buffer before its first draw.
fn bind_vertices(enc: &mut Enc, bound: &mut bool, vertex_buffer: u32) {
    if !*bound {
        // SET_VERTEX_BUFFERS: stride, offset, resource, per buffer.
        enc.cmd(ccmd::SET_VERTEX_BUFFERS, 0, &[8, 0, vertex_buffer]);
        *bound = true;
    }
}

/// Write `rects` rectangles' vertices into the vertex buffer at byte `offset` and draw
/// them; returns the offset after them.
fn draw_vertices(enc: &mut Enc, vertex_buffer: u32, offset: u32, verts: &[u32], rects: usize) -> u32 {
    if enc.fixed_quad {
        // Dedicated unit clip-space quad region.
        const N: u32 = 0xBF80_0000;
        const P: u32 = 0x3F80_0000;
        if enc.vertex_words == 0 {
            write_vertices(enc, vertex_buffer, FIXED_QUAD_OFFSET, &[N,N,P,N,N,P,P,N,P,P,N,P]);
        }
        for v in verts.chunks_exact(12).take(rects) {
            let [x0,y0,x1,y1] = [v[0],v[1],v[8],v[9]].map(pixel_coord);
            enc.cmd(ccmd::SET_VIEWPORT_STATE, 0, &[
                0, scaled_int_bits((x1-x0) as i64,1), scaled_int_bits((y1-y0) as i64,1), 0x3F00_0000,
                scaled_int_bits((x0+x1) as i64,1), scaled_int_bits((y0+y1) as i64,1), 0x3F00_0000,
            ]);
            draw_range(enc, FIXED_QUAD_OFFSET/8, 6);
        }
        return FIXED_QUAD_OFFSET + 48;
    }
    let next = write_vertices(enc, vertex_buffer, offset, verts);
    draw_range(enc, offset / 8, (rects * 6) as u32);
    next
}

/// Invert clip_coord exactly on its integer 0..=16384 domain, using IEEE-754's
/// sign, exponent and significand. No floating-point instruction runs in the kernel.
fn pixel_coord(bits: u32) -> u32 {
    let magnitude = bits & 0x7FFF_FFFF;
    if magnitude == 0 { return HALF as u32; }
    let distance = (0x80_0000 | (magnitude & 0x7F_FFFF)) >> (137 - (magnitude >> 23));
    if bits >> 31 != 0 { HALF as u32 - distance } else { HALF as u32 + distance }
}

#[test]
fn fixed_quad_recovers_every_integer_pixel_coordinate() {
    for pixel in 0..=16384 { assert_eq!(pixel_coord(clip_coord(pixel)), pixel); }
}

/// Write vertices into the vertex buffer at byte `offset`; returns the offset after them.
fn write_vertices(enc: &mut Enc, vertex_buffer: u32, offset: u32, verts: &[u32]) -> u32 {
    let bytes = (verts.len() * 4) as u32;
    if let Some(vertices) = enc.vertices.as_mut() {
        enc.vertex_words += verts.len();
        if enc.sizing.is_none() {
            for &word in verts { if !vertices.push(word) { enc.oom = true; break; } }
        }
        return offset + bytes;
    }
    // RESOURCE_INLINE_WRITE: resource, level, usage, stride, layer stride, x, y, z, w, h,
    // d, then the data. A buffer's x and w are byte offsets and lengths.
    enc.cmd_with(
        ccmd::RESOURCE_INLINE_WRITE,
        0,
        &[vertex_buffer, 0, wire::transfer::WRITE | wire::transfer::DISCARD_RANGE, 0, 0, offset, 0, 0, bytes, 1, 1],
        verts,
    );
    offset + bytes
}

/// Draw `count` vertices from vertex `start` as triangles.
fn draw_range(enc: &mut Enc, start: u32, count: u32) {
    // DRAW_VBO: start, count, mode, indexed, instance count, index bias, start instance,
    // primitive restart, restart index, min index, max index, count from stream output.
    enc.cmd(ccmd::DRAW_VBO, 0, &[start, count, pipe::PRIM_TRIANGLES, 0, 1, 0, 0, 0, 0, start, start + count - 1, 0]);
}
