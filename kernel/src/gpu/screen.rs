//! The kernel's screen on the core's display (`docs/console/contract.md` section 8, ruling F25):
//! one display-sized scanout target the core shows whenever no process owns the display.
//!
//! The screen console draws on the CPU into its shadow and copies the rows that changed into
//! this target's guest backing (`write`); `present` uploads those rows (TRANSFER_TO_HOST_3D on
//! VirGL; SVGA updates the surface from its backing), binds the target to scanout 0 when it is
//! not the binding, and flushes them. Display owners render their own GPU targets.
//!
//! A read-back (`settle`) presents the whole screen, requires the target to be the completed
//! binding of scanout 0, then reads the target back from the device into the backing, so what
//! the console then reads (`read`) is what the device scans out. VirGL poisons the backing and
//! transfers into it; SVGA, whose surface may still take its pixels from that backing, copies
//! the target into a poisoned read-back surface and writes the backing from that.
//!
//! The entries run inside a display transition, which serializes users of the target; the
//! spin lock only moves it in and out, and device waits run without it.

use super::*;
use core::ops::Range;
use display::Binding;

/// The admitted device's kernel mode and the backing reserved for that extent.
#[derive(Clone)]
struct Backing {
    mode: abi::Mode,
    pages: Arc<Pages>,
}

static BACKING: crate::irq_safe_mutex::IrqSafeMutex<Option<Backing>> = crate::irq_safe_mutex::IrqSafeMutex::new(None);
static MODE: AtomicU32 = AtomicU32::new(display::KERNEL_MODE as u32);

pub(super) fn mode_index() -> u32 { MODE.load(Ordering::Acquire) }
static TARGET: crate::irq_safe_mutex::IrqSafeMutex<Option<Target>> = crate::irq_safe_mutex::IrqSafeMutex::new(None);
/// The device resource of the kernel's screen, for MODES' `console_resource`.
static RESOURCE: AtomicU64 = AtomicU64::new(0);
/// Completed presents of the kernel's screen, for MODES' `console_draws`.
static PRESENTS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "x86_64")]
static SAMPLED_READBACK: AtomicBool = AtomicBool::new(false);

/// The target in the device: the private context it was created in, in one reset epoch.
struct Target {
    epoch: u64,
    context: u32,
    handle: u64,
    id: u32,
    pages: Arc<Pages>,
    mode: abi::Mode,
}

impl Target {
    fn new() -> Result<Target, i64> {
        open().ok_or(ENOMEM)?;
        let backing = super::panic::lock_irq(&BACKING).clone().ok_or(ENODEV)?;
        Self::create(&backing)
    }

    fn create(backing: &Backing) -> Result<Target, i64> {
        let mode = backing.mode;
        let pages = backing.pages.clone();
        let (handle, _) = create_kernel_context()?;
        let (context, epoch) = match with_core(|c| Some((c.ctx_of(0, handle)?, c.epoch))).flatten() {
            Some(found) => found,
            None => {
                destroy_context(0, handle);
                return Err(EIO);
            }
        };
        let id = match console::resource_with(context, kind::TARGET, format::B8G8R8A8, mode.width, mode.height, true, pages) {
            Ok(id) => id,
            Err(e) => {
                destroy_context(0, handle);
                return Err(e);
            }
        };
        Ok(Target { epoch, context, handle, id, pages: backing.pages.clone(), mode })
    }

    fn live(&self) -> bool {
        with_core(|c| {
            c.epoch == self.epoch
                && c.contexts.get(&self.context).is_some_and(|x| x.state == CtxState::Live && x.device_alive)
                && c.resources.get(&self.id).is_some_and(|r| !r.lost)
        })
        .unwrap_or(false)
    }

    /// Whether the display shows this target: the completed, known binding of scanout 0.
    fn bound(&self) -> bool {
        with_core(|c| c.display.known && c.display.binding.is_some_and(|b| b.id == self.id)).unwrap_or(false)
    }

    /// Run fenced request `build` in the target's context and require its answer.
    fn fenced(&self, build: impl FnOnce(Tag, u64) -> Option<Request>) -> Result<Done, i64> {
        let fence = with_core(|c| c.device_fence()).ok_or(ENODEV)?;
        let d = exec_ok(|t| build(t, fence), self.context, &[self.id])?;
        if !d.matches_fence(fence) {
            return Err(EIO);
        }
        Ok(d)
    }

    /// Upload pixel rows `rows` of the backing.
    fn upload(&self, rows: Range<u32>) -> Result<(), i64> {
        if rows.is_empty() {
            return Ok(());
        }
        let pages = &self.pages;
        let pitch = pitch(self.mode.width as usize);
        let offset = rows.start as usize * pitch;
        pages.maintain(offset, rows.len() * pitch, false);
        let fence = with_core(|c| c.device_fence()).ok_or(ENODEV)?;
        let serial = with_core(|c| c.serial()).ok_or(ENODEV)?;
        let req = dev::transfer_to_host(
            Tag::Sync(serial),
            self.context,
            fence,
            self.id,
            pages.clone(),
            0,
            rows.start,
            self.mode.width,
            rows.len() as u32,
            offset as u64,
            pitch as u32,
        ).ok_or(EIO)?;
        let d = exec_req(serial, req, self.context, &[self.id], &[])?;
        if !dev::ok(d.answer) || !d.matches_fence(fence) {
            return Err(EIO);
        }
        with_core(|c| {
            if let Some(r) = c.resources.get_mut(&self.id) {
                r.last = Some(LastWrite {
                    ctx: self.context,
                    device_ctx: dev::context_id(self.context),
                    fence: d.echoed,
                    serial,
                    answer: d.answer,
                    kind: dev::upload_kind(),
                });
                r.generation += 1;
                r.invalid = false;
            }
        });
        Ok(())
    }

    /// Show rows `rows` of the bound target.
    fn flush(&self, rows: Range<u32>) -> Result<(), i64> {
        if rows.is_empty() {
            return Ok(());
        }
        let (id, context, len) = (self.id, self.context, rows.len() as u32);
        self.fenced(|t, fence| dev::flush_rect(t, context, fence, id, 0, rows.start, self.mode.width, len)).map(drop)
    }

    /// Show the kernel's screen: bind it, the first time ending the firmware framebuffer's
    /// part (`console::retire_firmware`, then `console::handed_off` once a frame is shown).
    fn show(&self) -> Result<(), i64> {
        let change = with_core(|c| c.display.mode != mode_index()).unwrap_or(false);
        #[cfg(target_arch = "x86_64")]
        let change = change || crate::gk208::console_state().is_some_and(|(mode, _, _, _)| {
            (mode.width, mode.height) != (self.mode.width, self.mode.height)
        });
        if change {
            display::activate_mode(mode_index())?;
        }
        console::retire_firmware();
        self.bind(Binding { id: self.id, fence: 0, answer: 0 })?;
        console::handed_off();
        Ok(())
    }
}

include!("screen_bind.rs");

impl Drop for Target {
    fn drop(&mut self) {
        with_core(|c| {
            if let Some(r) = c.resources.get_mut(&self.id) {
                r.dropped = true;
            }
            c.unhold(self.id);
        });
        if self.handle != 0 {
            destroy_context(0, self.handle);
        }
        let _ = RESOURCE.compare_exchange(self.id as u64, 0, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// The target, taken out of its slot for the length of one transition.
struct Lease(Option<Target>);

impl Lease {
    fn take() -> Lease {
        Lease(super::panic::lock_irq(&TARGET).take())
    }

    /// The live target, created (and its whole backing uploaded) when the slot is empty or
    /// a reset lost it.
    fn ensure(&mut self) -> Result<&Target, i64> {
        if self.0.as_ref().is_none_or(|t| !t.live()) {
            self.0 = None;
            let target = Target::new()?;
            target.upload(0..target.mode.height)?;
            RESOURCE.store(target.id as u64, Ordering::Release);
            self.0 = Some(target);
        }
        self.0.as_ref().ok_or(EIO)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // Releasing a displaced target may wait for the device: drop it after the lock.
        let displaced = {
            let mut slot = super::panic::lock_irq(&TARGET);
            core::mem::replace(&mut *slot, self.0.take())
        };
        drop(displaced);
    }
}

/// Bytes from one row of the backing to the next: the pitch the core records for its target,
/// which every reader of the scanout goes by.
pub fn pitch(width: usize) -> usize {
    console::pitch_of(kind::TARGET, format::B8G8R8A8, width as u32) as usize
}

fn allocate(mode: abi::Mode) -> Result<Backing, i64> {
    let bytes = pitch(mode.width as usize) * mode.height as usize;
    let pages = Arc::try_new(Pages::new(bytes.div_ceil(PAGE)).ok_or(ENOMEM)?).map_err(|_| ENOMEM)?;
    Ok(Backing { mode, pages })
}

pub fn geometry() -> Option<(usize, usize)> {
    let mode = super::panic::lock_irq(&BACKING).as_ref()?.mode;
    Some((mode.width as usize, mode.height as usize))
}

/// First open reserves the boot backing. Later opens use the published extent.
pub fn open() -> Option<(usize, usize)> {
    if let Some(size) = geometry() { return Some(size); }
    let mode = with_core(|c| (c.status == abi::status::ADMITTED)
        .then_some(c.display.modes[display::KERNEL_MODE])).flatten()?;
    let fresh = allocate(mode).ok()?;
    {
        let mut slot = super::panic::lock_irq(&BACKING);
        if slot.is_none() { *slot = Some(fresh); }
    }
    let (width, height) = geometry()?;
    super::arch::set_screen(width as u32, height as u32);
    Some((width, height))
}

/// Under a canvas hold and an exclusive display transition. Prepare the
/// device resource before changing scanout. Keep the old target for rollback.
pub(super) fn change_mode(index: u32, mode: abi::Mode) -> Result<(), i64> {
    let old = mode_index();
    if index == old { return Ok(()); }
    let backing = allocate(mode)?;
    let target = Target::create(&backing)?;
    target.upload(0..mode.height)?;
    let mut lease = Lease::take();
    if let Err(error) = display::activate_mode(index)
        .and_then(|()| target.bind(Binding { id: target.id, fence: 0, answer: 0 }))
    {
        display::activate_mode(old)?;
        lease.ensure()?.show()?;
        return Err(error);
    }
    let displaced = super::panic::lock_irq(&BACKING).replace(backing);
    MODE.store(index, Ordering::Release);
    RESOURCE.store(target.id as u64, Ordering::Release);
    lease.0 = Some(target);
    drop(displaced);
    super::arch::set_screen(mode.width, mode.height);
    Ok(())
}

/// The first native owner/observer must inherit a completed core resource,
/// rather than the unregistered bootstrap allocation used before admission.
#[cfg(target_arch = "x86_64")]
pub(super) fn await_binding() -> Result<(), i64> {
    if dev::backend() != abi::backend::GK208 { return Ok(()); }
    crate::console::await_repaint();
    with_core(|c| c.display.known && c.display.binding.is_some_and(|b|
        c.resources.get(&b.id).is_some_and(|r| !r.lost && r.kind == kind::TARGET)))
        .filter(|&ready| ready).map(|_| ()).ok_or(EIO)
}

/// Copy `bytes` into the backing at byte `offset` (rows laid out at `pitch`).
pub fn write(offset: usize, bytes: &[u8]) {
    let current = super::panic::lock_irq(&BACKING).clone();
    if let Some(backing) = current {
        let len = pitch(backing.mode.width as usize) * backing.mode.height as usize;
        if offset.checked_add(bytes.len()).is_some_and(|end| end <= len) {
            backing.pages.write(offset, bytes);
        }
    }
}

/// Copy the completed scanout's backing (the console's after `settle`, or an
/// owner's pane for framebuffer ReadPixel) at byte `offset` into `out`.
pub fn read(offset: usize, out: &mut [u8]) {
    let pages = with_core(|c| {
        let b = c.display.binding.filter(|_| c.display.known)?;
        Some(c.resources.get(&b.id)?.backing.clone())
    }).flatten();
    if let Some(pages) = pages {
        if offset + out.len() <= pages.bytes() {
            pages.read(offset, out);
        }
    }
}

fn rows_of(lines: Range<usize>, height: u32) -> Range<u32> {
    (lines.start.min(height as usize) as u32)..(lines.end.min(height as usize) as u32)
}

/// The console's present of pixel rows `lines`, while no process owns the display. Returns
/// the number of the kernel screen's completed presents.
pub fn present(lines: Range<usize>) -> Result<u64, &'static str> {
    let _path = GpuPath::enter();
    let Some(_transition) = display::Transition::for_console() else {
        return Err("the display is owned or changing hands");
    };
    let mut lease = Lease::take();
    let target = lease.ensure().map_err(|_| "the GPU core could not create the screen's target")?;
    let rows = rows_of(lines, target.mode.height);
    target.upload(rows.clone()).map_err(|_| "the upload of the screen's rows failed")?;
    let shown = if target.bound() { target.flush(rows) } else { target.show() };
    shown.map_err(|_| "the screen's target was not shown")?;
    Ok(PRESENTS.fetch_add(1, Ordering::AcqRel) + 1)
}

/// Present the whole screen, then read the bound target back from the device into the
/// backing, through both poisons' first: the resource and the present number read.
pub fn settle() -> Result<(u32, u64), &'static str> {
    let _path = GpuPath::enter();
    let Some(_transition) = display::Transition::for_console() else {
        return Err("the display is owned or changing hands");
    };
    let mut lease = Lease::take();
    let target = lease.ensure().map_err(|_| "the GPU core could not create the screen's target")?;
    let (width, height) = (target.mode.width, target.mode.height);
    let pitch = pitch(width as usize);
    target.upload(0..height).map_err(|_| "the upload of the screen failed")?;
    let shown = if target.bound() { target.flush(0..height) } else { target.show() };
    shown.map_err(|_| "the screen's target was not shown")?;
    let flush = PRESENTS.fetch_add(1, Ordering::AcqRel) + 1;
    if !target.bound() {
        return Err("the screen's target is not the completed binding of scanout 0");
    }
    let pages = &target.pages;
    let band = (READBACK_BAND / pitch).max(1) as u32;
    // An uploaded SVGA surface may still use its MOB as the source of its pixels.
    // Poison only a separate destination, then GPU-copy the band before reading it back.
    let readback = if dev::is_svga() {
        Some(Arc::try_new(Pages::new((band as usize * pitch).div_ceil(PAGE))
            .ok_or("no frames for the screen's read-back surface")?)
            .map_err(|_| "screen read-back allocation")?)
    } else { None };
    #[cfg(target_arch = "x86_64")]
    let sample = !SAMPLED_READBACK.swap(true, Ordering::AcqRel);
    #[cfg(target_arch = "x86_64")]
    let mut difference = None;
    #[cfg(target_arch = "x86_64")]
    let mut observed = Vec::new();
    #[cfg(target_arch = "x86_64")]
    if sample {
        observed.try_reserve_exact(pitch).map_err(|_| "screen sample allocation")?;
        observed.resize(pitch, 0);
    }
    let mut y = 0;
    while y < height {
        let rows = band.min(height - y);
        let (offset, len) = (y as usize * pitch, rows as usize * pitch);
        let mut row = Vec::new();
        row.try_reserve_exact(pitch).map_err(|_| "screen readback row allocation")?;
        row.resize(pitch, 0);
        // Only a transfer into the backing itself poisons it: keep its band until that succeeds.
        let saved = match &readback {
            Some(_) => None,
            None => {
                let saved = Pages::new(len.div_ceil(PAGE)).ok_or("no frames to preserve the screen's read-back band")?;
                for n in 0..rows as usize {
                    pages.read(offset + n * pitch, &mut row);
                    saved.write(n * pitch, &row);
                }
                Some(saved)
            }
        };
        let (backing, transfer_offset) = match &readback {
            Some(band) => (band.clone(), 0),
            None => (pages.clone(), offset),
        };
        backing.fill(transfer_offset, len, POISON);
        backing.maintain(transfer_offset, len, false);
        let (id, context) = (target.id, target.context);
        let transferred = target
            .fenced(|t, fence| dev::transfer_from_host(t, context, fence, id, backing.clone(), 0, y, width, rows, transfer_offset as u64, pitch as u32));
        backing.maintain(transfer_offset, len, true);
        if transferred.is_err() {
            if let Some(saved) = &saved {
                for n in 0..rows as usize {
                    saved.read(n * pitch, &mut row);
                    pages.write(offset + n * pitch, &row);
                }
            }
            return Err("the device did not transfer the screen back");
        }
        #[cfg(target_arch = "x86_64")]
        if sample && difference.is_none() {
            if let Some(saved) = &saved {
                for n in 0..rows as usize {
                    saved.read(n * pitch, &mut row);
                    pages.read(offset + n * pitch, &mut observed);
                    if let Some(x) = row.chunks_exact(4).zip(observed.chunks_exact(4)).take(width as usize).position(|(a, b)| a != b) {
                        let at = x * 4;
                        difference = Some((offset + n * pitch + at,
                            u32::from_le_bytes(row[at..at + 4].try_into().unwrap()),
                            u32::from_le_bytes(observed[at..at + 4].try_into().unwrap())));
                        break;
                    }
                }
            }
        }
        if readback.is_some() {
            for n in 0..rows as usize {
                backing.read(n * pitch, &mut row);
                pages.write(offset + n * pitch, &row);
            }
        }
        y += rows;
    }
    #[cfg(target_arch = "x86_64")]
    if sample {
        let (offset, expected, actual) = difference.unwrap_or((usize::MAX, 0, 0));
        crate::gk208::console_sample(0, offset, expected, actual);
    }
    Ok((dev::resource_id(target.id).ok_or("the screen has no device resource")?, flush))
}

/// Show the kernel's screen as it was left, inside a transition.
pub(super) fn show() -> Result<(), i64> {
    let mut lease = Lease::take();
    let target = lease.ensure()?;
    target.upload(0..target.mode.height)?;
    target.show()?;
    PRESENTS.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// An owner without a retained frame inherits the kernel's registered screen,
/// viewed in its requested mode. Do not change that mode to the kernel's mode.
pub(super) fn show_saved() -> Result<(), i64> {
    let mut lease = Lease::take();
    let target = lease.ensure()?;
    target.upload(0..target.mode.height)?;
    target.bind(Binding { id: target.id, fence: 0, answer: 0 })?;
    PRESENTS.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// The display came back to the kernel: show its screen again and let the console redraw it.
pub(super) fn restore() -> Result<(), i64> {
    show()?;
    crate::console::give_back_display();
    Ok(())
}

/// Bind an owner's saved frame again, in the kernel screen's context.
pub(super) fn bind_saved(b: Binding) -> Result<(), i64> {
    let mut lease = Lease::take();
    lease.ensure()?.bind(b)
}

/// The context to observe retained scanout target `id` in once the context that last wrote
/// it has ended: the kernel screen's, with `id` attached to it the first time, inside the
/// observation's display transition.
pub(super) fn observation_context(id: u32) -> Result<u32, i64> {
    let mut lease = Lease::take();
    let context = lease.ensure()?.context;
    if with_core(|c| c.resources.get(&id).map(|r| r.observed_in)).flatten().ok_or(EIO)? != context {
        exec_ok(|t| dev::ctx_attach(t, context, id), context, &[id])?;
        with_core(|c| {
            if let Some(r) = c.resources.get_mut(&id) {
                r.observed_in = context;
            }
        });
    }
    Ok(context)
}

/// Whether core resource `id` is the kernel screen's target, whose backing the console
/// writes.
pub(super) fn is_target(id: u32) -> bool {
    id != 0 && RESOURCE.load(Ordering::Acquire) == u64::from(id)
}

/// MODES' kernel screen fields: its resource and its completed presents.
pub(super) fn describe() -> (u64, u64) {
    (dev::resource_id(RESOURCE.load(Ordering::Acquire) as u32).map_or(0, u64::from), PRESENTS.load(Ordering::Acquire))
}

/// Hold the target's lock for `f`: the panic path's acceptance runs it while holding the
/// locks a display user takes.
#[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
pub(super) fn with_lock(f: impl FnOnce()) {
    let Some(_target) = TARGET.try_lock() else {
        return;
    };
    f();
}
