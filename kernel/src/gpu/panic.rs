//! Terminal GPU diagnostics for ruling 40 (#1749). Preparation uses the normal
//! core; presentation uses preallocated requests outside that core.
//! Pixels are rendered by bitmap_text, not by a CPU framebuffer copy.
use super::*;
use super::panic_layout::Layout;
use alloc::boxed::Box;
use core::sync::atomic::{AtomicPtr, AtomicUsize};
#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
use core::sync::atomic::AtomicU8;
#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
use noto_sans_mono_bitmap::{get_raster, FontWeight, RasterHeight};
use virgl::emergency::{Command, Queue};
#[cfg(target_arch = "x86_64")]
mod native;

const COLS: usize = 80;
const ROWS: usize = 32;
const CELLS: usize = COLS * ROWS;
const BG: u32 = 0xff6e1216;
const FG: u32 = 0xffffebeb;
/// The glyph each cell was given, kept apart from the draw requests that carry it.
#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
static SHOWN: [AtomicU8; CELLS] = [const { AtomicU8::new(b' ') }; CELLS];
#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
static INITIALIZED: AtomicBool = AtomicBool::new(false);
#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
static PREPARATION_FINISHED: AtomicBool = AtomicBool::new(false);
static TERMINAL: AtomicBool = AtomicBool::new(false);
/// Fatal takeover intentionally ends scheduler progress for the rest of this boot.
pub fn terminal() -> bool {
    TERMINAL.load(Ordering::Acquire)
}

/// Stop a peer at its next timer interrupt after its raw device access drains.
/// Let an interrupted Access finish before parking its CPU.
pub(crate) fn stop_if_terminal() {
    if !terminal() {
        return;
    }
    let cpu = arch::cpu_id();
    if USERS[cpu].load(Ordering::SeqCst) == 0 {
        park();
    }
}

static VALID: AtomicBool = AtomicBool::new(false);
static STATE: AtomicPtr<Screen> = AtomicPtr::new(core::ptr::null_mut());
static USERS: [AtomicUsize; arch::MAX_CPUS] =
    [const { AtomicUsize::new(0) }; arch::MAX_CPUS];

pub fn park() -> ! {
    arch::park()
}

/// Normal users stop even when a panicking CPU stranded the mutex they need.
pub(super) fn lock<T>(mutex: &spin::Mutex<T>) -> spin::MutexGuard<'_, T> {
    loop {
        if TERMINAL.load(Ordering::SeqCst) {
            park();
        }
        if let Some(guard) = mutex.try_lock() {
            if TERMINAL.load(Ordering::SeqCst) {
                park();
            }
            return guard;
        }
        core::hint::spin_loop();
    }
}

/// Acquire an IRQ-safe console lock without spinning past terminal takeover.
pub(super) fn lock_irq<T>(
    mutex: &crate::irq_safe_mutex::IrqSafeMutex<T>,
) -> crate::irq_safe_mutex::IrqSafeMutexGuard<'_, T> {
    loop {
        if TERMINAL.load(Ordering::SeqCst) {
            park();
        }
        if let Some(guard) = mutex.try_lock() {
            if TERMINAL.load(Ordering::SeqCst) {
                park();
            }
            return guard;
        }
        core::hint::spin_loop();
    }
}

/// Count raw queue/transport accesses and state publication, outside allocating
/// operations. Nesting is counted; preemption pins the counter to its CPU.
/// A panicking CPU can abandon its own operation partway through publication:
/// terminal output reads the actual avail index and uses disjoint descriptors.
pub(crate) struct Access(Option<usize>);
impl Access {
    pub(crate) fn enter() -> Self {
        // Probe-error recovery can run before per-CPU initialization; no panic
        // screen or competing producer exists at that point.
        if !crate::per_cpu::is_initialized() {
            return Self(None);
        }
        crate::per_cpu::preemption_hold();
        let cpu = arch::cpu_id();
        USERS[cpu].fetch_add(1, Ordering::SeqCst);
        if TERMINAL.load(Ordering::SeqCst) {
            USERS[cpu].fetch_sub(1, Ordering::SeqCst);
            // Keep interrupted DMA owners on their stacks, including reset's Device.
            park();
        }
        Self(Some(cpu))
    }
}
/// Exception recovery abandons the current stack, so its Access guards cannot drop.
/// Called with IRQs masked before switching to the idle stack.
#[cfg(target_arch = "aarch64")]
pub(crate) fn abandon_accesses() {
    let cpu = arch::cpu_id();
    let count = USERS[cpu].swap(0, Ordering::SeqCst);
    for _ in 0..count {
        crate::per_cpu::preemption_release();
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        if let Some(cpu) = self.0 {
            USERS[cpu].fetch_sub(1, Ordering::SeqCst);
            crate::per_cpu::preemption_release();
        }
    }
}

#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
pub(super) fn initialized() {
    INITIALIZED.store(true, Ordering::Release);
}

pub(super) fn invalidate() {
    VALID.store(false, Ordering::Release);
}

/// Adapter-local recovery also revokes prepared requests, even when the
/// shared core epoch survives the attributed submission error.
#[cfg(target_arch = "x86_64")]
pub(crate) fn native_reset() {
    invalidate();
    console::native_panic_reset();
}

struct Screen {
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    text_layout: Layout,
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    observed: AtomicBool,
    console: console::Console,
    queue: Queue,
    draws: Vec<Command>,
    // (draw request, source-x word) for each cell, in row order.
    glyphs: Vec<(usize, usize)>,
    bind: Command,
    flush: Command,
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    reads: [Command; 2],
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    backing: Arc<Pages>,
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    first: Pages,
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    pitch: usize,
}

/// The private console on SVGA, kept for the reset epoch it was built in.
static SVGA_CONSOLE: spin::Mutex<Option<console::Console>> = spin::Mutex::new(None);

/// SVGA has no terminal queue, so no panic screen: refuse it. The console's atlas is still
/// transferred (MODES' `console_fixture_bytes`), once per reset epoch, and the console is
/// kept undrawn, so the epoch's later attempts return without building another.
fn keep_svga_atlas() -> Result<(), i64> {
    let epoch = with_core(|core| core.epoch).ok_or(EIO)?;
    if SVGA_CONSOLE.lock().as_ref().is_some_and(|c| c.epoch == epoch) {
        return Err(EIO);
    }
    // Released outside the lock: dropping it destroys its context.
    let stale = SVGA_CONSOLE.lock().take();
    drop(stale);
    let c = console::Console::new()?;
    *SVGA_CONSOLE.lock() = Some(c);
    Err(EIO)
}

/// Called after console handoff, again when the console recovers from a reset. A private context keeps ordinary console draws out of the panic state.
pub(super) fn prepare() -> Result<(), i64> {
    if VALID.load(Ordering::Acquire) {
        return Ok(());
    }
    if with_core(|core| matches!(core.dev, Some(dev::Device::Svga(_)))).ok_or(EIO)? {
        return keep_svga_atlas();
    }
    #[cfg(target_arch = "x86_64")]
    if dev::backend() == abi::backend::GK208 {
        return native::prepare();
    }
    let queue = with_core(|core| match core.dev.as_ref()? {
        dev::Device::Virgl(device) => Some(device.terminal_queue()),
        dev::Device::Svga(_) => None,
        #[cfg(target_arch = "x86_64")]
        dev::Device::Gk208(_) => None,
    })
    .flatten()
    .ok_or(EIO)?;
    let mut c = console::Console::new()?;
    c.draw()?;
    let mut objects = with_core(|core| {
        core.contexts.get(&c.context).ok_or(EIO)?.objects.try_copy().ok_or(ENOMEM)
    }).ok_or(ENODEV)??;
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    let (backing, pitch) = with_core(|core| {
        let r = core.resources.get(&c.target)?;
        Some((r.backing.clone(), r.pitch as usize))
    })
    .flatten()
    .ok_or(EIO)?;
    let text_layout = Layout::new(c.glyph_width, c.width, c.height).map_err(|_| EIO)?;
    let mut stream = Vec::new();
    stream.try_reserve_exact(7 + abi::draw::HEADER + abi::draw::INSTANCE * CELLS)
        .map_err(|_| ENOMEM)?;
    stream::encode::begin(&mut stream, c.target as u64);
    stream::encode::clear(&mut stream, BG);
    let mut instances = Vec::new();
    instances.try_reserve_exact(CELLS).map_err(|_| ENOMEM)?;
    for row in 0..ROWS {
        for col in 0..COLS {
            let x = 40 + col as u32 * text_layout.cell_width;
            let y = 32 + row as u32 * text_layout.cell_height;
            let mut params = [0; 16];
            params[..8].copy_from_slice(&[x, y, 0, 0, c.glyph_width, 16, text_layout.scale, 1]);
            instances.push(abi::draw::Instance {
                rect: [
                    x as i32,
                    y as i32,
                    (x + text_layout.cell_width) as i32,
                    (y + 16 * text_layout.scale) as i32,
                ],
                params,
            });
        }
    }
    abi::draw::encode(
        &mut stream,
        abi::pipeline::BITMAP_TEXT,
        FG,
        c.atlas as u64,
        0,
        0,
        &instances,
    );
    let mut enc = encode::Enc::new();
    encode::translate(
        &mut enc,
        &mut objects,
        stream.as_slice(),
        &c,
        encode::Extras {
            vertex_buffer: c.vertices,
            scratch: [c.scratch, 0],
            data: 0,
            data_width: 0,
            flip_y: FLIP_Y,
            corrupt: None,
            suppress: None,
            swap: None,
        },
    );
    let chunks = enc.finish().ok_or(ENOMEM)?;
    let mut draws = Vec::new();
    draws.try_reserve_exact(chunks.len()).map_err(|_| ENOMEM)?;
    let mut glyphs = Vec::new();
    glyphs.try_reserve_exact(CELLS).map_err(|_| ENOMEM)?;
    for words in chunks {
        let mut at = 0;
        while at < words.len() {
            let header = words.word(at);
            let len = (header >> 16) as usize;
            // The catalogue encoder's SET_CONSTANT_BUFFER carries shader/index,
            // then params; param 2 is the atlas x origin (encode::translate).
            if header & 0xff == wire::ccmd::SET_CONSTANT_BUFFER && len == 34 {
                if glyphs.len() == CELLS { return Err(EIO); }
                glyphs.push((draws.len(), at + 5));
            }
            at += 1 + len;
        }
        let fence = with_core(|core| core.device_fence()).ok_or(EIO)?;
        draws.push(Command::new(virgl::submit(
            Tag::Background,
            c.context,
            Some(fence),
            words,
        ).ok_or(ENOMEM)?));
    }
    if glyphs.len() != CELLS {
        return Err(EIO);
    }
    let fences = with_core(|core| {
        [
            core.device_fence(),
            core.device_fence(),
            core.device_fence(),
        ]
    })
    .ok_or(EIO)?;
    let bind = Command::new(virgl::set_scanout(
        Tag::Background,
        c.context,
        c.target,
        c.width,
        c.height,
    ).ok_or(ENOMEM)?);
    let flush = Command::new(virgl::flush_resource(
        Tag::Background,
        c.context,
        fences[0],
        c.target,
        c.width,
        c.height,
    ).ok_or(ENOMEM)?);
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    let read = |i: usize| {
        virgl::transfer_from_host(
            Tag::Background,
            c.context,
            fences[i],
            c.target,
            backing.clone(),
            0,
            0,
            c.width,
            c.height,
            0,
            pitch as u32,
        ).map(Command::new).ok_or(ENOMEM)
    };
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    let reads = [read(1)?, read(2)?];
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    let first = Pages::new(backing.count()).ok_or(ENOMEM)?;
    let screen = Box::into_raw(Box::try_new(Screen {
        #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
        text_layout,
        #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
        observed: AtomicBool::new(false),
        console: c,
        queue,
        draws,
        glyphs,
        bind,
        flush,
        #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
        reads,
        #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
        backing,
        #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
        first,
        #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
        pitch,
    }).map_err(|_| ENOMEM)?);
    let old = with_core(|core| {
        // Publication shares the reset decision's lock, so stale resources cannot
        // be republished after reset invalidation.
        if core.epoch != unsafe { (*screen).console.epoch } {
            return None;
        }
        let _access = Access::enter();
        let old = STATE.swap(screen, Ordering::AcqRel);
        VALID.store(true, Ordering::Release);
        Some(old)
    })
    .flatten();
    match old {
        Some(old) if !old.is_null() => unsafe {
            drop(Box::from_raw(old));
        },
        Some(_) => {}
        None => {
            unsafe {
                drop(Box::from_raw(screen));
            }
            return Err(EIO);
        }
    }
    Ok(())
}

/// The red screen's text layout. Input bytes are text, not pixel data.
impl Screen {
    fn line(&self, row: usize, text: &[u8]) {
        for (column, &byte) in text.iter().take(COLS).enumerate() {
            let glyph = if (32..=126).contains(&byte) {
                byte
            } else {
                b'?'
            };
            let (request, word) = self.glyphs[row * COLS + column];
            self.draws[request].patch(word, (glyph - 32) as u32 * self.console.glyph_width);
            #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
            SHOWN[row * COLS + column].store(glyph, Ordering::Relaxed);
        }
    }
    fn show(
        &self,
        title: &str,
        headline: &str,
        details: &[(&str, &str)],
        stage: &str,
        log: &[u8],
        deadline: u64,
    ) -> bool {
        layout(|row, text| self.line(row, text), title, headline, details, stage, log);
        self.draws.iter().all(|c| self.queue.exec(c, deadline))
            && self.queue.exec(&self.bind, deadline)
            && self.queue.exec(&self.flush, deadline)
    }
    /// The pixel the layout above puts at (x, y): each cell's glyph at its prepared scale,
    /// coverage-blended (gpu.md section 2) like the suite's console check.
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    fn expected(&self, x: usize, y: usize) -> u32 {
        expected(self.text_layout, x, y)
    }

    /// Device readback of the bound panic target (gpu-abi.md, READBACK's two-poison
    /// observation), then each of the target's pixels against `expected`. Returns the
    /// mismatch count and the first mismatch when the two reads agree.
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    fn observe(&self, deadline: u64) -> Option<(u64, Option<(usize, usize, u32, u32)>)> {
        let bytes = self.pitch * self.console.height as usize;
        let mut a = [0u8; PAGE];
        let mut b = [0u8; PAGE];
        for pass in 0..2 {
            self.backing
                .fill(0, bytes, if pass == 0 { POISON } else { !POISON });
            self.backing.maintain(0, bytes, false);
            if !self.queue.exec(&self.reads[pass], deadline) {
                return None;
            }
            self.backing.maintain(0, bytes, true);
            for offset in (0..bytes).step_by(PAGE) {
                if arch::counter() >= deadline {
                    return None;
                }
                let n = (bytes - offset).min(PAGE);
                self.backing.read(offset, &mut a[..n]);
                if pass == 0 {
                    self.first.write(offset, &a[..n]);
                } else {
                    self.first.read(offset, &mut b[..n]);
                    if a[..n] != b[..n] {
                        return None;
                    }
                }
            }
        }
        let mut mismatches = 0;
        let mut first = None;
        for offset in (0..bytes).step_by(PAGE) {
            if arch::counter() >= deadline {
                return None;
            }
            let n = (bytes - offset).min(PAGE);
            self.first.read(offset, &mut a[..n]);
            for (i, px) in a[..n].chunks_exact(4).enumerate() {
                let at = offset + i * 4;
                let (x, y) = (at % self.pitch / 4, at / self.pitch);
                if x >= self.console.width as usize {
                    continue;
                }
                let got = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                let want = self.expected(x, y);
                if got != want {
                    mismatches += 1;
                    first.get_or_insert((x, y, got, want));
                }
            }
        }
        (arch::counter() < deadline).then_some((mismatches, first))
    }
}
fn layout(mut emit: impl FnMut(usize, &[u8]), title: &str, headline: &str,
    details: &[(&str, &str)], stage: &str, log: &[u8]) {
    emit(0, title.as_bytes());
    for (i, chunk) in headline.as_bytes().chunks(COLS).take(3).enumerate() {
        emit(2 + i, chunk);
    }
    for (i, (label, value)) in details.iter().take(3).enumerate() {
        let mut line = Line::new();
        let _ = core::fmt::write(&mut line, format_args!("{label}: {value}"));
        emit(6 + i, line.as_str().as_bytes());
    }
    emit(10, stage.as_bytes());
    emit(11, b"Recent kernel log (serial is the panic record):");
    // Match the diagnostics screen's tail selection without allocating strings.
    let mut end = log.len();
    while end > 0 && matches!(log[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    let mut start = end;
    let mut lines = 1;
    while start > 0 {
        start -= 1;
        if log[start] == b'\n' {
            if lines == 20 {
                start += 1;
                break;
            }
            lines += 1;
        }
    }
    for (i, line) in log[start..end].split(|b| *b == b'\n').take(20).enumerate() {
        emit(12 + i, line);
    }
}

#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
fn expected(layout: Layout, x: usize, y: usize) -> u32 {
    let scale = layout.scale as usize;
    let (cw, ch) = (layout.cell_width as usize, layout.cell_height as usize);
    if x < 40 || y < 32 {
        return BG;
    }
    let (column, row) = ((x - 40) / cw, (y - 32) / ch);
    let (dx, dy) = ((x - 40) % cw / scale, (y - 32) % ch / scale);
    if column >= COLS || row >= ROWS || dy >= 16 {
        return BG;
    }
    let glyph = SHOWN[row * COLS + column].load(Ordering::Relaxed);
    let a = get_raster(glyph as char, FontWeight::Regular, RasterHeight::Size16)
        .and_then(|r| r.raster().get(dy).and_then(|l| l.get(dx)).copied())
        .unwrap_or(0) as u32;
    let (f, b) = (FG.to_le_bytes(), BG.to_le_bytes());
    let mut out = [0u8; 4];
    for i in 0..4 {
        out[i] = ((f[i] as u32 * a + b[i] as u32 * (255 - a) + 127) / 255) as u8;
    }
    u32::from_le_bytes(out)
}

struct Line {
    bytes: [u8; COLS * 3],
    len: usize,
    limit: usize,
}
impl Line {
    fn new() -> Self {
        Self {
            bytes: [0; COLS * 3],
            len: 0,
            limit: COLS,
        }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("?")
    }
}
impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes().take(self.limit - self.len) {
            self.bytes[self.len] = if b.is_ascii() { b } else { b'?' };
            self.len += 1;
        }
        Ok(())
    }
}

/// Terminal, single-owner path. A failed or unresponsive device leaves serial as
/// the record; resources and requests remain pinned, including after a timeout.
pub fn show(title: &str, headline: &str, details: &[(&str, &str)], stage: &str, log: &[u8]) {
    // Terminal ownership cannot be preempted by the peer-parking tick hook.
    // The fatal x86 caller leaves IRQs masked and parks after the attempt.
    #[cfg(target_arch = "x86_64")]
    unsafe { crate::arch_disable_interrupts(); }
    #[cfg(target_arch = "x86_64")]
    if dev::backend() == abi::backend::GK208 {
        native::show(title, headline, details, stage, log);
        return;
    }
    if TERMINAL.swap(true, Ordering::SeqCst) {
        return;
    }
    let cpu = arch::cpu_id();
    let frequency = arch::frequency_hz();
    let drain = arch::counter() + frequency / 10;
    while USERS
        .iter()
        .enumerate()
        .any(|(i, n)| i != cpu && n.load(Ordering::SeqCst) != 0)
    {
        if arch::counter() >= drain {
            return;
        }
        core::hint::spin_loop();
    }
    if !VALID.load(Ordering::Acquire) {
        return;
    }
    let screen = STATE.load(Ordering::Acquire);
    if screen.is_null() {
        return;
    }
    // SAFETY: the terminal latch excludes preparation and normal device writers.
    // This CPU owns the published state and retains it for post-mortem inspection.
    let s = unsafe { &*screen };
    let deadline = arch::counter() + frequency * 2;
    if !(s.queue.drain(deadline) && s.show(title, headline, details, stage, log, deadline)) {
        #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
        report(s, false, deadline);
        return;
    }
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    report(s, true, deadline);
}

/// The capture build's screen check, on serial after the panic record.
#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
fn report(s: &Screen, shown: bool, deadline: u64) {
    let result = if shown { s.observe(deadline) } else { None };
    s.observed.store(result.is_some(), Ordering::Release);
    #[cfg(target_arch = "aarch64")]
    let mut line = crate::serial_line::Line::unattributed();
    #[cfg(target_arch = "x86_64")]
    let mut line = crate::capture::record::Writer::new();
    line.text("[GPU_PANIC_SCREEN shown=");
    line.dec(shown as u64);
    line.text(" observed=");
    line.dec(result.is_some() as u64);
    if let Some((mismatches, first)) = result {
        line.text(" pixels=");
        line.dec(s.console.width as u64 * s.console.height as u64);
        line.text(" mismatches=");
        line.dec(mismatches);
        if let Some((x, y, got, want)) = first {
            line.text(" first=");
            line.dec(x as u64);
            line.text(",");
            line.dec(y as u64);
            line.text(" got=");
            #[cfg(target_arch = "aarch64")]
            line.hex32(got);
            #[cfg(target_arch = "x86_64")]
            line.hex(u64::from(got));
            line.text(" want=");
            #[cfg(target_arch = "aarch64")]
            line.hex32(want);
            #[cfg(target_arch = "x86_64")]
            line.hex(u64::from(want));
        }
    }
    line.text("]");
    #[cfg(target_arch = "aarch64")]
    line.newline();
    #[cfg(target_arch = "x86_64")]
    line.text("\r\n");
}

#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
pub fn test_ready() -> bool {
    #[cfg(target_arch = "x86_64")]
    { return native::ready(); }
    #[cfg(target_arch = "aarch64")]
    { !arch::is_qemu()
        || (INITIALIZED.load(Ordering::Acquire)
            && (DOORBELL.load(Ordering::Acquire) == 0
                || (console::active() && PREPARATION_FINISHED.load(Ordering::Acquire)))) }
}

#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
pub fn test_with_locks(f: impl FnOnce()) {
    let Some(_core) = CORE.try_lock() else {
        return;
    };
    console::panic_with_lock(|| {
        arch::with_framebuffer_lock(f);
    });
}

#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
pub(super) fn preparation_finished() {
    PREPARATION_FINISHED.store(true, Ordering::Release);
}

#[cfg(all(target_arch = "x86_64", any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance")))]
pub(super) fn preparation_finished_reset() {
    PREPARATION_FINISHED.store(false, Ordering::Release);
}

/// The x86 fatal caller has already emitted its authoritative serial capture.
#[cfg(target_arch = "x86_64")]
pub fn show_panic(info: &core::panic::PanicInfo, recent: &[u8]) {
    let mut headline = Line::new();
    headline.limit = COLS * 3;
    let _ = core::fmt::write(&mut headline, format_args!("{}", info.message()));
    let mut location = Line::new();
    if let Some(at) = info.location() {
        let _ = core::fmt::write(&mut location, format_args!("{}:{}:{}", at.file(), at.line(), at.column()));
    }
    show("KERNEL PANIC", headline.as_str(), &[("Location", location.as_str())],
        crate::console::splash::current_stage_name(), recent);
}
