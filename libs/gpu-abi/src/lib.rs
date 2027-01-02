/*
Native interface constants derived from NVIDIA open-gpu-doc at
9fdf5c4062007929d9f4e6cbad9c9771fe61b880:
classes/{host/cla06f.h,3d/cla197.h}:
Copyright (c) 2020, NVIDIA CORPORATION. All rights reserved.
classes/dma-copy/cla0b5.h:
Copyright (c) 2019, NVIDIA CORPORATION. All rights reserved.
classes/display/cl927d.h:
Copyright (c) 1993-2022 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
Fault reasons from nouveau nvkm/engine/fifo/gk104.c (Linux v6.8):
Copyright 2012 Red Hat Inc.
Class selection from nouveau nvkm/engine/fifo/gk208.c (Linux v6.8):
Copyright 2013 Red Hat Inc.
2D limit from Mesa 24.3.4 src/gallium/drivers/nouveau/nvc0/nvc0_screen.c:
Copyright 2010 Christoph Bumiller

MIT License
Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
*/
//! Syscall 416's binary interface, shared by the kernel and userspace.
//!
//! `gpu(op, arg, len)` and its rules are `docs/gui/gpu.md` section 1.4; the argument
//! layouts, the BGL command stream and the codes in this crate are `docs/gui/gpu-abi.md`.
//! Every structure is little-endian and `#[repr(C)]` with its offsets fixed; reserved
//! fields are zero on the way in and the kernel writes them zero on the way out.
//!
//! [`stream`] defines the command stream and the validator the kernel runs over a
//! submission before anything reaches the device. [`float`] builds IEEE-754 binary32 bit
//! patterns from integers with integer arithmetic, for a kernel that never touches the FPU.

#![no_std]
#[cfg(any(feature = "alloc", test))]
extern crate alloc;

pub mod float;
pub mod stream;
pub mod probe;
pub mod screen;
#[cfg(any(feature = "alloc", test))]
pub mod screen_crc;

/// `test_control(op, arg, len)` (`docs/gui/gpu.md` section 1.8, BreenGL contract section 21).
pub const SYS_TEST_CONTROL: u64 = 415;
/// `gpu(op, arg, len)`.
pub const SYS_GPU: u64 = 416;
/// What `VERSION` returns.
pub const INTERFACE_VERSION: i64 = 1;
/// The pipeline catalogue's version (`docs/gui/gpu.md` section 1.3).
pub const CATALOGUE_VERSION: u32 = 1;

/// Op numbers of syscall 416.
pub mod op {
    pub const VERSION: u32 = 0;
    pub const CAPS: u32 = 1;
    pub const CONTEXT_CREATE: u32 = 2;
    pub const CONTEXT_DESTROY: u32 = 3;
    pub const RESOURCE_CREATE: u32 = 4;
    pub const RESOURCE_DESTROY: u32 = 5;
    pub const UPLOAD: u32 = 6;
    pub const SUBMIT: u32 = 7;
    pub const WAIT: u32 = 8;
    pub const READBACK: u32 = 9;
    pub const MODES: u32 = 10;
    pub const SET_MODE: u32 = 11;
    pub const PRESENT: u32 = 12;
    pub const COUNTERS: u32 = 13;
    /// Current physical dimensions and UI scale, without display diagnostics.
    pub const CURRENT_MODE: u32 = 14;
    /// The highest op the table defines; anything above is EINVAL.
    pub const LAST: u32 = 14;
}

/// The errno values the interface returns (Linux numbering), negated in the return value.
pub mod errno {
    pub const EPERM: i64 = 1;
    pub const EINTR: i64 = 4;
    pub const EIO: i64 = 5;
    pub const EAGAIN: i64 = 11;
    pub const ENOMEM: i64 = 12;
    pub const EFAULT: i64 = 14;
    pub const ENODEV: i64 = 19;
    pub const EINVAL: i64 = 22;
    /// The process has as many textures, targets, and buffers as it may have.
    pub const EMFILE: i64 = 24;
    pub const ENOSYS: i64 = 38;
    pub const ETIMEDOUT: i64 = 110;
    /// The context is gone: the watchdog gave it up or the device was reset. No call in it
    /// succeeds again; the program makes a new one (`docs/gui/gpu-abi.md`, "A lost context").
    pub const ESTALE: i64 = 116;
    pub const EDQUOT: i64 = 122;
}

/// A type every bit pattern of which is valid, so it can be copied to and from user
/// memory and zero-initialised.
///
/// # Safety
/// The type is `#[repr(C)]`, has no padding the layout leaves undefined, and holds only
/// integers and arrays of integers.
pub unsafe trait Plain: Copy {
    /// The all-zero value.
    const ZERO: Self;
}

/// Backends `CAPS` and record v2 name.
pub mod backend {
    pub const NONE: u32 = 0;
    pub const VIRGL: u32 = 4;
    pub const SVGA3D_DX: u32 = 5;
    /// Native GK208B; Breenix allocation, docs/gui/gpu.md section 1.6.4.
    pub const GK208: u32 = 6;
}

/// `Caps::status`: whether the device was admitted to the profile.
pub mod status {
    /// The device meets the profile; every op is available.
    pub const ADMITTED: u32 = 0;
    /// No GPU device with a 3D path was found.
    pub const NO_DEVICE: u32 = 1;
    /// The device lacks the capability `Caps::missing` names.
    pub const MISSING_CAPABILITY: u32 = 2;
    /// The device was found but failed to initialise.
    pub const DEVICE_FAILED: u32 = 3;
}

/// The profile's capabilities (`docs/gui/gpu.md` section 1.5, item 8), as `Caps::missing`
/// and test-control point 23's parameter name them.
pub mod capability {
    pub const NONE: u32 = 0;
    /// The device's 3D feature: VirGL, SVGA3D DX contexts, or native engine discovery.
    pub const FEATURE_3D: u32 = 1;
    /// A capability set the backend can read the profile from.
    pub const CAPABILITY_SET: u32 = 2;
    pub const BGRA_RENDER: u32 = 3;
    pub const BGRA_SAMPLE: u32 = 4;
    pub const RGBA_RENDER: u32 = 5;
    pub const RGBA_SAMPLE: u32 = 6;
    pub const R8_SAMPLE: u32 = 7;
    /// Integer shader operations.
    pub const INTEGER_OPS: u32 = 8;
    /// Integer-addressed texel fetch.
    pub const TEXEL_FETCH: u32 = 9;
    /// GPU region copies.
    pub const REGION_COPY: u32 = 10;
    /// A maximum 2D target size of at least 2560x1600.
    pub const TARGET_SIZE: u32 = 11;
    pub const LAST: u32 = 11;

    /// The name the kernel's refusal reason uses.
    pub const fn name(id: u32) -> &'static str {
        match id {
            FEATURE_3D => "3d-feature",
            CAPABILITY_SET => "capability-set",
            BGRA_RENDER => "b8g8r8a8-render",
            BGRA_SAMPLE => "b8g8r8a8-sample",
            RGBA_RENDER => "r8g8b8a8-render",
            RGBA_SAMPLE => "r8g8b8a8-sample",
            R8_SAMPLE => "r8-sample",
            INTEGER_OPS => "integer-ops",
            TEXEL_FETCH => "texel-fetch",
            REGION_COPY => "region-copy",
            TARGET_SIZE => "target-size",
            _ => "none",
        }
    }
}

/// `Caps::features`.
pub mod feature {
    /// VirGL: `VIRTIO_GPU_F_VIRGL` negotiated.
    pub const VIRGL: u32 = 1 << 0;
    /// VirGL: `VIRTIO_F_VERSION_1` negotiated.
    pub const VERSION_1: u32 = 1 << 1;
    /// SVGA3D: the DX-context capability entry is set.
    pub const DX_CONTEXT: u32 = 1 << 8;
    /// Native class discovery, not virtual feature negotiation (Breenix bit allocation).
    pub const NATIVE_CLASSES: u32 = 1 << 9;
}

/// Provenance of each native admission capability (Breenix wire allocation).
/// Three bits per capability id, id 1 at bit 0 of `Caps::capability_origins`.
pub mod capability_origin {
    pub const UNPROBED: u32 = 0;
    pub const CLASS_TABLE: u32 = 1;
    pub const CHIP_LIMIT: u32 = 2;
    pub const HARDWARE_READ: u32 = 3;
    pub const EXECUTABLE_PROBE: u32 = 4;
}

/// Backend 6's native evidence row; source symbols and pinned links are in
/// `docs/gui/gpu.md` section 1.8. Tags are Breenix allocations, not GPU replies.
pub mod gk208 {
    /// NV927D / KEPLER_CHANNEL_GPFIFO_A / KEPLER_DMA_COPY_A / KEPLER_B.
    /// Only advertise classes actually discovered on the selected chip.
    pub const CAPSET_IDS: [u32; 4] = [0x927d, 0xa06f, 0xa0b5, 0xa197];
    /// Primary graphics class; classes have no capset protocol version or GLSL level.
    pub const CAPSET_ID: u32 = 0xa197;
    pub const CAPSET_VERSION: u32 = 0;
    pub const SHADING_LEVEL: u32 = 0;
    /// Mesa nvc0_screen.c: PIPE_CAP_MAX_TEXTURE_2D_SIZE; also the shared ABI cap.
    pub const MAX_2D_SIZE: u32 = 16_384;
    /// A197 SET_REPORT_SEMAPHORE_D, RELEASE, after preceding writes, pipeline ALL.
    /// claim-lint:ok: Pinned cla197.h:3283-3307; source register in docs/gui/gpu.md.
    pub const DRAW_RELEASE: u32 = 0xa197_1b0c;
    /// A0B5 LAUNCH_DMA with engine-ordered semaphore release (upload/readback/copy).
    pub const TRANSFER_RELEASE: u32 = 0xa0b5_0300;
    /// 927D UPDATE, accepted only after notifier completion AND confirmed latch.
    /// PRESENT has no kind field; backend 6 implies this kind for present_status.
    pub const EVO_UPDATE_LATCH: u32 = 0x927d_0080;
    /// Matched native release/latch with no relevant engine fault, not a device reply.
    pub const SUCCESS: u32 = 0x6000_0000;
    /// Tag plus gk104_fifo_mmu_fault_reason's native 0x00..0x0f reason.
    /// A fault must also be attributed to the submitted channel/instance/epoch.
    pub const MMU_FAULT_FIRST: u32 = 0x6001_0000;
    pub const MMU_FAULT_LAST: u32 = 0x6001_000f;
    /// Unmapped-directory/table controls must observe the actual PDE/PTE reason.
    pub const MMU_FAULT_PDE: u32 = 0x6001_0000;
    pub const MMU_FAULT_PTE: u32 = 0x6001_0002;
}

/// `Caps::profile`.
pub mod profile {
    pub const INTEGER_OPS: u32 = 1 << 0;
    pub const TEXEL_FETCH: u32 = 1 << 1;
    pub const REGION_COPY: u32 = 1 << 2;
}

/// BGL pixel formats (also record v2's `format`).
pub mod format {
    pub const B8G8R8A8: u32 = 0;
    pub const R8G8B8A8: u32 = 1;
    pub const R8: u32 = 2;

    /// Bytes per pixel.
    pub const fn bytes(format: u32) -> u32 {
        match format {
            B8G8R8A8 | R8G8B8A8 => 4,
            R8 => 1,
            _ => 0,
        }
    }
}

/// `FormatCaps::flags`.
pub mod format_flag {
    pub const SAMPLE: u32 = 1 << 0;
    pub const RENDER: u32 = 1 << 1;
}

/// The pipeline catalogue (`docs/gui/gpu.md` section 1.3), numbered in the table's order.
pub mod pipeline {
    pub const SOLID: u32 = 0;
    pub const COPY: u32 = 1;
    pub const COPY_SCALED: u32 = 2;
    pub const NEAREST_SCALED: u32 = 3;
    pub const BOX_FILTER: u32 = 4;
    pub const OVER: u32 = 5;
    pub const OVER_STRAIGHT: u32 = 6;
    pub const COVERAGE: u32 = 7;
    pub const COVERAGE_SPANS: u32 = 8;
    pub const BITMAP_TEXT: u32 = 9;
    pub const LINE: u32 = 10;
    pub const CIRCLE_FILL: u32 = 11;
    pub const CIRCLE_OUTLINE: u32 = 12;
    pub const ROUNDED_RECT: u32 = 13;
    pub const GRADIENT_V: u32 = 14;
    pub const TRIANGLE: u32 = 15;
    pub const PROBE_INT: u32 = 16;
    pub const COUNT: u32 = 17;

    /// Per-fragment steps of a pipeline whose cost does not depend on its geometry
    /// (section 1.4.1, the work estimate). `None` for pipelines not built yet.
    pub const fn steps(pipeline: u32) -> Option<u64> {
        match pipeline {
            SOLID | COPY => Some(1),
            PROBE_INT => Some(crate::probe::STEPS),
            _ => None,
        }
    }

    /// Whether a pipeline samples a texture, and so is drawn with `DRAW_SAMPLED`.
    pub const fn samples(pipeline: u32) -> bool {
        matches!(pipeline, COPY | COPY_SCALED | NEAREST_SCALED | BOX_FILTER | OVER | OVER_STRAIGHT | COVERAGE | BITMAP_TEXT)
    }
}

/// `RESOURCE_CREATE` kinds.
pub mod kind {
    pub const TARGET: u32 = 1;
    pub const TEXTURE: u32 = 2;
    pub const BUFFER: u32 = 3;
}

/// A fence's outcome, as `Wait::status` reports it.
pub mod fence_status {
    /// The device completed the submission.
    pub const OK: u32 = 0;
    /// The device answered the submission with an error; `Wait::answer` is its answer.
    /// Two in a row on one context quarantine that context only.
    pub const DEVICE_ERROR: u32 = 1;
    /// The watchdog found the submission hung and quarantined its context.
    pub const DEVICE_HUNG: u32 = 2;
    /// The device was reset with the submission outstanding (a device fault, or the
    /// watchdog's no-progress condition).
    pub const DEVICE_RESET: u32 = 3;
    /// The device answered the submission with another submission's fence.
    pub const FENCE_MISMATCH: u32 = 4;
}

/// A context's state, as `Counters::state` reports it.
pub mod context_state {
    /// Live, with its fixed rendering catalogue's warm-up complete.
    pub const LIVE: u64 = 0;
    /// The watchdog, or two device errors in a row, quarantined it: further submissions
    /// are refused with ESTALE.
    pub const QUARANTINED: u64 = 1;
    /// The device was reset under it: further submissions are refused with ESTALE.
    pub const RESET: u64 = 2;
    /// Live, with its fixed rendering catalogue still warming on the GPU worker; it accepts
    /// the same operations as `LIVE` (ruling 33, #1725).
    pub const WARMING: u64 = 3;
}

/// Limits of section 1.4.1 and the kernel's quotas.
pub mod limits {
    /// Draws per submission.
    pub const DRAWS: u64 = 65_536;
    /// Instances per submission.
    pub const INSTANCES: u64 = 1_048_576;
    /// Bytes of buffers one submission may name.
    pub const BUFFER_BYTES: u64 = 64 << 20;
    /// The distinct buffers that one stream may name.
    pub const BUFFERS: usize = 64;
    /// Steps of work per submission, all together.
    pub const WORK: u64 = 1 << 31;
    /// Steps of work in one pixel of one instance. BreenGL's other systems allow 2^29, and VirGL needs the
    /// smaller limit (`docs/gui/gpu-abi.md`).
    pub const PIXEL: u64 = 1 << 27;
    /// Steps for each command, and for each of its instances, also one that draws nothing.
    pub const COMMAND: u64 = 1 << 12;
    pub const INSTANCE: u64 = 1 << 8;
    /// Steps for each time that the device begins on a target: for a `CLEAR` of all of it, for a `COPY`, and
    /// for the first draw after either, or after a `BEGIN` of another target.
    pub const PASS: u64 = 1 << 19;
    /// The pixels between the boxes of two blended draws that one copy for both may take,
    /// and all such pixels in a submission. The estimate charges them.
    pub const COPY_BETWEEN: u64 = 1 << 16;
    pub const COPIES_BETWEEN: u64 = 1 << 24;
    /// Submissions in flight per context.
    pub const IN_FLIGHT: usize = 4;
    /// The longest stream `SUBMIT` reads, in bytes.
    pub const STREAM_BYTES: u64 = 80 << 20;
    /// Contexts per process.
    pub const CONTEXTS: usize = 8;
    /// The largest target or texture side.
    pub const SIDE: u32 = 16_384;
    /// The watchdog's hang threshold and its no-progress threshold before a reset.
    pub const WATCHDOG_NS: u64 = 2_000_000_000;
}

/// One format's capability entry in [`Caps`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormatCaps {
    pub format: u32,
    pub flags: u32,
}

/// One scanout in [`Caps`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanoutInfo {
    pub enabled: u32,
    pub width: u32,
    pub height: u32,
    pub reserved: u32,
}

/// `CAPS`: the profile record (512 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Caps {
    /// 1.
    pub version: u32,
    /// 512.
    pub size: u32,
    /// One of [`status`].
    pub status: u32,
    /// The [`capability`] that kept the device out, when `status` says so.
    pub missing: u32,
    /// One of [`backend`].
    pub backend: u32,
    /// [`feature`] bits.
    pub features: u32,
    /// The capability set the profile was read from, and its version.
    pub capset_id: u32,
    pub capset_version: u32,
    /// How many distinct capability set ids the device lists, and which (ascending).
    pub capset_count: u32,
    pub capset_ids: [u32; 8],
    /// B8G8R8A8, R8G8B8A8 and R8, in that order.
    pub formats: [FormatCaps; 3],
    /// [`profile`] bits.
    pub profile: u32,
    /// Virtual shading-language level; 0 for native machine-code catalogues.
    pub shading_level: u32,
    /// The largest target: the device's 2D maximum, capped at 16,384.
    pub max_width: u32,
    pub max_height: u32,
    pub catalogue_version: u32,
    /// Bit `n` set: catalogue pipeline `n` is implemented.
    pub pipelines: u32,
    /// How many scanouts the device reports.
    pub scanout_count: u32,
    /// Backend 6: eleven three-bit origins, low word first; bits 33..63 zero.
    /// Backends 4/5: reserved zero. No offsets or version change.
    pub capability_origins: [u32; 2],
    /// Virtual capset renderer, or native chip identity string, NUL-padded.
    pub renderer: [u8; 64],
    /// Why the device is not admitted, NUL-padded; empty when it is.
    pub reason: [u8; 64],
    pub scanouts: [ScanoutInfo; 16],
}

impl Caps {
    /// Native capability provenance, or UNPROBED for a non-native/unknown id.
    /// Unknown origin codes 5..7 are invalid on the wire, not evidence of support.
    pub const fn capability_origin(&self, id: u32) -> u32 {
        if self.backend != backend::GK208 || id == 0 || id > capability::LAST {
            return capability_origin::UNPROBED;
        }
        let packed = self.capability_origins[0] as u64
            | ((self.capability_origins[1] as u64) << 32);
        ((packed >> ((id - 1) * 3)) & 7) as u32
    }
}

/// Renderer preparation requirements, one bit per rendering pipeline. Flags 0
/// retain the general-purpose full catalogue; profile programs are not included.
pub mod context_flags {
    pub const ALL: u32 = (1 << super::pipeline::PROBE_INT) - 1;
    /// Opt in to a nonempty preparation mask in the low pipeline bits.
    pub const PREPARE: u32 = 1 << 31;

    pub const fn requirements(flags: u32) -> Option<u32> {
        if flags == 0 { return Some(ALL); }
        if flags & !(PREPARE | ALL) != 0 || flags & PREPARE == 0 || flags & ALL == 0 {
            None
        } else {
            Some(flags & ALL)
        }
    }
}

/// `CONTEXT_CREATE` (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextCreate {
    /// Out: the new context's handle.
    pub handle: u64,
    /// In: preparation requirements (`context_flags`), or 0 for the full catalogue.
    pub flags: u32,
    /// Out: how many fixed rendering-catalogue programs had warmed when creation returned;
    /// a progress snapshot, not the completion signal (`Counters::state`).
    pub warmed: u32,
    pub reserved: [u64; 2],
}

/// `CONTEXT_DESTROY` and `RESOURCE_DESTROY` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    pub handle: u64,
    pub reserved: u64,
}

/// `RESOURCE_CREATE` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceCreate {
    /// One of [`kind`].
    pub kind: u32,
    /// One of [`format`]; 0 for a buffer.
    pub format: u32,
    /// Pixels, for a target or texture; 0 for a buffer.
    pub width: u32,
    pub height: u32,
    /// Bytes, for a buffer; 0 otherwise.
    pub size: u64,
    /// Out: the new resource's handle.
    pub handle: u64,
    /// Creation intent from [`resource_flag`].
    pub flags: u32,
    pub reserved: [u32; 3],
}

/// `UPLOAD` (64 bytes): a rectangle of the caller's pixels into a texture, or a byte range
/// into a buffer, sent in `context` (`docs/gui/gpu-abi.md`, `UPLOAD`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upload {
    pub context: u64,
    pub resource: u64,
    /// The rectangle, clipped to the resource; for a buffer `x` is the first byte, `width`
    /// the byte count, `y` 0 and `height` 1.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// The caller's pixels, how many bytes are there, and the row stride.
    pub pixels: u64,
    pub pixels_len: u64,
    pub stride: u32,
    /// One of [`upload_source`].
    pub source: u32,
    /// One of [`purpose`].
    pub purpose: u32,
    pub reserved: u32,
}

/// `Upload::source`: the layout of the caller's pixels.
pub mod upload_source {
    /// Bytes B, G, R, A.
    pub const B8G8R8A8: u32 = 0;
    /// Bytes R, G, B, A.
    pub const R8G8B8A8: u32 = 1;
    /// One byte: an R8 texel, or a buffer byte.
    pub const R8: u32 = 2;
    /// Bytes B, G, R; alpha 255.
    pub const B8G8R8: u32 = 3;
    /// Bytes R, G, B; alpha 255.
    pub const R8G8B8: u32 = 4;

    /// Bytes per source pixel, 0 for an unknown layout.
    pub const fn bytes(source: u32) -> u32 {
        match source {
            B8G8R8A8 | R8G8B8A8 => 4,
            R8 => 1,
            B8G8R8 | R8G8B8 => 3,
            _ => 0,
        }
    }

    /// Whether a resource of `kind` and BGL `format` takes this source.
    pub const fn fits(source: u32, kind: u32, format: u32) -> bool {
        match kind {
            crate::kind::BUFFER => source == R8,
            crate::kind::TEXTURE => match format {
                crate::format::R8 => source == R8,
                crate::format::B8G8R8A8 | crate::format::R8G8B8A8 => matches!(source, B8G8R8A8 | R8G8B8A8 | B8G8R8 | R8G8B8),
                _ => false,
            },
            _ => false,
        }
    }

    /// The `(b, g, r, a)` channels of the source pixel at the start of `px`.
    pub fn channels(source: u32, px: &[u8]) -> [u8; 4] {
        match source {
            B8G8R8A8 => [px[0], px[1], px[2], px[3]],
            R8G8B8A8 => [px[2], px[1], px[0], px[3]],
            B8G8R8 => [px[0], px[1], px[2], 255],
            R8G8B8 => [px[2], px[1], px[0], 255],
            _ => [0, 0, px[0], 255],
        }
    }
}

/// `Upload::purpose` (`docs/gui/gpu.md` section 2.4).
pub mod purpose {
    pub const IMAGE: u32 = 1;
    pub const FIXTURE: u32 = 2;
}

/// `RESOURCE_CREATE` flags (`docs/gui/gpu-abi.md`).
pub mod resource_flag {
    /// A target that may be presented. Invalid for textures and buffers.
    pub const SCANOUT: u32 = 1;
}

/// `SUBMIT` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Submit {
    pub context: u64,
    /// The stream's address and length in bytes (a multiple of 4).
    pub stream: u64,
    pub length: u64,
    /// Out: the submission's fence.
    pub fence: u64,
    /// Out, on EINVAL or EDQUOT: the failing command's index and [`stream::error`] code.
    pub error_index: u32,
    pub error: u32,
    /// Out: the submission's work estimate in fragment-steps.
    pub estimate: u64,
    pub reserved: [u64; 2],
}

/// `WAIT` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    pub context: u64,
    pub fence: u64,
    /// Nanoseconds; 0 polls.
    pub timeout_ns: u64,
    /// Out: the fence's [`fence_status`] once it has completed.
    pub status: u32,
    /// Out: the virtual response type or tagged native fault for a `DEVICE_ERROR`.
    pub answer: u32,
    pub reserved: [u64; 2],
}

/// `READBACK` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readback {
    pub target: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Where the canonical BGRA rows go, how many bytes are there, and the row stride.
    pub pixels: u64,
    pub pixels_len: u64,
    pub stride: u32,
    /// Out on EIO: one of `readback_reason`; 0 on input.
    pub reason: u32,
    /// Where the 1,024-byte record v2 goes.
    pub record: u64,
    /// Out on target-invalid: the submission that invalidated it; 0 on input.
    pub failed_submission: u64,
}

/// `READBACK`'s EIO reasons (`docs/gui/gpu-abi.md`, the `READBACK` table).
/// An EIO reports the reason selected from the observed failure.
pub mod readback_reason {
    pub const NONE: u32 = 0;
    /// The two complementary-poison observations differ.
    pub const UNWRITTEN: u32 = 1;
    /// A transfer's answer lacks the fence flag or echoes another fence.
    pub const FENCE_MISMATCH: u32 = 2;
    /// An observation claiming the scanout names a resource other than the confirmed binding.
    pub const RESOURCE_MISMATCH: u32 = 3;
    /// The target is invalid; `failed_submission` names the submission that made it so.
    pub const TARGET_INVALID: u32 = 4;
    /// The device answered a readback transfer with an error.
    pub const DEVICE_ERROR: u32 = 5;
    /// The watchdog ended a transfer the device had not answered.
    pub const DEVICE_HUNG: u32 = 6;
    /// A device reset was decided while a transfer was outstanding.
    pub const DEVICE_RESET: u32 = 7;
    /// The target was lost to an earlier device reset.
    pub const TARGET_LOST: u32 = 8;
    /// The target's handle was destroyed while the readback waited for its writers.
    pub const TARGET_DROPPED: u32 = 9;
    /// A `PRESENT` binding or replacing the target was sent and has not completed.
    pub const BINDING_UNKNOWN: u32 = 10;
    /// A composed scanout observation whose composite sampled more than the record's 16
    /// window entries (414 op 22, ruling B13).
    pub const COMPOSITE_OVERFLOW: u32 = 11;
    /// A composite's source render had not completed OK before its sampling was sent.
    pub const WINDOW_RENDER_NOT_READY: u32 = 12;
}

/// One display mode (gpu-abi.md, G7 display interface).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode { pub width: u32, pub height: u32, pub scale: u32, pub reserved: u32 }
/// MODES output. Device identities describe the display; they are not resource handles.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    pub version: u32, pub size: u32, pub count: u32, pub current: u32,
    pub max_width: u32, pub max_height: u32, pub owner_depth: u32, pub binding_known: u32,
    pub modes: [Mode; 2],
    pub scanout_resource: u64, pub console_resource: u64,
    pub console_draws: u64, pub console_fixture_bytes: u64, pub handoff: u64,
    pub firmware_hash_at_handoff: u64, pub firmware_hash_now: u64,
    /// Kernel write operations to the firmware framebuffer since handoff (ruling 50).
    pub firmware_writes_after_handoff: u64,
    /// Modes beyond the first pair occupy the former reserved tail (offset 128).
    pub extra_modes: [Mode; 8],
}
impl Modes {
    /// The wire catalogue has two legacy entries and eight extension entries.
    pub fn mode_list(&self) -> impl Iterator<Item = (u32, Mode)> + '_ {
        self.modes.iter().chain(self.extra_modes.iter()).copied()
            .take(self.count as usize).enumerate().map(|(i,m)| (i as u32,m))
    }
    pub fn current_mode(&self) -> Option<Mode> {
        self.mode_list().find(|(i,_)| *i == self.current).map(|(_,m)|m)
    }
    pub fn native_mode(&self) -> Option<(u32, Mode)> {
        self.mode_list().filter(|(_,m)|m.scale==1 && self.mode_list().any(|(_,high)|
            high.scale==2 && m.width.checked_mul(2)==Some(high.width)
                && m.height.checked_mul(2)==Some(high.height)))
            .max_by_key(|(_,m)|u64::from(m.width)*u64::from(m.height))
    }
    pub fn scale2_mode(&self) -> Option<(u32, Mode)> {
        self.mode_list().filter(|(_,m)|m.scale==2)
            .max_by_key(|(_,m)|u64::from(m.width)*u64::from(m.height))
    }
    pub fn smallest_mode(&self) -> Option<(u32, Mode)> {
        self.mode_list().min_by_key(|(_,m)|u64::from(m.width)*u64::from(m.height))
    }
}
/// SET_MODE input.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetMode { pub index: u32, pub reserved: [u32; 3] }

/// Phase of a refused SET_MODE transaction.
pub mod mode_phase {
    pub const VALIDATION: u32 = 1;
    pub const SHARED_TRANSITION: u32 = 2;
    pub const DRAIN_FLIP: u32 = 3;
    pub const RASTER: u32 = 4;
    pub const RASTER_GET: u32 = 5;
    pub const RASTER_NOTIFIER: u32 = 6;
    pub const RASTER_LATCH: u32 = 7;
    pub const RECORD: u32 = 8;
}
/// Extended SET_MODE argument. Input is index; remaining fields are reserved.
/// On refusal the syscall returns -errno and copies out this bounded record.
/// The original 16-byte SetMode argument remains available to existing callers.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeReport {
    pub index: u32,
    pub reserved: [u32; 3],
    pub errno: i64,
    pub phase: u32,
    pub reason_len: u32,
    pub elapsed_ns: u64,
    /// Native pending resource encoded as resource + 1; absent is 0.
    /// Shared outstanding count when phase is SHARED_TRANSITION.
    pub pending: u64,
    pub get: u32,
    pub put: u32,
    pub notifier: u32,
    pub reserved_tail: u32,
    pub reason_bytes: [u8; 192],
}
impl ModeReport {
    pub fn refused(index: u32, errno: i64, phase: u32, elapsed_ns: u64,
        state: [u64; 4], reason: &str) -> Self {
        let mut r = Self::ZERO;
        r.index = index; r.errno = errno; r.phase = phase; r.elapsed_ns = elapsed_ns;
        r.pending = state[0]; r.get = state[1] as u32;
        r.put = state[2] as u32; r.notifier = state[3] as u32;
        let mut end = reason.len().min(r.reason_bytes.len());
        while !reason.is_char_boundary(end) { end -= 1; }
        r.reason_bytes[..end].copy_from_slice(&reason.as_bytes()[..end]);
        r.reason_len = end as u32;
        r
    }
    pub fn reason(&self) -> &str {
        core::str::from_utf8(&self.reason_bytes[..(self.reason_len as usize).min(self.reason_bytes.len())])
            .unwrap_or("invalid mode refusal reason")
    }
    pub fn phase_name(&self) -> &'static str {
        match self.phase {
            mode_phase::VALIDATION => "validation",
            mode_phase::SHARED_TRANSITION => "shared-transition",
            mode_phase::DRAIN_FLIP => "drain-flip",
            mode_phase::RASTER => "raster",
            mode_phase::RASTER_GET => "raster-get",
            mode_phase::RASTER_NOTIFIER => "raster-notifier",
            mode_phase::RASTER_LATCH => "raster-latch",
            mode_phase::RECORD => "record",
            _ => "none",
        }
    }
}

/// `PRESENT` (32 bytes). Binds the whole target to scanout 0 and flushes it in
/// `context`, one of the caller's live contexts.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Present {
    pub target: u64,
    /// Out: a fence of `context` (`ns << 32 | n`, in sequence with its `SUBMIT`s);
    /// 0 on input.
    pub fence: u64,
    /// Out: the device's answer to the flush; 0 on input.
    pub answer: u32,
    pub reserved: u32,
    /// In: the context the bind and flush are sent in.
    pub context: u64,
}

/// `COUNTERS` (256 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counters {
    /// In: a context handle, or 0 for the whole calling process.
    pub context: u64,
    pub submissions: u64,
    pub draws: u64,
    pub instances: u64,
    pub fragment_area: u64,
    pub work_estimate: u64,
    /// Source bytes `UPLOAD` read with purpose Image, and with purpose Fixture.
    pub uploads_image: u64,
    pub uploads_fixture: u64,
    pub readbacks: u64,
    /// Submissions that waited for room because four were in flight.
    pub ring_waits: u64,
    /// Fences the device answered with an error.
    pub device_errors: u64,
    /// A context's [`context_state`]; 0 for the process.
    pub state: u64,
    /// The process's live context handles.
    pub contexts: u64,
    /// The process's device contexts not yet destroyed, including destroyed handles
    /// whose work has not completed.
    pub device_contexts: u64,
    /// The process's live resource handles.
    pub resources: u64,
    /// Guest backing bytes the process's resources hold.
    pub resource_bytes: u64,
    /// For a context: how many programs whose warm-up has completed: the fixed rendering
    /// catalogue's as its asynchronous warm-up proceeds, and each `probe_int` routine's pair
    /// from that routine's first PROBE.
    pub warmed: u64,
    /// `SUBMIT`'s private copies and device vertex storage charged to the process while they
    /// are held; the GPU memory quota limits `resource_bytes` and this together.
    pub copy_bytes: u64,
    pub reserved: [u64; 14],
}

/// Record v2 (`docs/gui/gpu.md` section 1.8), as raw bytes with its field offsets.
pub mod record {
    pub const SIZE: usize = 1024;
    pub const VERSION: u32 = 2;
    pub const VERSION_OFF: usize = 0;
    pub const SIZE_OFF: usize = 4;
    pub const SERIAL: usize = 8;
    pub const BACKEND: usize = 16;
    pub const BOUNDARY: usize = 20;
    pub const FLAGS: usize = 24;
    pub const FORMAT: usize = 28;
    pub const X: usize = 32;
    pub const Y: usize = 36;
    pub const WIDTH: usize = 40;
    pub const HEIGHT: usize = 44;
    pub const TARGET_WIDTH: usize = 48;
    pub const TARGET_HEIGHT: usize = 52;
    pub const STRIDE: usize = 56;
    pub const CANONICAL: usize = 60;
    pub const CONTEXT: usize = 64;
    pub const TARGET: usize = 72;
    pub const RESOURCE: usize = 80;
    pub const GENERATION: usize = 88;
    pub const RENDER_SERIAL: usize = 96;
    pub const RENDER_FENCE: usize = 104;
    pub const RENDER_STATUS: usize = 112;
    pub const RENDER_KIND: usize = 116;
    pub const READBACK_FENCE: usize = 120;
    pub const READBACK_STATUS: usize = 128;
    pub const READBACK_KIND: usize = 132;
    pub const READBACK_SURFACE: usize = 136;
    pub const READBACK_MOB: usize = 144;
    pub const COPY_KIND: usize = 152;
    pub const COPY_STATUS: usize = 156;
    pub const POISON: usize = 160;
    pub const UNWRITTEN: usize = 164;
    pub const COMMIT: usize = 168;
    pub const COMPOSITE_SERIAL: usize = 176;
    pub const PRESENT_FENCE: usize = 184;
    pub const PRESENT_STATUS: usize = 192;
    pub const WINDOW_COUNT: usize = 196;
    pub const WINDOWS: usize = 200;
    pub const RENDERER: usize = 712;
    pub const RESERVED: usize = 776;
    /// `canonical`: four BGRA bytes per pixel; one byte per pixel of an R8 texture.
    pub const CANONICAL_BGRA: u32 = 0;
    pub const CANONICAL_R8: u32 = 1;
    /// Boundary code 4: the host renderer and window are outside the guest's view.
    pub const BOUNDARY_HOST: u32 = 4;
    /// Boundary 5: native device memory and display status; external light is unobserved.
    pub const BOUNDARY_NATIVE: u32 = 5;
}

/// Test-control points the effort owns (`docs/gui/gpu.md` section 1.8), with the ops of
/// system call 415. Every point is one-shot: it affects the next occurrence of its event,
/// counts one firing and disarms itself.
pub mod test_point {
    /// BreenGL's points the GPU core builds (`docs/gui/gpu-abi.md`, test-control points): the
    /// next `SUBMIT` holds IRQs masked for 2 ms during validation, and the next syscall 416
    /// call writes the 33-byte diagnostic through `serial_println!`.
    pub const IRQ_HOLD: u32 = 2;
    pub const EMIT_DIAGNOSTIC: u32 = 3;
    pub const FIRST: u32 = 19;
    pub const SKIP_TRANSFER: u32 = 19;
    pub const STALE_FENCE: u32 = 20;
    pub const WRONG_RESOURCE: u32 = 21;
    pub const CORRUPT_PIXEL: u32 = 22;
    pub const MASK_CAPABILITY: u32 = 23;
    pub const PROFILE_VIOLATION: u32 = 24;
    pub const SKIP_PRESENT_FLUSH: u32 = 25;
    pub const WRONG_SCANOUT: u32 = 26;
    pub const DEVICE_ERROR: u32 = 27;
    pub const SUPPRESS_DRAW: u32 = 28;
    pub const WRONG_TEXTURE: u32 = 29;
    pub const SKIP_UPLOAD_VISIBILITY: u32 = 30;
    pub const WITHHOLD_FENCE: u32 = 31;
    pub const LAST: u32 = 31;
    /// The users effort's point (`docs/users/design.md`, K1): the target thread's next
    /// credential lookup finds no process, as a thread outliving its process row would.
    pub const CRED_ORPHAN: u32 = 32;

    /// Whether system call 415 allocates the point, including reserved GPU points
    /// whose layer has not been built yet.
    pub const fn defined(point: u32) -> bool {
        matches!(point, IRQ_HOLD | EMIT_DIAGNOSTIC | CRED_ORPHAN)
            || (point >= FIRST && point <= LAST)
    }

    /// `WITHHOLD_FENCE`'s parameter: ignore one fence's completion (the default); stop
    /// taking any completion from the device until it is reset; or fence depth: keep the
    /// answers to the next context's first four submissions unpublished until a fifth
    /// `SUBMIT` on that context waits at the four-in-flight limit.
    pub const WITHHOLD_ONE: u64 = 0;
    pub const WITHHOLD_ALL: u64 = 1;
    pub const WITHHOLD_DEPTH: u64 = 2;

    /// Whether the effort has built the point. The rest of 19 to 31 are reserved: they
    /// arm (behind the same latch and caller checks) and do nothing until their layer
    /// is built.
    pub const fn built(point: u32) -> bool {
        matches!(
            point,
            IRQ_HOLD | EMIT_DIAGNOSTIC | SKIP_TRANSFER | STALE_FENCE | WRONG_RESOURCE | CORRUPT_PIXEL | MASK_CAPABILITY | DEVICE_ERROR | SUPPRESS_DRAW
                | WRONG_TEXTURE | SKIP_UPLOAD_VISIBILITY | WITHHOLD_FENCE | CRED_ORPHAN
        )
    }
}

/// System call 415's ops and arguments (BreenGL contract section 21).
pub mod test_control {
    pub const STATE: u32 = 0;
    pub const ARM: u32 = 1;
    pub const DISARM_ALL: u32 = 2;
    pub const FIRED: u32 = 3;
    pub const RESIDENT_CENSUS: u32 = 5;
    /// Root only, `arg` and `len` 0: before a suite's memory reading, drop
    /// the block cache's clean, unpinned entries, then give the slab layer's
    /// cached objects and each span arena's kept empty span back; returns
    /// how many entries were dropped. EAGAIN when the release was incomplete.
    pub const RELEASE_CACHES: u32 = 6;
    /// Root only, `arg` a `TcStallExec` of its own size: hold one process
    /// inside its next exec's image population until a kill or a release,
    /// and report how the hold ended (`stall_exec`).
    pub const STALL_EXEC: u32 = 7;
    /// The highest defined op; an op above it is EINVAL.
    pub const LAST: u32 = STALL_EXEC;

    pub mod resident_census {
        pub const BEFORE: u64 = 0;
        pub const AFTER: u64 = 1;
        pub const REPORT: u64 = 2;
        pub const DISCARD: u64 = 3;
    }
}

/// `test_control` `STALL_EXEC`'s actions (`TcStallExec::action`) and the
/// states its `STATE` action reports (`TcStallExec::state`). One process is
/// armed at a time. Outside `test_control`, whose `u32` constants are ops.
pub mod stall_exec {
    /// Arm for `pid`, replacing an armed process that has not stalled;
    /// EBUSY while a process is held.
    pub const ARM: u32 = 0;
    /// Report `pid`'s state.
    pub const STATE: u32 = 1;
    /// Let a held process continue its exec, or disarm an armed one.
    pub const RELEASE: u32 = 2;

    /// Not the armed process, or no process is armed.
    pub const IDLE: u32 = 0;
    /// Armed: the process's next exec population will stall.
    pub const ARMED: u32 = 1;
    /// Held inside its exec's image population now.
    pub const STALLED: u32 = 2;
    /// A kill ended the hold, and the exec failed with EINTR.
    pub const KILLED: u32 = 3;
    /// A release ended the hold, and the exec went on.
    pub const RELEASED: u32 = 4;
    /// The point fired where the process could not park, and the exec went on.
    pub const UNHELD: u32 = 5;
}

/// `test_control` `STALL_EXEC` (16 bytes). `state` is 0 on entry and is
/// written back by the `STATE` action.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcStallExec {
    pub action: u32,
    pub state: u32,
    pub pid: u64,
}

/// `test_control` `ARM` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcArm {
    pub point: u32,
    pub reserved: u32,
    pub target: u64,
    pub param: u64,
}

/// `test_control` `FIRED` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcFired {
    pub point: u32,
    pub reserved: u32,
    pub count: u64,
}

macro_rules! plain {
    ($($t:ty),*) => {
        $(
            // SAFETY: each is #[repr(C)] over integers and integer arrays, with its
            // fields laid out without implicit padding (checked by the sizes below).
            unsafe impl Plain for $t {
                const ZERO: Self = unsafe { core::mem::zeroed() };
            }
        )*
    };
}

plain!(Mode, Modes, SetMode, ModeReport, Caps, ContextCreate, Handle, ResourceCreate, Upload, Submit, Wait, Readback, Present, Counters, TcArm, TcFired, TcStallExec);

const _: () = {
    assert!(core::mem::size_of::<FormatCaps>() == 8);
    assert!(core::mem::size_of::<ScanoutInfo>() == 16);
    assert!(core::mem::size_of::<Caps>() == 512);
    assert!(core::mem::offset_of!(Caps, formats) == 68);
    assert!(core::mem::offset_of!(Caps, profile) == 92);
    assert!(core::mem::offset_of!(Caps, capability_origins) == 120);
    assert!(core::mem::offset_of!(Caps, renderer) == 128);
    assert!(core::mem::offset_of!(Caps, reason) == 192);
    assert!(core::mem::offset_of!(Caps, scanouts) == 256);
    assert!(core::mem::size_of::<ContextCreate>() == 32);
    assert!(core::mem::size_of::<Handle>() == 16);
    assert!(core::mem::size_of::<ResourceCreate>() == 48);
    assert!(core::mem::offset_of!(ResourceCreate, flags) == 32);
    assert!(core::mem::offset_of!(ResourceCreate, reserved) == 36);
    assert!(core::mem::size_of::<Upload>() == 64);
    assert!(core::mem::offset_of!(Upload, x) == 16);
    assert!(core::mem::offset_of!(Upload, pixels) == 32);
    assert!(core::mem::offset_of!(Upload, stride) == 48);
    assert!(core::mem::offset_of!(Upload, source) == 52);
    assert!(core::mem::offset_of!(Upload, purpose) == 56);
    assert!(core::mem::size_of::<Submit>() == 64);
    assert!(core::mem::size_of::<Wait>() == 48);
    assert!(core::mem::size_of::<Readback>() == 64);
    assert!(core::mem::offset_of!(Readback, reason) == 44);
    assert!(core::mem::offset_of!(Readback, failed_submission) == 56);
    assert!(core::mem::size_of::<Present>() == 32);
    assert!(core::mem::offset_of!(Present, fence) == 8);
    assert!(core::mem::offset_of!(Present, answer) == 16);
    assert!(core::mem::offset_of!(Present, context) == 24);
    assert!(core::mem::size_of::<Counters>() == 256);
    assert!(core::mem::size_of::<TcArm>() == 24);
    assert!(core::mem::size_of::<TcFired>() == 16);
    assert!(core::mem::size_of::<TcStallExec>() == 16);
    assert!(core::mem::offset_of!(TcStallExec, pid) == 8);
};

/// Fixed parameterized drawing catalogue.
pub mod draw;

const _: () = {
    assert!(core::mem::size_of::<Modes>() == 256);
    assert!(core::mem::offset_of!(Modes, modes) == 32);
    assert!(core::mem::offset_of!(Modes, scanout_resource) == 64);
    assert!(core::mem::offset_of!(Modes, firmware_hash_now) == 112);
    assert!(core::mem::offset_of!(Modes, firmware_writes_after_handoff) == 120);
    assert!(core::mem::size_of::<SetMode>() == 16);
    assert!(core::mem::size_of::<ModeReport>() == 256);
};

pub mod heap_trace;
