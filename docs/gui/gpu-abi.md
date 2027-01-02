<!--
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

claim-lint:ok: Retained MIT license condition; source mapping in libs/gpu-abi/tests/gk208_contract.rs.
The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
-->
# Syscall 416: argument layouts, the BGL stream and its codes

`docs/gui/gpu.md` section 1.4 fixes syscall 416's ops, their errno rules and what each op does. This
document fixes what that section leaves to the implementation: each op's argument layout, the BGL
command stream `SUBMIT` carries, and the codes the kernel reports. It specifies the layouts alongside
the contract; the asynchronous catalogue warm-up amendment (ruling 33, #1725) is stated in both documents.
The single definition in code is the `gpu-abi` crate (`libs/gpu-abi`, from G1), which the kernel and
libbreenix share; the suite checks the layouts at the offsets given here. The stream and its check in that
crate are BreenGL's: `libs/gpu-abi/src/breengel` is a link to its files (`docs/gui/breengel.md` says where its
repository is). Only what Breenix alone has is written in the crate itself: `PROBE`, and a smaller limit for
one pixel.

Every structure is little-endian with the offsets shown. `len` must equal the structure's size;
reserved fields and output fields are zero on the way in (EINVAL otherwise) and the kernel writes
reserved fields zero. CAPS bytes 120–127 are capability origins on backend 6,
reserved zero on backends 4/5. `VERSION` takes no argument (`len` 0).

**EFAULT, as far as the kernel can guarantee it.** A fault reading the argument, or anything else the op
reads from the caller, returns EFAULT before the op has done anything. Results are written back after the
op acts, and the kernel cannot hold the caller's pages against the caller's own threads, so an EFAULT while
writing them reports that the results were not delivered, not that nothing happened: `CONTEXT_CREATE` and
`RESOURCE_CREATE` destroy the handle they made; a `SUBMIT` whose results cannot be written back has been sent
and completes like any other, and its fence is lost to the caller; `READBACK` is below.
This post-send exception also applies to window 414/19 COMPOSITE: output ranges are
preflighted, but a later concurrent unmap cannot undo GPU work. No successful composition
acknowledgement is delivered; DMA holds remain and the next frame repairs in full.

## Admission

The device is admitted when it has the capabilities required by the profile (`docs/gui/gpu.md` section 1.5,
item 8). Until it is, ops other than `VERSION` and `CAPS` return ENODEV before their argument is
decoded, and `CAPS` reports why. Ops the effort has not built yet (`MODES` and `SET_MODE`, until
G7) return ENOSYS, except that `SET_MODE` refuses a caller that is not the display owner with EPERM
before its argument is decoded. An op number above 13 is EINVAL.

Capability ids, in the order admission checks them (the first missing one is reported):

| Id | Name | VirGL evidence |
|---|---|---|
| 1 | `3d-feature` | `VIRTIO_GPU_F_VIRGL` negotiated |
| 2 | `capability-set` | a VIRGL or VIRGL2 capability set of at least `virgl_caps_v1`'s 308 bytes |
| 3, 4 | `b8g8r8a8-render`, `b8g8r8a8-sample` | the format's bit in the set's render and sampler masks |
| 5, 6 | `r8g8b8a8-render`, `r8g8b8a8-sample` | as above |
| 7 | `r8-sample` | the sampler mask |
| 8, 9 | `integer-ops`, `texel-fetch` | the set's shading-language level at least 130 (GLSL 1.30). The level is what the device offers its guest; a GLES-backed host reports it on the same scale |
| 10 | `region-copy` | a VirGL capability set: `RESOURCE_COPY_REGION` is a base command of the protocol the set describes, gated by no capability bit |
| 11 | `target-size` | a maximum 2D texture size of at least 2560 |

Test-control point 23 (`mask-capability`) is one-shot: the next admission decision, made by a `CAPS` query
or by any other op that admission gates, counts the capability its parameter names as absent, so that op
fails naming it (ENODEV, or `CAPS` status 2 with `missing` set), the point counts one firing and disarms.
The op after it sees the device's real capabilities without `DISARM_ALL`. A check that needs several ops
refused arms the point before each.

## Op arguments

**`CAPS` (512 bytes).**

| Offset | Field |
|---|---|
| 0 | `version: u32` (1), `size: u32` (512) |
| 8 | `status: u32`: 0 admitted, 1 no device, 2 missing capability, 3 device failed; `missing: u32` at 12, the capability id |
| 16 | `backend: u32` (4 VirGL, 5 SVGA3D DX, 6 native GK208B); `features: u32` at 20: bit 0 VirGL negotiated, bit 1 VERSION_1 negotiated, bit 8 SVGA3D DX context, bit 9 native classes discovered |
| 24 | `capset_id: u32`, `capset_version: u32`: virtual profile capset/version; backend 6 uses graphics class 0xA197 and version 0 |
| 32 | `capset_count: u32`; `capset_ids: [u32; 8]` at 36: the distinct discovered capset/class ids, ascending, zero after the count; native required list 0x927D, 0xA06F, 0xA0B5, 0xA197 | <!-- claim-lint:ok: Normative backend-6 row in docs/gui/gpu.md section 1.8; layout/constants check libs/gpu-abi/tests/gk208_contract.rs. -->
| 68 | `formats: [(format: u32, flags: u32); 3]`: B8G8R8A8 (0), R8G8B8A8 (1), R8 (2); flags bit 0 sampleable, bit 1 renderable |
| 92 | `profile: u32`: bit 0 integer operations, bit 1 integer texel fetch, bit 2 region copies, bit 3 `PAINTS` (the commands `PAINT` and `CLIP`, and the pipelines 16 and 17); `shading_level: u32` at 96 |
| 100 | `max_width: u32`, `max_height: u32`: the device's 2D maximum, capped at 16,384 |
| 108 | `catalogue_version: u32` (1); `pipelines: u32` at 112: bit `n` set when catalogue pipeline `n` is built |
| 116 | `scanout_count: u32` |
| 120 | `capability_origins: [u32; 2]`: backend 6 provenance bits, low word first; reserved zero on backends 4/5 |
| 128 | `renderer: [u8; 64]`: the capability set's renderer string or checked native chip identity, NUL-padded |
| 192 | `reason: [u8; 64]`: empty when admitted, else `missing <name>` or the failure, NUL-padded |
| 256 | `scanouts: [(enabled: u32, width: u32, height: u32, reserved: u32); 16]`, zero after the count |

**Backend 6 capability origins (CAPS v1).** No layout or version change is needed:
bytes 120–127 were reserved and can carry the eleven origins. Treat the two words
as a little-endian u64. Capability id `n` (1 through 11) occupies bits
`3*(n-1)` through `3*(n-1)+2`; bits 33–63 stay zero. Codes are **0 unprobed,
1 class table, 2 chip limit, 3 hardware read, 4 executable probe**; 5–7 are invalid.
The ABI's `Caps::capability_origin` decodes them; they describe how the associated
capability was established, not a replacement for its value. Backend 4/5 producers
keep these words zero and their existing admission rules. Native producers leave
an unsupported or not-yet-verified capability unprobed and refuse admission at
the first missing id. Mask-capability retains its one-shot missing-capability
behavior and must not manufacture a new hardware origin.

The backend-6 admission table is `gpu.md` section 1.6.4: id 1 hardware read;
id 2 class table; ids 3–10 executable probes; id 11 chip limit. Live scanout
metadata is hardware-read, with display status and EDID in the evidence bundle.
Discovered classes do not imply successful format or arithmetic probes. Backend 6
sets only feature bit 9, capset id 0xA197/version 0, the four ascending class ids,
and shading_level 0. Its documented maximum is 16,384 in each dimension; format,
profile and pipeline support is conditional on established native evidence.
Source symbols, pinned MIT links, and the distinction between source numbers and
Breenix allocations are in `gpu.md` section 1.8; licenses are retained here and in
`THIRD_PARTY_NOTICES`. The ABI declaration itself does not advertise admission.

Pipelines are numbered in the catalogue table's order (`docs/gui/gpu.md` section 1.3): `solid` 0,
`copy` 1, `copy_scaled` 2, `nearest_scaled` 3, `box_filter` 4, `over` 5, `over_straight` 6, `coverage` 7,
`coverage_spans` 8, `bitmap_text` 9, `line` 10, `circle_fill` 11, `circle_outline` 12, `rounded_rect` 13,
`gradient_v` 14, `triangle` 15, `coverage_over` 16, `solid_over` 17, and `probe_int` 30. 16 and 17 are there where the
profile has `PAINTS`. Formats: 0 B8G8R8A8, 1 R8G8B8A8, 2 R8 (record v2's
`format` uses the same numbers).

**`CONTEXT_CREATE` (32 bytes):** `handle: u64` out, `flags: u32`, `warmed: u32` out (the
number of fixed rendering-catalogue programs warmed at the time of the result, excluding `probe_int`),
16 reserved. EAGAIN past 8 contexts per process. Creation queues catalogue compilation and warm-up on the
GPU worker and returns without waiting for it; `warmed` is a progress snapshot, not the completion signal.
Flags 0 request the full rendering catalogue. `PREPARE` (bit 31) plus a nonempty mask in bits
0–15 requests preparation of just those pipelines; bare low bits, an empty explicit set, `probe_int`
and other unknown bits are EINVAL. The record layout is unchanged. Query `COUNTERS` with this
context's handle to observe completion of its preparation set (state 0); state 3 means the
context is live and still warming. Other pipelines remain available for on-demand drawing.
The programs of `PAINT`, of pipelines 16 and 17, and of a pipeline under a `CLIP` are no part of the catalogue: a context
makes each when a submission first needs it. On VirGL the first paint of each source took 14 to 26 ms in a context, the first
draw of pipeline 16 or 17 took 3 to 6 ms, and the first paint under eight clips up to 79 ms (`paints-probe first`, three contexts on
a busy Mac).
The profile-only `probe_int` family has one program per routine
(ruling 48); each is compiled and warmed on the first PROBE of that routine in that context.
That first-use cost is excluded from performance bounds. The watchdog and kill bounds still apply (`docs/gui/gpu.md` section 1.4.1).

<!-- claim-lint:ok: Normative G6 interface requirement from docs/gui/gpu.md section 1.16, not a measured result. -->
**Handles.** `CONTEXT_CREATE` and `RESOURCE_CREATE` return handles private to the process: a value
another process holds names nothing here. A handle's top byte is neither 0x00 nor 0xFF, so no handle has
the form of a user, kernel or physical address. No op writes back a kernel or device address: each output
is a handle, a context fence, a device id below 2³² (record v2's `context` and `resource`), a count, a
size, a serial, a generation, a status, an answer or a reason, a capability value, a string, or bytes of
the caller's own pixels. G7 additionally reports the current scanout's pixels to its display owner
and the firmware write count and diagnostic FNV memory fingerprints defined in the G7 display interface.

<!-- claim-lint:ok: Normative G6 interface requirement from docs/gui/gpu.md section 1.16, not a measured result. -->
**Reclamation.** The exit of a process's last thread, normal or by a signal, drops every handle the
process holds, as `CONTEXT_DESTROY` and `RESOURCE_DESTROY` of each would; a successful exec does the same
before the new image runs. The global counters below return to their earlier values within 250 ms of the
parent reaping a process that had no work outstanding (`docs/gui/gpu.md` section 1.16). Dropping a handle cancels nothing: the device context goes when its work
has completed, and a resource when its hold set is empty (`docs/gui/gpu.md` section 1.4.1).

**`CONTEXT_DESTROY`, `RESOURCE_DESTROY` (16 bytes):** `handle: u64`, 8 reserved. EINVAL for a handle the
process does not hold. After the final hold ends, resource backing remains allocated and
charged until the device answers its asynchronous unref (or a confirmed reset ends access).
`textures/destroy-deferred` waits at most one second for that release, then requires the
original exact charge (ruling 49).

**`RESOURCE_CREATE` (48 bytes):** `kind: u32` (1 target, 2 texture, 3 buffer), `format: u32`, `width:
u32`, `height: u32`, `size: u64` (bytes, buffers only), `handle: u64` out, `flags: u32` at 32,
12 reserved. `flags` bit 0 is scanout; all other bits must be zero (EINVAL otherwise). The scanout flag
is valid only for targets (EINVAL for textures or buffers). Scanout targets are declared at creation:
only targets created with this flag get the device's `SCANOUT` bind, and `PRESENT` refuses a target
created without it with EINVAL. Targets are B8G8R8A8 or R8G8B8A8; textures add R8; sides are 1 to
`max_width`. Buffers are 1 byte to 128 MiB.
ENOMEM past 256 MiB of guest backing per process, or 12 screens if they are larger; EMFILE past 256 resource handles. A new resource is
attached to every context of the process, and a new context to every resource.
Every texel of a new target or texture is 0. The kernel writes that, on every backend, before the call
returns the handle, and does not rely on what the device hands out: native backend 6 fills it on the copy
engine, and backends 4 and 5 upload its zeroed backing. The kernel never gives a resource that one handle
named to another handle, so each is made once and emptied once. A window's buffers are drawn opaque black
when they are made. On backend 4, emptying a new target takes 0.3 ms for 64×64 pixels, 1.0 ms for 700×700,
1.5 ms for 1280×800, and 5.1 ms for 2560×1600, each the middle of 60 alternating pairs in an ARM64 guest.

**`UPLOAD` (64 bytes):** `context: u64`, `resource: u64`, `x, y, width, height: u32` at 16, `pixels: u64`
(address) at 32, `pixels_len: u64` at 40, `stride: u32` at 48, `source: u32` at 52, `purpose: u32` at 56,
4 reserved. Copies a rectangle of the caller's pixels into a texture, or a range of bytes into a buffer,
and makes it visible to the submissions sent after the call returns.

- `context` is one of the caller's contexts (EINVAL otherwise) and must be live (EIO otherwise); the
  upload's transfer is sent in it and its bytes are counted to it and to the process. `resource` is a
  texture or buffer the caller holds; a target, or any other handle, is EINVAL.
- `source` is the layout of the caller's pixels: 0 B8G8R8A8 (bytes B, G, R, A), 1 R8G8B8A8 (R, G, B, A),
  2 R8 (one byte), 3 B8G8R8 (B, G, R) and 4 R8G8B8 (R, G, B). A B8G8R8A8 or R8G8B8A8 texture takes
  sources 0, 1, 3 and 4, converted channel by channel into the texture's format, with alpha 255 for a
  3-byte source; an R8 texture and a buffer take source 2 only. Any other pairing is EINVAL.
- For a buffer, `x` is the first byte, `width` the number of bytes, `y` 0 and `height` 1.
- `width` and `height` are at least 1. The rectangle `[x, x + width) × [y, y + height)` is clipped to the
  resource: pixel `(i, j)` of the source, at `pixels + j × stride + i × bpp` (`bpp` the source's bytes per
  pixel), lands at `(x + i, y + j)`, and pixels that land outside the resource are neither read nor
  written, so no row is written past its end. A rectangle whose clipped part is empty is EINVAL.
  With the clipped size `cw × ch`, `stride` must be at least `cw × bpp` and `pixels_len` at least
  `(ch − 1) × stride + cw × bpp` (EINVAL otherwise).
- `purpose` is 1 `Image` or 2 `Fixture` (`docs/gui/gpu.md` section 2.4; EINVAL otherwise). `COUNTERS`
  adds the source bytes read, `cw × ch × bpp`, to the purpose's upload bytes.
- The source rows are read before anything is sent: an unmapped or unreadable source returns EFAULT before
  anything is sent, written or counted.
- Temporary upload staging uses guest-backing frames, charged like `READBACK` staging to the process's
  256 MiB guest-backing quota and `RLIMIT_AS`. `UPLOAD` returns ENOMEM if staging cannot be allocated or
  charged, before device work is sent or the resource is changed. `COUNTERS.resource_bytes` includes
  this staging while held; the charge is released when the staging is freed.
- An upload waits for a readback or upload of the same resource in progress, and for the submissions of the
  caller's other contexts that name the resource to complete. It does not wait for submissions of its own
  context: the device executes one context's commands in the order they were sent (which
  `textures/immutable-while-pinned` checks), so a submission sent before the upload samples the texture as it
  was before, and one sent after it returns sees it.
- On VirGL a texture upload writes the clipped rows into the texture's backing at its 256-byte-aligned
  pitch (`docs/gui/gpu.md` section 1.3) and sends one fenced `TRANSFER_TO_HOST_3D` of the clipped box in
  `context`, a synchronous device wait under the watchdog. A buffer upload is a copy into the buffer's
  backing, which `SUBMIT` snapshots (`docs/gui/gpu.md` section 1.4.1).
- A completed texture upload advances the texture's generation. The device answering the transfer with an
  error, the watchdog ending it or a reset decided while it was outstanding returns EIO and leaves the
  texture invalid, as a failed submission leaves its targets: sampling it is refused and reading it back
  returns EIO target-invalid, naming the upload, until an upload of the whole texture completes OK.
- A signal interrupting an upload wait returns EINTR, and a kill ends the caller within 250 ms. If the
  upload request has been sent, EINTR leaves its texture invalid with the same sampling refusal,
  readback error and whole-upload recovery as EIO above. Interruption before the request is sent leaves
  the resource unchanged. Returning EINTR does not cancel device work or release its holds: device-access
  holds last until the fence is published and actual device completion or a successfully confirmed reset
  has ended device access (`docs/gui/gpu.md` section 1.4.1).

**`SUBMIT` (64 bytes):** `context: u64`, `stream: u64` (address), `length: u64` (bytes, a multiple of
4, 1 to 80 MiB), `fence: u64` out, `error_index: u32` out, `error: u32` out, `estimate: u64` out, 16
reserved. Each buffer range the stream names is copied once, before validation, and validation and
translation read only that copy (`docs/gui/gpu.md` section 1.4.1). A refused stream returns EINVAL, or
EDQUOT for the work cap, with the failing command's index and its code written back.
Validation scratch allocation is fallible: exhaustion returns ENOMEM with error code 22. The submission's
private copies (the stream copy, the buffer snapshot and the translated device chunks) and the device
vertex storage it creates are charged to the process's 256 MiB GPU memory quota and `RLIMIT_AS` while they
are held; `COUNTERS.copy_bytes` reports them. The stream copy and the snapshot are released when the
call returns; the chunks are released when the device has returned the submission's requests or a
confirmed reset has ended them. A VirGL context keeps one reusable vertex arena, retained until
replacement or destruction, with submission holds through completion. It holds four submissions (the
in-flight limit) of the largest recent size, page-rounded with a 64 KiB minimum, and is replaced when a
larger submission arrives or after 16 consecutive submissions that each use under a quarter of it. When
in-flight submissions hold its space, `SUBMIT` waits for one to retire (EINTR on a signal). A submission
gets page-rounded vertex storage of its own, released when it retires, only when growing the arena would
exceed the quota. SVGA vertex storage is per submission. A charge
that cannot be made returns ENOMEM with error code 22 at index 0
before anything is sent. A context that is not
live (quarantined or reset) returns ESTALE. With four submissions in flight the call waits for one to
complete; a signal ends that wait with EINTR, and a kill within 250 ms. A warming context accepts
submissions: a draw waits only for its own pipeline if that pipeline is still warming, without a
catalogue-wide barrier or a wait for unrelated pipelines. The same watchdog and kill bounds apply to
this wait. Work-estimate weights, case deadlines and `WAIT`/fence semantics are unchanged (ruling 33,
#1725).

**`WAIT` (48 bytes):** `context: u64`, `fence: u64`, `timeout_ns: u64` (0 polls), `status: u32` out,
`answer: u32` out, 16 reserved. Returns 0 when the fence completed OK; EIO with `status` and `answer`
written back when it completed otherwise; ETIMEDOUT at the timeout; EINTR on a signal. A fence names its
context: `fence` is `ns << 32 | n` for the context's `n`th fenced operation, a `SUBMIT` or a `PRESENT`
(below), and a fence of another context, or one the context never issued, is EINVAL. A fence is
complete only when every earlier fence of its context is.

| `status` | Meaning |
|---|---|
| 0 OK | the device completed the submission |
| 1 DEVICE_ERROR | the device answered with an error; `answer` is its virtual response type or backend-6 tagged native fault. Two consecutive DEVICE_ERROR completions on one context quarantine that context only (`COUNTERS` state 1); the device is not reset |
| 2 DEVICE_HUNG | the watchdog found it outstanding 2 s after it was sent and quarantined its context |
| 3 DEVICE_RESET | the device was reset with it outstanding; resets happen only for a device fault or the watchdog's conditions (`docs/gui/gpu.md` section 1.4.1) |
| 4 FENCE_MISMATCH | the device's answer carried another submission's fence |

These statuses describe the caller-visible result, not permission to release DMA backing. In particular,
DEVICE_HUNG and DEVICE_RESET do not themselves prove that device access has ended. Backing remains held
until actual device completion or a successfully confirmed reset supplies that proof; a failed reset
leaves it held, including after a timeout, kill or EIO return (section 1.4.1 of `docs/gui/gpu.md`).

### A lost context

A context that the watchdog gave up, that had two device errors in a row, or that a device reset took
is gone for good. `SUBMIT`, `UPLOAD`, and `PRESENT` in it, and the compositor's `COMPOSITE_SNAPSHOT` and
`COMPOSITE`, return **ESTALE** (116). `WAIT` still reports each of its fences, with EIO and a `status` of
DEVICE_HUNG or DEVICE_RESET. The process makes a new context with `CONTEXT_CREATE`. A target or a texture
belongs to the process, so it can be used in the new context, but what the lost work was writing has to be
drawn or uploaded again, and after a device reset everything has. EIO is a failure of one call: the same
call in the same context can succeed.

The libraries do this for their programs. libgfx makes the next draw in a new context and rasterizes its
glyphs again. A Breengel `Window` that lost a frame pauses, 16 ms at first and up to a second when more
frames are lost, and then sends a `ResizeRequested` event with the size it has. The program calls
`apply_resize` and draws all of the window, as it does for any resize. `breengel::pace::Pace` is that pause
for a program with a loop of its own.

The virtual panel retains 1280x800 scale 1 and 2560x1600 scale 2. Native
GK208 modes come from EDID at scale 1, followed by exactly twice the preferred
mode at scale 2. The preferred native mode remains index 1 and the kernel default;
other native timings scan out 1:1, while scale 2 uses the preferred timing at 2:1.
The first pair and diagnostic field offsets are unchanged. Consumers enumerate
`count` using `Modes::mode_list()` and use `current_mode()` for the active entry.

<!-- claim-lint:ok: Normative catch-up interface requirements, rulings 47 and 50 (#1814), not measured results. -->
**`READBACK` (64 bytes):** `target: u64`, `x, y, width, height: u32`, `pixels: u64` (address),
`pixels_len: u64`, `stride: u32`, `reason: u32` out at 44, `record: u64` (address of 1,024 bytes),
`failed_submission: u64` out at 56. Waits for the accepted submissions that write the target, then reads
the rectangle as canonical BGRA rows at `stride` with record v2 (`docs/gui/gpu.md` section 1.8).
`target` names a target or a texture. An R8 texture reads back one byte per pixel, so its rows are `width`
bytes (record `canonical` 1); the other formats read back as canonical BGRA, four bytes per pixel
(`canonical` 0). A texture's record describes its last completed upload in the fields that describe a
target's last submission: `context` is the upload's device context, `render_serial` its serial (numbered as
a submission's), `render_fence` the fence its transfer carried, `render_status` the device's answer and
`render_kind` `TRANSFER_TO_HOST_3D` (0x0205) on backend 4 or `UPDATE_GB_SURFACE` (1102)
on backend 5 or A0B5 `TRANSFER_RELEASE` (0xA0B50300) on backend 6; they are 0 before its first upload. Successful statuses and readback/copy identities
use the backend-specific values in `gpu.md` section 1.8 (ruling 47); they must never be
normalized to another backend's values.
Temporary whole-rectangle staging uses guest-backing frames, charged to the process's 256 MiB
guest-backing quota and `RLIMIT_AS`. `READBACK` may fail with ENOMEM when staging cannot be charged to
the process's guest-backing quota or `RLIMIT_AS`. `COUNTERS.resource_bytes` includes the staging while
it is held; the charge is released when the staging is freed. An EIO writes its reason to `reason`,
and only that reason:

| `reason` | Name | Meaning |
|---|---|---|
| 0 | none | the call did not return EIO |
| 1 | unwritten | the two complementary-poison observations differ (`unwritten` in the record is the count). This is how an omitted transfer (point 19), a transfer naming another resource (point 21) and a transfer in a context the device disabled (`docs/gui/gpu.md` section 1.4.1) show |
| 2 | fence-mismatch | a transfer's answer lacks the fence flag or echoes another fence, or a recorded fence belongs to another submission |
| 3 | resource-mismatch | an observation claiming the scanout (record `flags` bit 0 set) names a resource that differs from the device's confirmed scanout binding. An offscreen observation (bit 0 clear) does not require its resource to match the scanout. The transfer answer carries no resource identity, so a transfer the device took from another resource is never reported this way; it is reason 1 |
| 4 | target-invalid | the target is invalid (`docs/gui/gpu.md` section 1.4.1); `failed_submission` is the serial of the submission that invalidated it, numbered as the record's `render_serial` |
| 5 | device-error | the device answered a readback transfer with an error |
| 6 | device-hung | the watchdog ended a transfer the device had not answered 2 s after it was sent; its context is quarantined, as for a submission |
| 7 | device-reset | a device reset was decided while a transfer was outstanding, whether the reset then completed or failed; a failed reset leaves the target's backing held (`docs/gui/gpu.md` section 1.4.1) |
| 8 | target-lost | the target was lost to an earlier device reset; the process must create it again |
| 9 | target-dropped | the target's handle was destroyed (by another thread, or by the process's exit) while the readback waited for its writers |
| 10 | binding-unknown | the target may be the scanout, and a `PRESENT` that binds it or replaces it was sent and has not completed, or failed, so the kernel does not know what the scanout shows; a later completed `PRESENT` or a confirmed reset makes the binding known again |

`failed_submission` is zero for every other reason. Both output fields are zero on input.

B13 assigns the composite extensions without changing reasons 1–10:

| `reason` | Name | Meaning |
|---|---|---|
| 11 | composite-overflow | More than 16 windows in the observed composite: EIO, no partial pixels or record; composition and COMPOSITE_RECORD have no such limit |
| 12 | window-render-not-ready | A provenance entry's render was not complete OK before sampling was sent; retrospective EIO, prevented by correct admission. Pending admission is EAGAIN; an already-failed source at admission is EIO/12 with genuine status/answer |

EFAULT is atomic only as far as the kernel can guarantee it. Before sending any device work, `READBACK`
checks that every page of its argument, of its record and of its pixel rows at `stride` is mapped and
writable by the caller; a failure there returns EFAULT with nothing sent, no observation serial used, and
nothing written or counted. The kernel cannot hold those pages against the caller's own threads: if one is
unmapped or made read-only after that check, the call returns EFAULT, the readback is not counted, and the
contents of the three output ranges are unspecified, except that every byte the kernel wrote to the pixels
belongs to an observation that passed both poisons.

## G7 display interface

`CURRENT_MODE` (op 14) takes a 16-byte `Mode` record initialized to 0 and returns
the current physical `width`, `height`, UI `scale` and `reserved=0`, each u32.
It samples the current mode under the display lock without reading firmware memory
or waiting for scanout restoration. Nonzero input or an incorrect size is EINVAL;
normal GPU admission and user-pointer validation apply. Surface construction uses
this geometry query so allocating a small target does not scan the firmware
framebuffer. `MODES` retains its complete diagnostic sampling below.

<!-- claim-lint:ok: Proposed G7 interface requirements implementing gpu.md section 1.7, not measured results. -->
`MODES` takes a 256-byte output record, initially zero. Fields are little-endian:

| Offset | Field |
|---|---|
| 0 | `version: u32` (1), `size: u32` (256) |
| 8 | `count: u32` (up to 10), `current: u32` (mode index, initially 1) |
| 16 | `max_width: u32`, `max_height: u32`, from CAPS |
| 24 | `owner_depth: u32` (0 to 4, excluding the kernel), `binding_known: u32` |
| 32 | First two 16-byte modes: `width, height, scale, reserved: u32` |
| 64 | `scanout_resource: u64`, the completed binding's device resource id, or 0 |
| 72 | `console_resource: u64`, the device resource id of the kernel's screen (the screen console's scanout target, ruling F25), or 0 before creation |
| 80 | `console_draws: u64`, completed presents of the kernel's screen |
| 88 | `console_fixture_bytes: u64`, font-table bytes transferred to the GPU console's atlas (the panic screen's) |
| 96 | `handoff: u64`, 1 after the first completed present of the kernel's screen, else 0 |
| 104 | `firmware_hash_at_handoff: u64`, `firmware_hash_now: u64` at 112 |
| 120 | `firmware_writes_after_handoff: u64` |
| 128 | Up to eight additional 16-byte modes; unused entries contain 0 |

The virtual panel retains 1280x800 scale 1 and 2560x1600 scale 2. Native
GK208 modes come from EDID at scale 1, followed by exactly twice the preferred
mode at scale 2. The preferred native mode remains index 1 and the kernel default;
other native timings scan out 1:1, while scale 2 uses the preferred timing at 2:1.
The first pair and diagnostic field offsets are unchanged. Consumers enumerate
`count` using `Modes::mode_list()` and use `current_mode()` for the active entry.

<!-- claim-lint:ok: Normative catch-up interface requirements, rulings 47 and 50 (#1814), not measured results. -->
`firmware_writes_after_handoff` is a device-wide, monotonic, saturating count of kernel
write operations to the firmware framebuffer after `handoff` first becomes 1. Count each
pixel store, bulk fill or copy operation that writes any byte of that framebuffer, from
any kernel writer (console, restore, panic or legacy framebuffer service); a write counts
even when it stores the existing value. Reset it only at boot, never at MODES, ownership
changes or mode changes. It is 0 before handoff and must remain 0 afterward. The counter
tracks actual writes, not attempted calls that perform no store, a drawing-policy flag or
framebuffer contents. Device DMA and userspace stores are not kernel writes.
`present/firmware-handoff` checks this counter before and after restoring the kernel's screen
on every backend (ruling 50). A framebuffer-interface owner's pane is presented through its own retained scanout
target (`gpu.md` section 1.7), so it writes no firmware memory either.

The hashes remain diagnostic FNV-1a over the actual firmware framebuffer bytes (offset
basis 14695981039346656037, multiplier 1099511628211), sampled at handoff and at MODES.
Device writes can change these bytes, so equality is not the kernel non-interference check.

<!-- claim-lint:ok: Proposed G7 requirements implementing gpu.md sections 1.7 and 1.8. -->
`SET_MODE` takes 16 bytes: `index: u32`, three reserved u32s, zero on input. An index other
than 0 or 1 is EINVAL. Ownership is checked before argument validation: a non-owner
gets EPERM even with malformed arguments. The owner's SET_MODE(NULL, 0) returns EINVAL.
An owner may instead pass a 256-byte `ModeReport`: input index at offset 0 and
all other bytes zero. On refusal it returns the specific negated errno and copies
out errno (i64 at 16), phase (u32 at 24), reason length (u32 at 28), phase duration
in monotonic nanoseconds (u64 at 32), pending resource plus one (u64 at 40), GET,
PUT and notifier (u32 at 48, 52 and 56), reserved zero at 60, and a bounded UTF-8
static reason at 64..256. For shared transitions pending is the outstanding count
and the unavailable native register fields are `u32::MAX`. Phases are validation,
shared-transition, drain-flip, raster, raster-get, raster-notifier, raster-latch
and record (1..8). Native state is captured before failure cleanup; output and
the GPU refusal log follow release of the shared transition and native session.
The 16-byte form keeps its original layout and returns the same errno.

The selection belongs to the current owner and is restored with that owner. SET_MODE does
not resize existing resources: subsequent full-screen targets use the selected dimensions;
small diagnostic targets accepted since G2 remain legal. The suite shows them by copying on the GPU
at origin (0,0) into a display-sized scanout (ruling 53, #1956); it never binds a target wider or taller
than the display. The source record keeps its dimensions and actual resource id, with scanout bit clear
when composed; READBACK(0) reports the actual display-sized scanout, whose resource id differs from the
source's, and whose present fence and source pixels at that origin are checked separately. SET_MODE itself neither
reinterprets nor destroys a previously drawn target.

<!-- claim-lint:ok: Proposed G7 requirements implementing the ownership stack in gpu.md section 1.7. -->
Syscalls 502 and 503 retain their argument-free interface. TAKE_DISPLAY of the current owner
is idempotent; taking again as an owner already lower in the stack is a cycle and returns
EBUSY. Direct take-over requires uid 0. A new owner pushes, up to four userspace owners; a
fifth returns EBUSY without a change. GIVE_DISPLAY from anyone other than the current owner returns
EPERM. Giving back pops, restores the previous owner's mode and last presented target, and
waits for that restore's device flush. Giving back the last user owner presents the kernel's
screen, which the screen console then redraws. Exit or exec removes that owner's entry; removing the top restores the
previous live owner, or the kernel. Saved targets retain their backing independently of
userspace handles until their stack entry is replaced or removed.

<!-- claim-lint:ok: Proposed G7 observation requirements implementing gpu.md sections 1.7 and 1.8. -->
READBACK with target 0 means the current scanout, available only to the current display
owner while its terminal is in the foreground. A suspended owner gets EPERM
for target 0 before device observation; its pixel and record outputs remain unchanged.
A live process that is not the current owner gets EPERM for target 0. When a child
owner exits, the previous live parent owner is restored and can read back target 0.
It uses the completed binding's actual resource and rendering context, including the
kernel console's; no foreign resource handle is exposed. Unknown binding returns EIO,
reason 10. Its record has target 0 and the actual device resource id; its pixels pass the
same two-poison observation as an ordinary target. This allows a new owner to observe the
screen left by its predecessor before presenting its own frame. Explicit foreign handles
remain EINVAL. The kernel's screen is the screen console's frame (`docs/console/contract.md`),
which the console reads back itself through `/proc/console/check`. The GPU console, the panic
path's (section 1.7.1 of `gpu.md`), uses the console font's 16 px coverage table through
bitmap_text, with a fixed header `Breenix GPU console` at physical (16,16), scale 1,
foreground BGRA 0xFFE8EDF2 over background 0xFF181512.

<!-- claim-lint:ok: Proposed G7 fault requirements implementing points 25 and 26 in gpu.md section 1.8. -->
Point 25, skip-present-flush, matches the target handle (0 for any). It sends SET_SCANOUT
but omits RESOURCE_FLUSH. PRESENT returns EIO with answer 0 and fence 0: no flush completion
is invented, the binding stays unknown, and scanout readback returns reason 10 until a
later completed present. Point 26, wrong-scanout, binds the first-created other live scanout
target of the process, then flushes that actual resource. With none it stays armed. PRESENT
returns its normal fence, but MODES and READBACK target 0 identify the resource actually
named by the binding command, and an observation of the requested target has scanout bit 0
clear. Detection compares the observed binding and pixels with the intended target; it
never consults the armed fault to decide what was displayed.

**`PRESENT` (32 bytes):** `target: u64`, `fence: u64` out at 8, `answer: u32` out at 16, 4 reserved,
`context: u64` at 24. Display owner only (EPERM otherwise). `context` is one of the caller's contexts
(EINVAL otherwise) and must be live (EIO otherwise); the bind and flush are sent in it. Waits for every
accepted submission that writes the target. `PRESENT` of a never-written target (no completed write
after that wait) is refused with EINVAL, and a target created without `RESOURCE_CREATE`'s scanout flag
is refused with EINVAL. An invalid or lost target is refused with EIO. Otherwise it binds the whole
target to scanout 0 and flushes it, and returns once the flush is answered, with `answer` the flush's
response. `fence` is a context fence of `context` (`ns << 32 | n`, numbered in sequence with its
`SUBMIT`s, above), so `WAIT` on that context accepts it and reports the flush's outcome; it is never a raw
device-wide fence number. Record v2 offset 184 carries the same context fence when the observed target is
the scanout. The binding holds the target's resource until a later binding's flush completes or a
confirmed reset ends device access (`docs/gui/gpu.md` section 1.4.1). G2 builds this single-target
operation; G7 adds modes, flipping and the ownership stack.

<!-- claim-lint:ok: Normative suspended PRESENT contract for #2296 and coordinator ruling B42. -->
When the display owner's terminal is in the background, PRESENT validates and waits
for its target's rendering normally, then succeeds without binding or flushing it.
Its output fence and answer are both zero: no device presentation occurred and there
is no fence to WAIT on. The latest such target is retained for restoration when the
terminal returns to the foreground. Window COMPOSITE uses the same present policy;
its render fence remains real and its present_fence and answer are zero while suspended.
BGL treats the zero PRESENT fence as already complete, without issuing WAIT.

**`COUNTERS` (256 bytes):** `context: u64` in (0 for the calling process), then `u64`s: submissions 8,
draws 16, instances 24, fragment area 32, work estimate 40, image upload bytes 48, fixture upload bytes 56
(the source bytes `UPLOAD` read, by purpose),
readbacks 64, ring waits 72 (submissions that waited because four were in flight), device errors 80,
state 88 (a context's: 0 live with catalogue warm-up complete, 1 quarantined, 2 reset,
3 live with catalogue warm-up in progress), contexts 96 (the process's live handles),
device contexts 104 (the process's device contexts not yet destroyed, including destroyed handles whose
work is outstanding), resources 112, resource bytes 120 (`resource_bytes`: guest backing held,
including temporary `UPLOAD` and `READBACK` staging charged to the process), warmed 128, copy bytes 136
(`copy_bytes`: `SUBMIT`'s private copies, device vertex storage charged to the process while held, plus B13 scene-snapshot metadata charged to the compositor; the GPU memory quota limits `resource_bytes` and `copy_bytes` together); reserved to 256.
For a context, `warmed` counts programs whose warm-up completed, including each `probe_int` routine after its first
PROBE; it is not the completion signal for the rendering catalogue. For the process (context 0), `warmed` counts
its live contexts that would report state 0, those it holds for its windows included, so `warmed` equal to
`contexts` means each context of the process is live with its catalogue warmed. A query with a nonzero context handle
reports that context's warm-up state without waiting for warm-up. State 0 is reported only once its
fixed rendering catalogue has warmed; state 3 permits the same operations as state 0, with the
per-pipeline draw wait described above. A warm-up failure follows the existing quarantine/reset rules
and does not report completion. `performance/first-draw-latency` measures a draw issued after the context
reports state 0; its 10 ms bound and work-estimate weights are unchanged. Ruling 52 moves only the start
of `textures/upload-visibility`'s 10 s window until its contexts report state 0;
other case deadlines are unchanged.
A clear counts as one draw of one instance covering the target.

## Native observation row (backend 6)

ObservationRecord remains v2, 1,024 bytes with the section-1.8 offsets. Native
boundary is 5: GPU device memory plus display status, with external light outside
observation. Successful native status is **0x60000000**, a Breenix evidence tag
requiring matched engine release/latch and no relevant engine faults, never a
virtual reply. Kinds are class-qualified `(class << 16) | completion_method`: <!-- claim-lint:ok: Normative backend-6 row in docs/gui/gpu.md section 1.8; layout/constants check libs/gpu-abi/tests/gk208_contract.rs. -->

| Operation / record field | Native kind | Required native evidence |
|---|---|---|
| Draw / render_kind | 0xA1971B0C | A197 SET_REPORT_SEMAPHORE_D RELEASE after preceding writes, pipeline ALL | <!-- claim-lint:ok: Normative backend-6 row in docs/gui/gpu.md section 1.8; layout/constants check libs/gpu-abi/tests/gk208_contract.rs. -->
| Upload / render_kind | 0xA0B50300 | A0B5 LAUNCH_DMA transfer and engine semaphore release |
| Readback / readback_kind | 0xA0B50300 | CE release after actual resource-to-pinned-system transfer, twice under complementary poisons |
| Copy / copy_kind | 0xA0B50300 | The actual CE copy into readback staging; copy_status uses native success |
| Present / implicit kind | 0x927D0080 | EVO UPDATE notifier and confirmed active latch/counter progress; present_status uses native success |

These three class namespaces, success and fault tags are disjoint from VirGL and
SVGA values. `readback_surface` and `readback_mob` are 0, since they are VMware
identities. PRESENT already carries its context fence and status; its EVO kind is
implicit in backend 6, so no record field is added. Context/resource identities
refer to the actual native objects without exposing addresses. Fresh context
incarnation/fence namespaces after reset reject stale epochs. The evidence bundle
maps ids, generation, observation serial and context fences to channel/instance,
native sequence and reset epoch. Preserve atomic pixels/metadata, binding pins,
both poisons, zero unwritten bytes and genuine fences. The full source/encoding
and forced-fault rules are in `gpu.md` section 1.8; a tag alone is not completion. <!-- claim-lint:ok: Normative backend-6 row in docs/gui/gpu.md section 1.8; layout/constants check libs/gpu-abi/tests/gk208_contract.rs. -->

## Terminal panic boundary

<!-- claim-lint:ok: Normative post-handoff terminal requirements from gpu.md section 1.7.1 (#1749); not measured results. -->
A kernel panic or fatal EL1 fault after GPU handoff latches the terminal display
path defined in `gpu.md` section 1.7.1. It stops normal GPU producers and preserves
outstanding DMA backing; syscall 416 and the display ownership stack do not offer
recovery from that state. It introduces no ABI field or operation. Serial remains
the panic record if preparation is unavailable, the 100 ms producer drain expires,
or device work cannot finish within the shared 2 s deadline. The firmware write
count must remain zero after handoff even on that failure path. Intentional CPU
parking in terminal mode must not produce a later soft-lockup capture; ordinary
lockup detection before the fatal stop remains required.

## The BGL command stream

32-bit little-endian words. Each command starts with its code and its length in words, counting both;
its index is its position in the stream.

| Code | Command | Words |
|---|---|---|
| 1 | `BEGIN` | `1, 4, target_lo, target_hi`: later commands draw into this target |
| 2 | `CLEAR` | `2, 3, colour`: every pixel of the current target becomes `colour` |
| 3 | `DRAW` | `3, 5 + 4n, pipeline, colour, n`, then `n` rectangles `x0, y0, x1, y1` (signed 32-bit, half-open) |
| 4 | `DRAW_BUFFER` | `4, 8, pipeline, colour, buffer_lo, buffer_hi, offset, n`: `n` rectangles read from a buffer, 16 bytes each from `offset` |
| 5 | `COPY` | `5, 12, source_lo, source_hi, sx, sy, w, h, destination_lo, destination_hi, dx, dy`: a GPU region copy of the source rectangle `[sx, sx + w) × [sy, sy + h)` to the point `(dx, dy)` of the destination (unsigned) |
| 6 | `DRAW_SAMPLED` | `6, 6 + 6n, pipeline, texture_lo, texture_hi, n`, then `n` instances `x0, y0, x1, y1, sx, sy` (signed 32-bit): each half-open rectangle of the current target drawn from the texture, pixel `(x, y)` reading texel `(sx + x − x0, sy + y − y0)` |
| 7 | `PROBE` | `7, 24, routine, word, x0, y0, x1, y1, a0, …, a15`: draw one rectangle using `probe_int`; the sixteen input words are integer bit patterns |
| 8 | `SCISSOR` | `8, 6, x0, y0, x1, y1`: intersect later draws with this half-open rectangle, until another SCISSOR or BEGIN; BEGIN restores the whole target |
| 9 | `DRAW_PIPELINE` | [G5 parameterized draws](#g5-parameterized-draws) |
| 10 | `PAINT` | one shape with a color, a gradient, a picture, a shadow, or a blur ([Paints and clips](#paints-and-clips)); `COMPOSITE` refuses it |
| 11 | `CLIP` | up to 8 boxes with round corners, whose coverage holds for what is drawn until the next `CLIP` or BEGIN; `COMPOSITE` refuses it |

<!-- claim-lint:ok: Proposed interface requirements implementing docs/gui/gpu.md section 1.5. -->
G4 defines PROBE and SCISSOR before their implementation. PROBE needs a current target and
an ordered rectangle, like DRAW. It emits one instance; its area is the rectangle intersected with
the target and scissor. It writes the selected result word as canonical BGRA bytes, least significant
byte first, using integer byte extraction and the final `k / 255` conversion. No result is computed
on the CPU. Inputs not used by a routine must be zero; word selects one of the result words below.
An unknown routine, an out-of-range word selector, an operand outside its stated input domain, or a nonzero unused input returns EINVAL, code 18.
The PROBE work estimate is 65,536 steps per pixel, a conservative budget for the fixed arithmetic
program including its 96 division iterations. SCISSOR itself counts no draw and no instance.
SCISSOR needs a current target, refuses inverted rectangles (code 6), and clips CLEAR as well as
DRAW, DRAW_BUFFER, DRAW_SAMPLED and PROBE. COPY remains independent of drawing state.

<!-- claim-lint:ok: Numerical requirements from docs/gui/gpu.md section 1.5. -->

| Routine | Inputs | Result words, least significant first |
|---|---|---|
| 0 add, 1 subtract, 2 multiply | a0, a1 | wrapping 32-bit result |
| 3 shift left, 4 shift right, 5 arithmetic shift right | a0, a1 (0–31) | shifted word; arithmetic shift interprets a0 as i32 |
| 6 signed less, 7 unsigned less | a0, a1 | 1 when less, otherwise 0 |
| 8 div255 | a0 (0–65,025) | floor((a0 + 127) / 255) |
| 9 multiply two words | a0, a1 | exact unsigned 64-bit product (2 words) |
| 10 multiply three words | a0, a1 (one u64), a2 (u32) | exact unsigned 96-bit product (3 words) |
| 11 divide three words | a0–a2 dividend, a3–a5 nonzero divisor | unsigned quotient (words 0–2), remainder (3–5), restoring division in exactly 96 iterations |
| 12 binary32 add, 13 subtract, 14 multiply | a0, a1 | IEEE-754 binary32 result bits, round to nearest, ties to even |
| 15 binary32 truncate | a0 | signed i32, toward 0; only finite inputs whose truncated value fits i32 |
| 16 binary32 ceil | a0 | binary32 bits of the least integral value not below the input |
| 17 binary32 less | a0, a1 | 1 when less, otherwise 0 |
| 18 fragment x, 19 fragment y | no inputs | floor of the fragment's window coordinate |
| 20 circle fill, 21 circle outline | a0,a1 pixel; a2,a3 centre; a4 radius | membership, 0 or 1, in §5.4 or §5.5's pixel set |
| 22 rounded rectangle | a0,a1 pixel; a2,a3 origin; a4,a5 width,height; a6 radius | membership in §5.6's pixel set |
| 23 triangle | a0,a1 pixel; a2–a7 three integer vertices | membership by edge functions at the pixel centre, with the top-left rule |
| 24 line | a0,a1 pixel; a2–a5 start and end | membership in §5.3's unclipped walk, both endpoints included |

<!-- claim-lint:ok: Proposed numerical requirements implementing docs/gui/gpu.md section 1.5, not measured results. -->
Binary32 arithmetic preserves gradual underflow and signed zero; a NaN result is canonical
0x7FC00000. The suite checks literal finite, subnormal, tie, cancellation and range-end vectors;
the host model is checked against native f32 before the corresponding shader is written
(`gpu.md` section 1.5). Shape inputs are signed i32; nonpositive sizes and negative circle radii
produce empty sets; a rounded rectangle with a nonpositive radius is a plain rectangle. Shape predicates use two or three words as section 1.5 requires,
including coordinate differences that exceed i32. This interface leaves the promised G5
closed-form proofs and the pixel sets unchanged. A triangle with zero signed area is empty;
for positive winding, an edge is inclusive when its dy is negative or its dy is zero and dx
positive (top-left in the top-left coordinate system); negative winding reverses the vertices.

Bit 31 of a drawing command's pipeline word requests a filtered sampler. Exact pipelines refuse
that modifier with EINVAL, code 19, before sending commands. Point 24 injects that modifier into
the next DRAW, DRAW_BUFFER or DRAW_SAMPLED during validation, consumes one firing and returns
code 19 with that draw's index. Arm point 24 with target 0 and parameter 0. Its event target is 0:
it does not filter by the resource named by BEGIN, and a nonzero armed target does not match the event.
The failed submission sends no commands and changes no GPU counters, generations or pixels; the
test-control firing count advances once. The refusal is from the same pipeline check as an explicit modifier.

`colour` is the canonical BGRA bytes as a little-endian word: B in bits 0 to 7, G 8 to 15, R 16 to 23,
A 24 to 31. Rectangles are clipped to the target; one with `x1 < x0` or `y1 < y0` is refused. Any drawing
command may draw into a target the device left invalid; the target becomes valid again only when a
submission that writes it whole (a `CLEAR`, or a `COPY` whose clipped rectangle is the whole target)
completes OK. `DRAW_BUFFER` reads its rectangles only from the submission's snapshot of the buffer,
rather than from the buffer after `SUBMIT`.

`COPY` needs no `BEGIN` and leaves the current target as it is. Its source is a target or texture and its
destination a target, both the process's (code 4 otherwise), of the same format (code 15 otherwise); the
bytes are copied as they are, with no conversion. The source rectangle lies inside the source (code 23
otherwise). The copied rectangle, anchored at `(dx, dy)`, is clipped to the destination; what is clipped
away is not copied, and a copy whose clipped rectangle is empty sends no device command. When source and destination are one resource and the
two rectangles overlap, the copy goes through a scratch texture, so the destination receives the source as
it was before the copy (`docs/gui/gpu.md` section 1.3). On VirGL each device copy is a
`RESOURCE_COPY_REGION`.

`DRAW_SAMPLED` draws with a pipeline that samples a texture: `copy` from G3 (`docs/gui/gpu.md` section
1.3). A sampling pipeline in `DRAW` or `DRAW_BUFFER`, or another pipeline in `DRAW_SAMPLED`, is code 16.
The texture is a texture or target of the process (code 4 otherwise) other than the current target (code
17). The texels that a rectangle names, `[sx, sx + x1 − x0) × [sy, sy + y1 − y0)`, lie inside the texture
(code 23 otherwise), also those of pixels that the target or the scissor cuts off. `copy` writes each texel converted channel by channel into the target's format:
B8G8R8A8 and R8G8B8A8 texels keep their four channels, and an R8 texel `r` reads as R `r`, G 0, B 0 and A
255 (section 1.3 of `docs/gui/gpu.md`, sampling).

Validation walks the whole stream before anything reaches the device. Its codes (`error`):

| Code | Refusal |
|---|---|
| 1 | a command's length runs past the stream or is shorter than two words |
| 2 | an unknown command |
| 3 | a drawing command other than `COPY` before any `BEGIN` |
| 4 | a handle the process does not own, or of the wrong kind, or destroyed |
| 5 | a pipeline outside the catalogue, or not built yet |
| 6 | an inverted rectangle |
| 7 | a length that disagrees with the command's layout or rectangle count |
| 8 | a buffer range outside the buffer or not 16-byte aligned |
| 9 | more than 65,536 draws |
| 10 | more than 1,048,576 instances |
| 11 | more than 64 MiB of distinct buffers named, or more than 64 buffers |
| 12 | more than 2³¹ steps of work, or more than 2²⁰ in one pixel of one instance (EDQUOT) |
| 13 | a stream length of 0, not a multiple of 4, or over 80 MiB (index 0) |
| 14 | a command that samples a target or texture the device left invalid: a `COPY` source or a `DRAW_SAMPLED` texture |
| 15 | a `COPY` between resources of different formats |
| 16 | a pipeline used with the wrong drawing command: a sampling pipeline in `DRAW` or `DRAW_BUFFER`, or another pipeline in `DRAW_SAMPLED` |
| 17 | a `DRAW_SAMPLED` whose texture is the target it draws into |
| 23 | a source rectangle that is not inside its texture |

Work is what a stream costs the device, and the 2³¹ steps are the limit for all of it together:

| Part of a stream | Steps |
|---|---|
| each command | 2¹² |
| each instance, whether it keeps a pixel or not | 2⁸ |
| each time that the device begins on a target, and each copy that blended draws need | 2¹⁹ |
| each pixel that is drawn | its pipeline's steps, which the table below has |
| a rectangle of `box_filter` or `coverage_spans` | 32 for each texel, or 2,048 for each crossing, of its deepest pixel |

The device begins on a target for a `CLEAR` of all of it, for a `COPY`, and for the first draw after either or
after a `BEGIN` of another target. That is one price for every size. A `COPY` counts as one draw of one
instance writing its clipped rectangle, at one step per pixel for each device copy it makes: one, or two when
it goes through a scratch texture. `SUBMIT`'s `estimate` is the steps of the pixels alone.

| Steps of a pixel | Pipelines |
|---|---|
| 1 | `solid`, `copy`, and the commands `CLEAR` and `COPY` |
| 2 | `over`, `over_straight`, `coverage`, `circle_fill`, `circle_outline`, `coverage_over`, and `solid_over` |
| 4 | `copy_scaled`, `nearest_scaled`, `rounded_rect`, and `triangle` |
| 8 | `line` and `bitmap_text` |
| 32 | `gradient_v` |
| 64, and as many for each crossing of its row | `coverage_spans` |
| 128, and 4 for each texel that it may cover | `box_filter` |
| 4, and for a gradient `2 + stops / 2`, a picture `2 + 2 × samples²`, a shadow 4, or 32 with round corners, and a blur `2 + weights` | `PAINT`, with 4 more for a blend mode |
| 4 more for each box | anything under a `CLIP` |

The check is BreenGL's own module (`libs/gpu-abi/src/breengel`), which its other systems use too, with what is Breenix's in
`stream::Rules`:

- `PROBE` is only here.
- `PAINT`, `CLIP`, and the pipelines 16 and 17 are refused (codes 2 and 5) where the profile has no `PAINTS`.
- One pixel of one instance may take 2²⁰ steps, where BreenGL allows 2²²: VirGL needs the smaller limit, which is about a
  `box_filter` that puts 512 × 511 texels into one pixel. A picture that shrinks by more is shrunk in two steps, as
  `libgfx` does. This limit counts by BreenGL's prices.
- The table holds for VirGL, the device with `PAINTS`. The others were not measured, and keep estimates that are high: `over` and
  `over_straight` 128, `coverage` and `bitmap_text` 256, `circle_fill` and `circle_outline` 2,048, `rounded_rect` and `triangle`
  4,096, `copy_scaled`, `nearest_scaled`, and `line` 8,192, `gradient_v` 32,768, `coverage_spans` 8,192 and as many for each
  crossing, and `box_filter` 16,384 and 512 for each texel. Nothing counts for the deepest pixel there.
- `gradient_v` counts 32 here and 4 there, `line` and `bitmap_text` count 8 and 2, and only here does a rectangle count its
  deepest pixel once more. VirGL was measured to take so much longer for them than BreenGL's other device does. The prices of
  `PAINT`, of `CLIP`, and of the other pipelines hold on VirGL. `stream::steps` and `stream::depth` say these numbers to
  `libgfx`, which divides its work by them.

With these numbers the costliest streams that the limits let through end on VirGL after 354 ms at most, measured with
`paints-probe costliest` on an Apple M5 Max (QEMU with Metal), where the watchdog waits 2 s. The suite `paints` measures a few of
them each time.

## G5 parameterized draws

<!-- claim-lint:ok: Proposed requirements implementing docs/gui/gpu.md sections 1.3 and 1.5. -->
Command 9, `DRAW_PIPELINE`, is
`9, 10+20*n, pipeline, colour, texture_lo, texture_hi, buffer_lo, buffer_hi, data_bytes, n`,
then n instances of four signed rectangle corners followed by sixteen parameter words.
The rectangle bounds fragment execution; the shader evaluates the named pipeline at each
pixel. BEGIN and SCISSOR apply as for DRAW. Unused parameters and unused handles are zero.
SOLID, COPY and PROBE retain their existing commands; command 9 also accepts COPY with
source-offset and opaque-output metadata, alongside pipelines 2–17.
All sampled fetches are integer-addressed. Each texel that an instance names lies inside its texture, or the
stream is refused with code 23. nearest_scaled, box_filter, and bitmap_text name their source rectangle by
parameters alone, so it is looked at even for an instance without a pixel. For the others the texels are those
of the instance's rectangle, before the target and the scissor cut it, and a rectangle without a pixel names
none. A fragment outside the box of its shape, scaled picture, or glyph is discarded and counts no work.
For over and over_straight, colour bit 0 treats source X as opaque (over only), and bit 1
writes destination X as 255. For copy_scaled, colour bit 0 forces output X to 255.
Zero flags retain premultiplied alpha. These flags change no colour byte or geometry.
Parameterized COPY has the same per-fragment weight, 1, as the existing COPY command.

| Pipeline | Parameters, starting at p0 |
|---|---|
| copy | signed source offset x,y added to destination coordinates; force opaque output 0 or 1 |
| copy_scaled | destination origin x,y; source origin x,y; positive integer scale |
| nearest_scaled, box_filter | destination origin x,y; destination width,height; source origin x,y; source width,height; box_filter requires source dimensions at least destination dimensions |
| over, over_straight | destination origin x,y; source origin x,y |
| coverage | destination origin x,y; source origin x,y; LCD flag 0 or 1 (LCD uses a four-channel mask, scalar uses R8) |
| coverage_spans | destination origin x,y; width,height; crossing-buffer byte offset |
| bitmap_text | destination origin x,y; source origin x,y; glyph width,height; positive integer scale; table format 0 (one byte bit-row) or 1 (one byte coverage per cell) |
| line | start x,y; end x,y |
| circle_fill, circle_outline | centre x,y; radius |
| rounded_rect | origin x,y; width,height; radius |
| gradient_v | origin y; height; bottom BGRA colour (top is colour) |
| triangle | three signed x,y vertices |
| coverage_over | destination origin x,y; source origin x,y: an R8 texture says how much of the colour, which is premultiplied, goes over the target, alpha too |
| solid_over | none: the premultiplied colour goes over the target |

<!-- claim-lint:ok: Proposed buffer layout implementing docs/gui/gpu.md sections 1.4.1 and 2.1. -->
coverage_spans names a buffer, and no texture; sampled pipelines name a texture and no
buffer. Shapes and gradient name neither. data_bytes is zero without a buffer; otherwise
it names the prefix snapshotted once before validation, no more than the existing buffer
and submission quotas. The crossing buffer contains, from the parameter's aligned byte
offset, `8*height+1` u32 offsets into the following crossing entries. Each entry is two
u32s: finite binary32 x bits and signed winding (+1 or -1). Offsets start at zero, are
monotonic and end at the entry count; entries on each sub-scanline are sorted by x.
The validator reads those offsets in O(rows*8) for the estimate and validates the bounded
crossing entries. A table is identified by its buffer, byte offset and height; one submission may name a
table any number of times, and the tables it names in one buffer, each counted once, have a total size,
`4*(8*height+1) + 8*entries` bytes each, of at most that buffer's `data_bytes` (EINVAL, code 8, at the
first table past it), so validation reads each snapshot word of the tables a bounded number of times
(`docs/gui/gpu.md` section 1.16). The shader visits crossings in order on each of the eight sub-scanlines,
using section 2.1's fill_start, winding, binary32 accumulation, span and to_byte order.
No coverage pixel is computed or uploaded by the CPU.

A blended command's clipped write rectangles must be pairwise disjoint; overlap is EINVAL
at its command index, code 20. BGL splits before the first overlapping instance, preserving
primitive order and giving each new draw a fresh GPU destination snapshot. Invalid or
nonzero unused parameters are EINVAL, code 21. Each blended draw reserves scratch for its
write rectangle union in the target's format, and copies that union before drawing.
The copy sees earlier draws in the same context. The estimate includes its copied pixels,
in addition to the pipeline's fragment work. Blended draws of one BEGIN that keep apart share a
copy, which also takes the pixels between their write rectangles: at most 65,536 for one draw and
2²⁴ in one submission, each of them a step. A blended draw that lies on what was drawn since the
last copy needs another, for which VirGL leaves the render pass and comes back: that counts 2¹⁹
steps, as a BEGIN of another target does. The check and the VirGL translation go by one rule for
it, BreenGL's `blend::Group`. No blend uses fixed-function blending.

What each of them counts is [above](#the-bgl-command-stream), with the limits.

## Paints and clips

Commands 10 and 11 are BreenGL's, and [stream.md](https://github.com/ryanbreen/breengel/blob/main/docs/stream.md) there defines their words, each pixel of them to the byte, and what the check
refuses. A device that takes them says so with `profile::PAINTS`. Today that is VirGL, where the host lets a fragment program
hand out a second colour (`max_dual_source_render_targets`). On every other device the kernel refuses both (code 2), and
`libgfx` draws the nearest picture of the older pipelines: edges on whole pixels, no blur, and no blend mode. `breengel_system::gpu::paints()`
is the question.

On VirGL each source of a paint is a fragment program, which `tools/gpu-profile/paints.rs` writes with the two other pipelines and
with the ends that a pipeline gets where clips hold. A paint blends with a copy of the target, as the older blended pipelines
do. What reads no target is mixed by the device under a clip, by the second colour. A context keeps one texture per target
format for these copies, and its submissions share it, as the device runs them in order and each fills its part before it reads
it. Every submission that uses it empties all of it first, which takes 0.02 to 0.04 ms at every size up to 2560×1600. It is charged to the process as vertex storage is, and goes with the
context. Backend 5 makes a texture for the copies of each submission, and backend 6 keeps one for each target, and both are
emptied in the same way.

Neither command is for a scene: `COMPOSITE` ([414/19](#41419-composite-compositesubmit-112-bytes)) returns EINVAL for a stream
that has a `PAINT` or a `CLIP` in its scene part, and sends nothing. The compositor draws its scene with the older commands.

The layers of groups and of blurs are targets that `libgfx` creates, so they have a handle, a charge, and an end as every other
target has. `device/nothing-old` of the suite looks for an earlier program's picture in new targets and layers.

## Test-control points

System call 415 takes its latch and ops from BreenGL's contract, section 21: enabled only in a boot
whose first PID 1 is a `/sbin/suite-*` binary. The boot latch plus a root caller are required, with both
checked before any argument is decoded. An unlatched boot returns ENOSYS; in a latched boot, STATE,
ARM, FIRED and DISARM_ALL return EPERM to a non-root caller, even with malformed arguments.
The caller need not be PID 1. `ARM` is `point: u32, reserved: u32, target: u64, param: u64`
(24 bytes); `FIRED` is `point: u32, reserved: u32, count: u64` out (16 bytes). Points 19 to 31 are
defined; the ones G1 builds:

| Point | Name | Effect |
|---|---|---|
| 20 | `stale-fence` | the next submission's answer is taken as carrying the next fence; it completes `FENCE_MISMATCH` and no other submission completes by it |
| 23 | `mask-capability` | the next admission decision counts the capability id in `param` as absent; one-shot (above) |
| 27 | `device-error` | the next submission ends with an invalid device command (fenced type `0x02FF` on VirGL), answered with its native error: VirtIO 0x1200 through 0x12ff on backend 4, `SVGA_CB_STATUS_COMMAND_ERROR` 3 on backend 5; on backend 6 an actual attributed unmapped-address MMU fault (PDE 0x60010000 or PTE 0x60010002), from the source-defined reason range 0x60010000–0x6001000F (`gpu.md` section 1.8). Armed before each of two consecutive submissions of one context, it quarantines that context only, as two ordinary device errors do; it does not reset the device |
| 31 | `withhold-fence` | `param` 0: the next submission's completion is ignored, so the watchdog finds it hung; `param` 1: no completion is taken from the device until it is reset; `param` 2, fence depth: the answers to the next context's first four submissions are taken and kept unpublished, so their fences stay incomplete, until a fifth `SUBMIT` on that context waits at the four-in-flight limit; then the four are published in fence order and the fifth is admitted. No completion is invented and no watchdog deadline changes |

G3 builds two more. `target` is the texture handle the point is armed for, 0 for any:

| Point | Name | Effect |
|---|---|---|
| 29 | `wrong-texture` | the next `DRAW_SAMPLED` of the texture samples another texture of the process instead: of its live textures other than the named one, the first created. With no other texture the point does not fire and stays armed. The draw's fence completes as any other's |
| 30 | `skip-upload-visibility` | the next texture `UPLOAD` writes the texture's backing and returns as a completed upload does, counted and with the generation advanced, but its `TRANSFER_TO_HOST_3D` is not sent, so the device keeps the texture's previous contents |

G6 builds two of BreenGL's points (BreenGL's contract, section 21) for the GPU core, and the gauge
`DISARM_ALL` restarts:

| Point | Name | Effect |
|---|---|---|
| 2 | `irq-hold` | the next `SUBMIT` holds IRQs masked for 2 ms during its validation, through the kernel's `without_interrupts`, so `gpu_irq_masked_max_us` reads at least 2,000 |
| 3 | `emit-diagnostic` | the next syscall 416 call, from any thread, writes BreenGL's 32-byte payload `BREENGEL-EMIT-DIAGNOSTIC-PAYLOAD` and a newline through `serial_println!` before it does anything else, 33 bytes counted toward that thread; armed with `param` 1, the `serial_println!` writer |

<!-- claim-lint:ok: Normative G6 interface requirement from docs/gui/gpu.md section 1.16, not a measured result. -->
`DISARM_ALL` also restarts `gpu_irq_masked_max_us` at 0. Every point is one-shot: it affects the next
occurrence of its event, counts one firing and disarms itself. The other points arm and do nothing until
their milestone builds them.

## Observation outside syscall 416

<!-- claim-lint:ok: Normative G6 interface requirement from docs/gui/gpu.md section 1.16, not a measured result. -->
- `/proc/trace/counters` lists, one `name: value` line each: `gpu_contexts` (the contexts the core holds
  for every process, including destroyed handles whose work is outstanding), `gpu_resources` (the resources
  it holds, including the kernel's per-context and per-submission ones and dropped resources still held),
  `gpu_resource_bytes` (bytes charged to processes' GPU memory quotas and not yet released: resource backing,
  staging, and `SUBMIT`'s copies and vertex storage) and `gpu_irq_masked_max_us` (`docs/gui/gpu.md` section
  1.16).
- `/proc/<pid>/task/<tid>/kernel_output` is the decimal count of bytes the kernel committed for output on
  thread `tid`'s behalf (BreenGL's contract, section 22). No syscall 416 path writes kernel output, except
  point 3 above.

## Provenance and reproduction

The provenance rule in `docs/gui/gpu.md` section 1.9 applies to these layouts and device facts. Every
black-box experiment records the commit, the Vigil run id or harness invocation, and the serial or
output excerpt that showed the fact. Reproduce commands match the runs they cite: the provenance
record's commands use exactly the flags the cited runs used, run folders keep `host-renderer.json`, and
`scripts/vigil-record.sh` records whether the boot had a display window.

### G5 fractional-square literal

<!-- claim-lint:ok: Normative input and expected bytes implementing docs/gui/gpu.md section 2.1; not a measured result. -->
For the closed square with corners (0.25,0.25), (3.75,0.25), (3.75,3.75),
(0.25,3.75), the four-by-four coverage bytes, after eight sub-scanlines and
section 2.1's binary32 to_byte order, are:

```text
143 191 191 143
191 255 255 191
191 255 255 191
143 191 191 143
```

`pipelines/coverage-spans-square` compares the coverage blend of these literal bytes.

## Window front handoff (B13, syscall 414 version 2)

<!-- claim-lint:ok: Normative B13 contract adopted from the coordinator design, not implementation acceptance; see docs/gui/breengel-gpu-rulings.md B13. -->
All records below are `repr(C)`, little-endian, 8-byte aligned, with no implicit padding. Every reserved field and every output field is zero on input; invalid length/flags/zeros are EINVAL. Array-size multiplication and address arithmetic are checked. A field described as a handle is opaque, not a device ID or address.

### Operation allocation

| Namespace | Allocation |
|---|---|
| 414/window | 0–28 retain their numbers; **29 COMPOSITE_SNAPSHOT** is new; numbers above 29 remain EINVAL |
| 414/window 19 | COMPOSITE retains its number but changes from the old 24-byte kernel-composition request to the 112-byte stream request below |
| 414/window 22 | SCANOUT_READBACK retains its number; argument grows from 40 to 48 bytes to report EIO's reason without modifying the record |
| 414/window 14, 21 | Remain retired ENOSYS after argument-size validation; never reused | <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->
| 416/gpu | Ops 0–13, VERSION 1 and all argument layouts remain unchanged; 14 and above remain EINVAL | <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->
| 415/test controls | Existing point numbers are unchanged; they are a separate namespace from 414 ops |

Window VERSION remains 2: this is a coordinated change to the unlanded v2 effort, whose production predecessor is v1. All v2 consumers change together in the contract/display integration; old op-19 length 24 is EINVAL, never guessed as a new request. There is no compatibility shim. If v2 is deployed independently before this change, this argument-size change must instead be versioned before shipping. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

### 414/29 COMPOSITE_SNAPSHOT: `SceneSnapshot`, 96 bytes

| Offset | Field |
|---|---|
| 0 | in `context: u64`, caller's live BGL context |
| 8 | in `windows: u64`, output array of `SceneWindow` |
| 16 | in `window_capacity: u32`; out `window_count: u32 @20` |
| 24 | in `damage: u64`, output array of existing 16-byte Rect |
| 32 | in `damage_capacity: u32`; out `damage_count: u32 @36` |
| 40 | out `snapshot: u64`, nonzero on an actual reservation |
| 48 | out `width: u32`, `height: u32 @52`, physical mode dimensions |
| 56 | out `scale: u32`; out `flags: u32 @60`, bit 0 full initial/recovery scene, all other bits zero | <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->
| 64 | out existing 16-byte `Cursor` (shape, visible, x, y) |
| 80 | out `claim_epoch: u64` |
| 88 | out `owner_sequence: u64` |

`SceneWindow`, 80 bytes:

| Offset | Field |
|---|---|
| 0 | `id: u64` |
| 8 | `sample: u64`, source alias; 0 means the window has never published pixels and is opaque black | <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->
| 16 | `commit_id: u64` |
| 24 | `pixel_gen: u64`, window pixel generation |
| 32 | `render_fence: u64`, the native render fence carried by this commit, not a WAIT capability |
| 40 | `target_generation: u64`, the core resource's generation; distinct from window pixel_gen |
| 48 | `x: i32`, `y: i32 @52` |
| 56 | `width: u32`, `height: u32 @60` |
| 64 | `z: u32`, `stride: u32 @68` (client's logical BGRX row size) |
| 72 | `format: u32` (0 B8G8R8A8), reserved u32 @76 |

Return 0. With both capacities zero and both array pointers zero, this is a sizing query: return the required counts/mode/cursor/epochs, snapshot 0, allocate nothing. Otherwise capacities must suffice, or EINVAL with no array or state changes. There is no 16-window limit. Count and pointer ranges must fit; metadata allocation can fail ENOMEM. The caller can retry a sizing race. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

The actual operation snapshots scene metadata, the exact normalized damage union, geometry/cursor revisions, source write incarnations and publication watermarks under the registry protocol. It creates at most one outstanding metadata reservation per owner; another is EBUSY. It does not remove pending damage, advance composite serials, attach sources, pin target/tree backing, or prevent ACQUIRE. Copy results out before publishing the reservation; a failed copy discards it. Metadata memory is charged to the compositor's GPU quota/RLIMIT_AS and reported with private composition storage in COUNTERS.copy_bytes, not charged to clients; cancellation, replacement of the process image, or claim/ownership loss frees it. This extends copy_bytes without changing its wire layout. Snapshot reservations do not consume client resource handles or impose a new global window count.

For ops 19 and 29, after descriptor size/access checks, check current display ownership and compositor claim before resolving contexts, snapshots or aliases. A copied snapshot token in another process gives EPERM, including for a delegated owner without the claim.

Errors: **EPERM** missing either authority; **EINVAL** layout, capacities, invalid/foreign context; **EFAULT** descriptor/arrays inaccessible; **EBUSY** reservation/composite already active; **EAGAIN** a presentation-required commit is still rendering; **ENOMEM** metadata allocation/accounting; **ENODEV** core not admitted; **ESTALE** lost context; **EIO** failed device. No serial, buffer or binding is published on failure.

### 414/19 COMPOSITE: `CompositeSubmit`, 112 bytes

| Offset | Field |
|---|---|
| 0 | in `snapshot: u64` |
| 8 | in `target: u64`, caller's display-sized, non-current scanout target |
| 16 | in `stream: u64`, BGL command bytes |
| 24 | in `length: u64`, same 4-byte alignment and 80 MiB cap as SUBMIT |
| 32 | in `flags: u32`: 0 submit, 1 cancel; reserved u32 @36 |
| 40 | out `serial: u64`, composite serial |
| 48 | out `pixels: u64`, actual scene damage pixels processed |
| 56 | out `render_fence: u64`, context fence of the composition submission |
| 64 | out `present_fence: u64`, context fence of the final PRESENT |
| 72 | out `estimate: u64`, ordinary GPU work estimate, including presentation copies |
| 80 | out `error_index: u32`, `error: u32 @84`, ordinary stream validation diagnostics |
| 88 | out `reason: u32`, reason table below |
| 92 | out `fence_status: u32`, existing WAIT status 0–4 |
| 96 | out `answer: u32`, actual native device answer; out `phase: u32 @100`: 0 admission, 1 render, 2 present |
| 104 | in `scene_target: u64`, caller's persistent mode-sized composition target |

Return 0 after successful render and completed present. The context is the one reserved by the snapshot. The render and present fence values at 56/64 are context fences accepted by existing WAIT. They are different from native per-window render fences in SceneWindow/record v2.

Cancel requires flags 1, a live snapshot, and all other inputs zero. It drops metadata and aliases, returns 0, issues no GPU work, creates no serial and releases no nonexistent buffer pin. Cancel after consumption is ENOENT. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

Submit consumes the reservation on every attempt after valid argument copy-in, including a retryable stale-generation result. A fresh op 29 is required after EAGAIN. A failure before decoding a valid request leaves it cancellable. RAII in the userspace composition library cancels a reservation abandoned by its builder. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

Admission copies the stream and parameter buffers once, applies existing validation/work/memory caps, resolves source aliases, and takes pins only after confirming the snapshot still names sealed, unchanged buffers. It then attaches the actual sources to this context, submits the **caller's** stream, waits for its render, and calls the core's existing present machinery. It never calls the old `Backend::composite`, constructs window quads or substitutes a CPU image. This is one synchronous, killable composition syscall, with asynchronous DMA lifetimes underneath it. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

Preallocate record/translation/request storage before the first device effect. Reserve the next never-reused composite serial after successful scene admission and before attachment/submission. A subsequent backend failure retains that serial and a COMPOSITE_RECORD with pixels 0, count 0, FAILED bit 0 and reason in bits 8–15; it does not acknowledge damage. Validation/refusal/EAGAIN before admission creates no composite record. A successful record comes from the admitted manifest and actual validated scene work, not caller-supplied commit/fence/count values. Its provenance is attached to the exact rendered target generation and survives after the client source pins have ended.

Errors, exhaustively for the new path:

| Error | Meaning and effects |
|---|---|
| EPERM 1 | Caller lacks the claim or current display ownership, including losing either before admission. No new bind is sent after ownership loss. |
| ENOENT 2 | Unknown/consumed snapshot, or a referenced window destroyed before admission. No work sent. |
| EINTR 4 | Signal interrupts a slot/warm-up/render/present wait. Before send: release pins. After send: retain device holds; mark frame unsuccessful and force repair. |
| EIO 5 | Source render failed, target lost/invalid, attach/device/render/present failure, or no presentation time within the watchdog's 2 s. Fill reason, phase and genuine fence status/answer as available. Issued work retains holds. |
| ESTALE 116 | The context was quarantined or reset before admission. No work sent. |
| EAGAIN 11 | Source became writable/recycled, pixel/geometry/cursor/mode revision changed since snapshot, or a required render remains pending. No GPU composition or bind sent. Retry a new snapshot. |
| ENOMEM 12 | Stream/snapshot/translation/staging allocation or quota/RLIMIT_AS charge cannot be made. Nothing is sent if encountered before send. | <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->
| EFAULT 14 | Inaccessible descriptor/stream/parameter ranges or output. Preflight failure sends nothing. Post-send copyout race follows the explicit GPU exception below. | <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->
| EBUSY 16 | Another composite is already admitted; scene/destination is being read or used by a conflicting composition/ownership transition. Caller may wait in the library, killably. A target that is the current or saved scanout cannot be overwritten through this call. |
| ENODEV 19 | GPU is not admitted. No resource work sent. |
| EINVAL 22 | Bad layout/flags, wrong context/handle/kind/format/size, bad stream, attempted write through an alias, a command that is not for a scene (`DRAW_BUFFER`, `PROBE`, `PAINT`, or `CLIP`), or illegal scene-to-scanout relation. Ordinary stream codes/index remain those in gpu-abi.md. |
| EDQUOT 122 | Existing submission work cap, validation code 12. Nothing sent; this errno is included in the window contract's errno list. | <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

There is no ETIMEDOUT for this synchronous operation: its device waits use the core watchdog; hangs yield EIO, and signals EINTR. The existing 250 ms kill/wakeup, 2 s watchdog, 100 ms reset budget and 500 µs IRQ-masking limits bind. None of these waits holds the registry or core lock with IRQs masked. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

Op 19 preflights output ranges before effects, as the old bad-descriptor checks require. It cannot promise to undo a device submission if another thread unmaps the result afterward. The post-send EFAULT rule applies to this window op: the call may have sent work; no successful composition acknowledgement is published to the caller; all DMA holds remain; the next frame repairs in full. The existing unmapped/read-only preflight cases still require no work and no consumed frame. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

### Error reasons and observation layouts

Use existing core observation reasons **1–10** unchanged: unwritten, fence-mismatch, resource-mismatch, target-invalid, device-error, device-hung, device-reset, target-lost, target-dropped, binding-unknown. The extension codes are:

* **11 composite-overflow**: more than 16 windows in an observation's composite; EIO, no partial record/pixels. Composition itself and COMPOSITE_RECORD remain unrestricted by 16.
* **12 window-render-not-ready**: a composite provenance entry's render did not complete OK before the sampling submission was sent. EIO on observation; a correct admission path prevents it. Normal pending admission is EAGAIN, not this retrospective EIO. A failed source render at composition admission uses EIO/reason 12 with its actual status/answer.

Op-19 admission errors other than EIO leave reason 0; a render/present device failure uses the matching native reason 2, 5, 6, 7, 8 or 10, rather than replacing all failures with “backend error.” No new fault-point numbers are required. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

**414/22 Readback becomes 48 bytes:** existing `dst:u64 @0, dst_len:u64 @8, record:u64 @16, record_len:u32 @24, reserved:u32 @28, out serial:u64 @32`, plus `out reason:u32 @40, reserved:u32 @44`. `record_len` must be 1,024; destination must fit `MODES.width × MODES.height × 4`. The serial is the observation serial, not the composite serial.

Permission remains root or current claimant (§17.4). This is a privileged **observation** service over the actual binding produced by the userspace compositor; it imports no client handle into the root caller. Internally the window wrapper uses the core's pinned-binding readback service, with authority supplied by the window observer check. Ordinary 416 READBACK(0) remains current-display-owner-only. Window §20.1 observes that compositor's published binding through the core; it does not require a new userspace request/response syscall. An authorized root need not wait for a daemon to marshal bytes, and a daemon never dereferences another process's user pointers. The existing helper's `gpu-scanout` pipe command remains another way to transport an owner's genuine 416 observation. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

Op 22 errors: EPERM for an unauthorized observer; EINVAL for layout/reserved/length/short destination; EFAULT for inaccessible outputs; ENOMEM for charged readback staging; ENODEV if no admitted core; EINTR on interruption; EAGAIN while a composition is pending; EIO with exactly reason 1–12 as applicable. If no composition is pending but the binding is unknown, use EIO/10. On EIO only `reason` is written; descriptor serial, record and pixels remain untouched. Preflight and concurrent-unmap guarantees match core READBACK. No ENOENT is synthesized for a destroyed client when a retained composed destination is still observable. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

**COMPOSITE_RECORD, op 20 stays unchanged.** Its header is **24 bytes**, not 16: `serial:u64 @0, pixels:u64 @8, count:u32 @16, flags:u32 @20`; each 32-byte entry is `id:u64 @0, commit_id:u64 @8, pixel_gen:u64 @16, pixels:u64 @24`. Preserve the 64-record retention and ENOENT for an expired serial, EINVAL short length, EPERM authority, EFAULT copies; make fallible record allocation ENOMEM before admission, not a silently incomplete success.

**ObservationRecord stays exactly core v2, 1,024 bytes.** In particular: version/size 0/4; observation serial 8; backend/boundary 16/20; flags/format 24/28; rectangle 32; target size 48; stride/canonical 56/60; device context 64; target handle 72; actual device resource 80; target generation 88; render serial/fence 96/104 and native status/kind 112/116; readback fence/status/kind 120/128/132; VMware surface/MOB 136/144 and copy kind/status 152/156; poison/unwritten 160/164; commit/composite serial 168/176; present context fence/status/count 184/192/196; sixteen 32-byte window entries at 200 (`window, commit, native render fence, sampled target generation`); renderer bytes at 712; reserved 776–1023 zero. Unused window entries are zero. For privileged scanout observation target is 0, never a foreign handle. Window pixel_gen remains in COMPOSITE_RECORD, not substituted for the core's sampled resource generation.

Flags are exactly 3 for a composed scanout. Backend 4 requires native draw/readback kinds 0x207/0x206 and success 0x1100, VMware-only fields zero. Backend 5 requires draw 1152, readback 1104, copy 1042 and success 1, with dedicated nonzero readback surface/MOB distinct from the judged resource. Backend 6 requires draw 0xA1971B0C, readback/copy 0xA0B50300, success 0x60000000 and boundary 5, with VMware-only identities zero. Boundary is 4 for backends 4/5; unwritten is zero; render/readback/present fences are genuine and nonzero for a rendered composite. No legacy 512-byte record is accepted. <!-- claim-lint:ok: Normative requirement adopted by B13 in docs/gui/breengel-gpu-rulings.md, not measured implementation acceptance. -->

## Suite screen observation

<!-- claim-lint:ok: Normative endpoint contract in docs/gui/screen-proof.md; not an acceptance result. -->
The root-only suite-boot `/dev/screen-evidence` write endpoint accepts a 32-byte
`SCREENRB` request (8-byte tag, then little-endian u64 pixels pointer, buffer length,
and record pointer). It observes the pinned binding's mode rectangle, at the known
scan origin, with the GPU core's poison/transfer checks. Pixels and record v2 are
written only after successful observation. Errors return the endpoint errno and
write a 32-byte status to the record pointer: `SCREENER` (8 bytes), errno (i64),
EIO reason (u32), declared end-state flag (u32), invalidating submission (u64),
all integers little-endian. The flag is one only when the bound target's
invalidating submission is the deliberate error-producing submission. Unrelated
or unexpected errors keep the flag zero. An invalid status destination returns
EFAULT. This endpoint
omits composition provenance (flag bit 1 and composite fields zero), so any number
of windows can be pictured. Ordinary READBACK and SCANOUT_READBACK still refuse
composition provenance overflow with reason 11 and untouched outputs. A successful record's
reserved bytes remain zero. See [screen-proof.md](screen-proof.md).
