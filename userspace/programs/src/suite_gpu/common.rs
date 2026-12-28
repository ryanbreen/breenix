//! What the `gpu` suite's cases share: setup, the stream builders, readback, and the
//! suite's own model of what a frame must read back as (`docs/gui/gpu.md` section 1.10:
//! expectations are computed here, never taken from the kernel).

use libbreenix::gpu::{self, abi, abi::Plain};
use breenix_suite::suite::{CaseError, CaseResult};

pub use abi::errno::{EAGAIN, EDQUOT, EFAULT, EINTR, EINVAL, EIO, ENODEV, ENOSYS, ESTALE, ETIMEDOUT};
pub use abi::stream::encode;
pub use abi::{capability, context_state, fence_status, format, limits, pipeline, record, stream, test_point};

/// The errno a raw return carries, by name.
pub fn errno(ret: i64) -> String {
    let name = match -ret {
        0 => return format!("{ret}"),
        EINTR => "EINTR",
        EIO => "EIO",
        EAGAIN => "EAGAIN",
        abi::errno::ENOMEM => "ENOMEM",
        EFAULT => "EFAULT",
        ENODEV => "ENODEV",
        EINVAL => "EINVAL",
        ENOSYS => "ENOSYS",
        ETIMEDOUT => "ETIMEDOUT",
        EDQUOT => "EDQUOT",
        ESTALE => "ESTALE",
        _ => return format!("errno {}", -ret),
    };
    name.to_string()
}

/// A colour as the stream and the canonical readback carry it: bytes B, G, R, A.
pub const fn bgra(b: u8, g: u8, r: u8, a: u8) -> u32 {
    b as u32 | (g as u32) << 8 | (r as u32) << 16 | (a as u32) << 24
}

/// CLOCK_MONOTONIC in nanoseconds.
pub fn now_ns() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64)
}

pub fn ms_since(start: u64) -> u64 {
    now_ns().saturating_sub(start) / 1_000_000
}

/// Disarms every test-control point when the case ends.
pub struct Case;

impl Drop for Case {
    fn drop(&mut self) {
        let _ = gpu::tc_disarm_all();
    }
}

/// The prerequisite for rendering cases: the core, with a device admitted to the
/// profile (`docs/gui/gpu.md` sections 1.5 and 1.11).
const DEVICE_LAYER: &str = "the GPU core with a device admitted to the profile (G1)";

/// Start a case that needs the GPU core: no point left armed by an earlier case, syscall
/// 416 answering, and the device admitted to the profile. Without them the case fails
/// naming that layer and what the kernel answered (section 1.10).
pub fn begin() -> Result<Case, CaseError> {
    let _ = gpu::tc_disarm_all();
    let v = gpu::version();
    if v != abi::INTERFACE_VERSION {
        return Err(fail_msg(format!("missing {DEVICE_LAYER}: syscall 416 VERSION returned {}, expected 1", errno(v))));
    }
    let (r, c) = gpu::caps();
    if r != 0 {
        return Err(fail_msg(format!("missing {DEVICE_LAYER}: CAPS returned {}", errno(r))));
    }
    if c.status != abi::status::ADMITTED {
        return Err(fail_msg(format!("missing {DEVICE_LAYER}: CAPS status {} ({})", c.status, text(&c.reason))));
    }
    Ok(Case)
}

pub fn fail_msg(msg: String) -> CaseError {
    CaseError::Fail(msg)
}

/// `Err` with `msg` unless `cond`.
pub fn ensure(cond: bool, msg: impl FnOnce() -> String) -> Result<(), CaseError> {
    if cond {
        Ok(())
    } else {
        Err(fail_msg(msg()))
    }
}

/// A NUL-padded string field as text.
pub fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

pub fn caps() -> Result<abi::Caps, CaseError> {
    let (r, c) = gpu::caps();
    ensure(r == 0, || format!("CAPS returned {}", errno(r)))?;
    Ok(c)
}

/// A new context whose fixed rendering catalogue has warmed. Creation returns while the
/// catalogue still warms on the GPU worker (ruling 33, #1725); the cases measure warmed
/// contexts, as the performance bounds do (`docs/gui/gpu.md` section 1.10), and a warm-up
/// step outstanding across a case's deliberate device stall would rightly be quarantined.
pub fn context() -> Result<u64, CaseError> {
    let ctx = gpu::context_create().map_err(|e| fail_msg(format!("CONTEXT_CREATE returned {}", errno(e))))?;
    warmed(ctx)?;
    Ok(ctx)
}

/// Wait until `ctx` reports its fixed rendering catalogue's warm-up complete: COUNTERS
/// state 0, from state 3 while it warms (`docs/gui/gpu-abi.md`, COUNTERS).
pub fn warmed(ctx: u64) -> Result<(), CaseError> {
    loop {
        let k = counters(ctx)?;
        match k.state {
            context_state::LIVE => return Ok(()),
            context_state::WARMING => {}
            s => return Err(fail_msg(format!("the context's state became {s} while its catalogue warmed"))),
        }
        ensure(breenix_suite::suite::case_ms_left() > 100, || {
            format!("the context's catalogue warm-up had not completed ({} programs warmed) before the case's deadline", k.warmed)
        })?;
        let _ = libbreenix::time::sleep_ms(5);
    }
}

pub fn target(fmt: u32, w: u32, h: u32) -> Result<u64, CaseError> {
    gpu::target_create(fmt, w, h).map_err(|e| fail_msg(format!("RESOURCE_CREATE of a {w}x{h} target returned {}", errno(e))))
}

pub fn scanout_target(fmt: u32, w: u32, h: u32) -> Result<u64, CaseError> {
    // Literal wire offsets from gpu-abi.md, independent of the shared Rust layout.
    let mut a = [0u8; 48];
    for (offset, value) in [(0, 1u32), (4, fmt), (8, w), (12, h), (32, 1)] {
        a[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let r = resource_create(&mut a);
    ensure(r == 0, || format!("RESOURCE_CREATE of a {w}x{h} scanout target returned {}", errno(r)))?;
    Ok(u64_at(&a, 24))
}

pub fn resource_create(arg: &mut [u8; 48]) -> i64 {
    // SAFETY: a live read/write argument of the contract's exact size.
    unsafe { gpu::call(abi::op::RESOURCE_CREATE, arg.as_mut_ptr(), arg.len()) }
}

/// Submit and return the fence.
pub fn submit(ctx: u64, s: &[u32]) -> Result<u64, CaseError> {
    let (r, a) = gpu::submit(ctx, s);
    ensure(r == 0, || {
        let (status, k) = gpu::counters(ctx);
        format!("SUBMIT returned {} (command {} error {}; context {ctx:#x} counters={status} state={} warmed={} submissions={} device_errors={})",
            errno(r), a.error_index, a.error, k.state, k.warmed, k.submissions, k.device_errors)
    })?;
    Ok(a.fence)
}

/// Wait for a fence that must complete OK within `ms`.
pub fn wait_ok(ctx: u64, fence: u64, ms: u64) -> Result<(), CaseError> {
    let (r, a) = gpu::wait(ctx, fence, ms * 1_000_000);
    ensure(r == 0, || format!("WAIT returned {} (status {} answer {:#x})", errno(r), a.status, a.answer))
}

/// Submit a frame and wait for it.
pub fn frame(ctx: u64, s: &[u32]) -> Result<u64, CaseError> {
    let f = submit(ctx, s)?;
    wait_ok(ctx, f, 2_000)?;
    Ok(f)
}

/// A whole-target readback: the canonical BGRA bytes and record v2.
pub fn read(t: u64, w: u32, h: u32) -> Result<(Vec<u8>, [u8; record::SIZE]), CaseError> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let mut rec = [0u8; record::SIZE];
    let (r, a) = gpu::readback_why(t, [0, 0, w, h], &mut px, w * 4, &mut rec);
    ensure(r == 0, || {
        format!(
            "READBACK returned {} (reason {}, failed submission {}, unwritten {})",
            errno(r),
            a.reason,
            a.failed_submission,
            u32_at(&rec, record::UNWRITTEN)
        )
    })?;
    Ok((px, rec))
}

pub fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub fn u64_at(b: &[u8], at: usize) -> u64 {
    u32_at(b, at) as u64 | (u32_at(b, at + 4) as u64) << 32
}

/// The suite's own picture of a target: what each pixel must read back as.
pub struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas { w, h, px: vec![0; (w * h * 4) as usize] }
    }

    pub fn clear(&mut self, colour: u32) {
        let c = colour.to_le_bytes();
        for p in self.px.chunks_exact_mut(4) {
            p.copy_from_slice(&c);
        }
    }

    /// Fill the half-open rectangle `[x0, x1) x [y0, y1)`, clipped to the canvas.
    pub fn rect(&mut self, r: [i32; 4], colour: u32) {
        let c = colour.to_le_bytes();
        let x0 = r[0].clamp(0, self.w as i32) as u32;
        let y0 = r[1].clamp(0, self.h as i32) as u32;
        let x1 = r[2].clamp(0, self.w as i32) as u32;
        let y1 = r[3].clamp(0, self.h as i32) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let at = ((y * self.w + x) * 4) as usize;
                self.px[at..at + 4].copy_from_slice(&c);
            }
        }
    }

    /// Compare byte for byte, then hand off the exact readback (including a mismatch).
    pub fn compare(&self, got: &[u8], what: &str) -> Result<(), CaseError> {
        if got.len() != self.px.len() {
            return Err(fail_msg(format!("{what}: read {} bytes, expected {}", got.len(), self.px.len())));
        }
        let comparison = match got.chunks_exact(4).zip(self.px.chunks_exact(4)).position(|(a, b)| a != b) {
            None => Ok(()),
            Some(i) => {
                let (x, y) = (i as u32 % self.w, i as u32 / self.w);
                let g = &got[i * 4..i * 4 + 4];
                let e = &self.px[i * 4..i * 4 + 4];
                Err(fail_msg(format!("{what}: pixel ({x},{y}) read {g:02x?}, expected {e:02x?}")))
            }
        };
        comparison
    }

    pub fn matches(&self, got: &[u8], what: &str) -> Result<(), CaseError> {
        self.matches_owned(got.to_vec(), what)
    }

    pub fn matches_owned(&self, got: Vec<u8>, what: &str) -> Result<(), CaseError> {
        let comparison = self.compare(&got, what);
        // Publication reports transport errors separately; they must not satisfy an
        // intentional negative comparison made with matches(...).is_err().
        let _ = breenix_suite::suite::judged_readback_owned(got, self.w, self.h);
        comparison
    }
}

/// Read target `t` back, compare with `want`, and hand off the bytes through `matches`.
pub fn expect(t: u64, want: &Canvas, what: &str) -> Result<[u8; record::SIZE], CaseError> {
    let (px, rec) = read(t, want.w, want.h)?;
    let comparison = want.compare(&px, what);
    if comparison.is_ok() { breenix_suite::suite::screen_judged_readback(&px, &rec); }
    let _ = breenix_suite::suite::judged_readback_owned(px, want.w, want.h);
    comparison?;
    Ok(rec)
}

/// Show a judged source without changing the display's shape (ruling 53).
/// Oversized sources remain offscreen; their callers still judge their full readback.
pub fn present_view(ctx: u64, source: u64) -> Result<Option<abi::Present>, CaseError> {
    present_view_impl(ctx, source, true)
}

/// End-only cases verify the same view without publishing an intent picture.
pub fn present_view_end_only(ctx: u64, source: u64) -> Result<Option<abi::Present>, CaseError> {
    present_view_impl(ctx, source, false)
}

fn present_view_impl(ctx: u64, source: u64, intent: bool) -> Result<Option<abi::Present>, CaseError> {
    libbreenix::graphics::take_over_display()
        .map_err(|e| fail_msg(format!("take display: {e:?}")))?;
    let mut modes = abi::Modes::ZERO;
    let result = gpu::call_with(abi::op::MODES, &mut modes);
    ensure(result == 0, || format!("MODES: {}", errno(result)))?;
    ensure((modes.current as usize) < modes.modes.len()+modes.extra_modes.len() && modes.current < modes.count, || "MODES: invalid current mode".to_string())?;
    let mode = modes.current_mode().expect("MODES current index is listed");
    let (_, source_record) = read(source, 1, 1)?;
    let w = u32_at(&source_record, record::TARGET_WIDTH);
    let h = u32_at(&source_record, record::TARGET_HEIGHT);
    if w > mode.width || h > mode.height {
        ensure(u32_at(&source_record, record::FLAGS) & 1 == 0,
            || "oversized source was bound as scanout".to_string())?;
        return Ok(None);
    }
    let (source_pixels, _) = read(source, w, h)?;
    let want = Canvas { w, h, px: source_pixels };
    let composed = w != mode.width || h != mode.height;
    let target = if composed {
        scanout_target(u32_at(&source_record, record::FORMAT), mode.width, mode.height)?
    } else { source };
    let result = (|| {
        if composed {
            let mut stream = scene(target, 0xff181512, &[]);
            encode::copy(&mut stream, source, [0, 0, w, h], target, [0, 0]);
            frame(ctx, &stream)?;
        }
        let (ret, present) = gpu::present(ctx, target);
        ensure(ret == 0 && present.fence != 0 && present.answer == native_success()?,
            || format!("PRESENT view: {} fence={} answer={:#x}", errno(ret), present.fence, present.answer))?;
        wait_ok(ctx, present.fence, 0)?;
        let (pixels, actual) = read(0, w, h)?;
        let comparison = want.compare(&pixels, "scanout source rectangle");
        if comparison.is_ok() { breenix_suite::suite::screen_judged_readback(&pixels, &actual); }
        if intent { let _ = breenix_suite::suite::judged_readback_owned(pixels, w, h); }
        comparison?;
        ensure(u32_at(&actual, record::TARGET_WIDTH) == mode.width
            && u32_at(&actual, record::TARGET_HEIGHT) == mode.height
            && u32_at(&actual, record::FLAGS) & 1 == 1
            && u64_at(&actual, record::PRESENT_FENCE) == present.fence,
            || "view lost display geometry or completed present".to_string())?;
        let source_id = u64_at(&source_record, record::RESOURCE);
        let bound_id = u64_at(&actual, record::RESOURCE);
        ensure((source_id == bound_id) != composed,
            || "source and scanout identities disagree with the viewing copy".to_string())?;
        Ok(Some(present))
    })();
    if composed { let _ = gpu::resource_destroy(target); }
    result
}

/// A frame for target `t`: clear to `bg`, then each rectangle in its colour.
pub fn scene(t: u64, bg: u32, rects: &[([i32; 4], u32)]) -> Vec<u32> {
    let mut s = Vec::new();
    encode::begin(&mut s, t);
    encode::clear(&mut s, bg);
    for (r, c) in rects {
        encode::draw(&mut s, pipeline::SOLID, *c, &[*r]);
    }
    s
}

/// The canvas `scene` must produce.
pub fn scene_canvas(w: u32, h: u32, bg: u32, rects: &[([i32; 4], u32)]) -> Canvas {
    let mut c = Canvas::new(w, h);
    c.clear(bg);
    for (r, col) in rects {
        c.rect(*r, *col);
    }
    c
}

/// Arm a test-control point for any target.
pub fn arm(point: u32, param: u64) -> Result<(), CaseError> {
    let r = gpu::tc_arm(point, 0, param);
    ensure(r == 0, || format!("arming test-control point {point} returned {}", errno(r)))
}

pub fn fired(point: u32) -> u64 {
    gpu::tc_fired(point).unwrap_or(u64::MAX)
}

pub fn counters(ctx: u64) -> Result<abi::Counters, CaseError> {
    let (r, c) = gpu::counters(ctx);
    ensure(r == 0, || format!("COUNTERS returned {}", errno(r)))?;
    Ok(c)
}

/// Pass when everything before it did.
pub fn pass() -> CaseResult {
    Ok(())
}

/// Native observation values required by gpu.md section 1.8, ruling 47.
/// Kept in the suite, independent of the kernel's encoder and status translation.
pub use breenix_suite::suite_gpu_backend::BackendValues;

pub fn backend_values(backend: u32) -> Result<BackendValues, CaseError> {
    breenix_suite::suite_gpu_backend::backend_values(backend)
        .ok_or_else(|| fail_msg(format!("unknown observation backend {backend}")))
}

pub fn native_success() -> Result<u32, CaseError> {
    Ok(backend_values(caps()?.backend)?.success)
}

pub fn observation_backend(rec: &[u8; record::SIZE]) -> Result<BackendValues, CaseError> {
    let backend = u32_at(rec, record::BACKEND);
    ensure(backend == caps()?.backend, || "observation backend differs from CAPS".to_string())?;
    let values = backend_values(backend)?;
    let surface = u64_at(rec, 136);
    let mob = u64_at(rec, 144);
    if backend == abi::backend::VIRGL || backend == abi::backend::GK208 {
        ensure(surface == 0 && mob == 0, || "non-SVGA record names an SVGA readback surface or MOB".to_string())?;
    } else {
        ensure(surface != 0 && mob != 0 && surface != u64_at(rec, record::RESOURCE),
            || "SVGA readback lacks its dedicated surface and MOB identities".to_string())?;
    }
    for (at, expected) in [(record::READBACK_KIND, values.readback),
        (record::READBACK_STATUS, values.success), (152, values.copy),
        (156, if values.copy == 0 { 0 } else { values.success })] {
        ensure(u32_at(rec, at) == expected,
            || format!("backend {backend} record[{at}]={} expected {expected}", u32_at(rec, at)))?;
    }
    Ok(values)
}
