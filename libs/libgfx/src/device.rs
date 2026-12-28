//! The process's BGL context and the static tables uploaded into it once per context
//! (docs/gui/breengel.md section 7, ruling B10).
//!
//! GPU handles are not inherited across `fork`, so a child that draws gets a context of its
//! own; the parent's handles are abandoned in the child without being destroyed there.

use alloc::vec::Vec;
use bgl::{Context, Fence};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "breenix")]
use libbreenix::process;

pub(crate) struct Device {
    pub(crate) context: Context,
    requirements: u32,
    /// Textures holding a declared table, by `Table`.
    tables: [Option<Table>; TABLES],
    /// The bytes this context uploaded from declared tables and crossing geometry, its only
    /// uploads (gpu.md section 2.4), as the core counts them.
    pub(crate) declared: u64,
}

/// A static table's texture and its glyph cell size.
#[derive(Clone, Copy)]
pub(crate) struct Table {
    pub(crate) texture: u64,
    pub(crate) cell_w: u32,
    pub(crate) cell_h: u32,
    /// The bytes its upload read.
    pub(crate) uploaded: u64,
}

pub(crate) const TABLES: usize = 6;

struct Slot {
    owner: AtomicU64,
    device: UnsafeCell<Option<Device>>,
    kept: UnsafeCell<Kept>,
}
// SAFETY: `device` and `kept` are only reached while the PID-tagged owner lock is held.
unsafe impl Sync for Slot {}

static SLOT: Slot = Slot { owner: AtomicU64::new(0), device: UnsafeCell::new(None), kept: UnsafeCell::new(Kept::new()) };

/// The draws a `Surface::batch` has made and not sent yet, all into one target. Everything
/// else the process does with its device sends them first (`with`), and so does destroying a
/// surface or texture (`settle`): a kept draw samples what its source held when it was drawn.
struct Kept {
    target: u64,
    width: u32,
    height: u32,
    /// Each draw's scissor and commands.
    segments: Vec<Vec<u32>>,
    /// What became of the draws sent, until their surface's batch asks.
    sent: Vec<Sent>,
}

struct Sent { target: u64, fence: Option<Fence>, error: Option<i64> }

/// The most draws one submission carries, far below SUBMIT's draw cap.
const KEPT_DRAWS: usize = 1024;

impl Kept {
    const fn new() -> Kept {
        Kept { target: 0, width: 0, height: 0, segments: Vec::new(), sent: Vec::new() }
    }

    /// Send the kept draws on `context`. Returns whether the core no longer runs it (`lost`).
    fn send(&mut self, context: &mut Context) -> bool {
        let segments = core::mem::take(&mut self.segments);
        if segments.is_empty() { return false; }
        let mut last = None;
        let result = crate::surface::send_batch(&segments, &mut |words| {
            context.begin(self.target, self.width, self.height);
            context.append(words);
            let sent = context.submit().inspect_err(|_| context.discard());
            crate::surface::count_submission();
            sent.map(|fence| last = Some(fence))
        });
        let at = self.sent.iter().position(|s| s.target == self.target).unwrap_or_else(|| {
            self.sent.push(Sent { target: self.target, fence: None, error: None });
            self.sent.len() - 1
        });
        let sent = &mut self.sent[at];
        sent.fence = last.or(sent.fence);
        sent.error = sent.error.or(result.err());
        result.is_err_and(lost)
    }
}

/// Whether `error` says that the context is of no more use: it is gone (ESTALE), or what it did
/// failed on the device (EIO).
pub(crate) fn lost(error: i64) -> bool {
    use libbreenix::gpu::abi::errno::{EIO, ESTALE};
    error == -ESTALE || error == -EIO
}

/// The contexts this process has lost and replaced.
static LOSSES: AtomicU64 = AtomicU64::new(0);
pub(crate) fn losses() -> u64 { LOSSES.load(Ordering::Relaxed) }

/// Let go of the slot's lost context; the next use of the device makes a new one.
fn give_up(slot: &mut Option<Device>) {
    if slot.take().is_some() { LOSSES.fetch_add(1, Ordering::Relaxed); }
}

/// Wait for `fence` of this process's context. When the context is lost with it, or was
/// replaced since, that is ESTALE, and the next draw is made in a new one.
pub(crate) fn wait(fence: Fence) -> Result<(), i64> {
    use libbreenix::gpu::abi::errno::{EINVAL, ESTALE};
    let error = match fence.wait(u64::MAX) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    let (_held, slot, _) = hold()?;
    let here = slot.as_ref().is_some_and(|device| device.context.handle() == fence.context());
    if here && lost(error) { give_up(slot); }
    Err(if !here && error == -EINVAL { -ESTALE } else { error })
}

/// When a use of the device sends the kept draws first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    /// Before it: it may change or destroy what they sample.
    AfterKept,
    /// Only if they draw into another target: it adds to this one's.
    With(u64),
    /// Not at all: it neither draws nor changes a resource they name.
    Aside,
}

/// The calling process's id, or 0 when it cannot be read.
pub(crate) fn pid() -> u64 {
    #[cfg(target_os = "breenix")]
    { process::getpid().map(|p| p.raw()).unwrap_or(0) }
    #[cfg(not(target_os = "breenix"))]
    { unsafe extern "C" { fn getpid() -> i32; } unsafe { getpid() as u64 } }
}

/// Run `f` with this process's device, creating its context on first use (or first use
/// after `fork`). A context that the core no longer runs (`lost`) is replaced on the next call.
pub(crate) fn with<R>(f: impl FnOnce(&mut Device) -> Result<R, i64>) -> Result<R, i64> {
    with_requirements(None, f)
}

pub(crate) fn with_requirements<R>(requirements: Option<u32>,
    f: impl FnOnce(&mut Device) -> Result<R, i64>,
) -> Result<R, i64> {
    run(requirements, Order::AfterKept, |device, _| f(device))
}

/// As `with`, leaving a batch's kept draws kept: for an `f` that only reads the device, or
/// makes a resource no kept draw names.
pub(crate) fn aside<R>(f: impl FnOnce(&mut Device) -> Result<R, i64>) -> Result<R, i64> {
    run(None, Order::Aside, |device, _| f(device))
}

struct Held<'a>(&'a AtomicU64, u64);
impl Drop for Held<'_> {
    fn drop(&mut self) { self.0.store(self.1 << 1, Ordering::Release); }
}

/// Lock this process's slot, as empty as a new one when a fork copied it.
fn hold<'a>() -> Result<(Held<'a>, &'a mut Option<Device>, &'a mut Kept), i64> {
    let me = pid();
    if me == 0 { return Err(-libbreenix::gpu::abi::errno::EIO); }
    let inherited = acquire(&SLOT.owner, me);
    let held = Held(&SLOT.owner, me);
    // A fork may snapshot the slot mid-mutation while another thread owns it. Abandon
    // those bytes without even reading or dropping the inherited Option's discriminant.
    if inherited {
        // SAFETY: the PID-tagged lock is held.
        unsafe { SLOT.device.get().write(None); SLOT.kept.get().write(Kept::new()); }
    }
    // SAFETY: the PID-tagged lock is held until `held` drops, after the caller's last use.
    Ok((held, unsafe { &mut *SLOT.device.get() }, unsafe { &mut *SLOT.kept.get() }))
}

fn run<R>(requirements: Option<u32>, order: Order,
    f: impl FnOnce(&mut Device, &mut Kept) -> Result<R, i64>,
) -> Result<R, i64> {
    let (_held, slot, kept) = hold()?;
    let make = |slot: &mut Option<Device>| -> Result<(), i64> {
        if slot.is_none() {
            let requirements = requirements.unwrap_or(0);
            *slot = Some(Device { context: Context::for_pipelines(requirements)?, requirements,
                tables: [None; TABLES], declared: 0 });
        }
        Ok(())
    };
    make(slot)?;
    let first = match order {
        Order::AfterKept => true,
        Order::With(target) => kept.target != target,
        Order::Aside => false,
    };
    if first && slot.as_mut().is_some_and(|device| kept.send(&mut device.context)) {
        give_up(slot);
        make(slot)?;
    }
    let device = slot.as_mut().expect("device made above");
    if requirements.is_some_and(|r| r != device.requirements) {
        return Err(-libbreenix::gpu::abi::errno::EINVAL);
    }
    let result = f(device, kept);
    if result.as_ref().err().is_some_and(|&error| lost(error)) { give_up(slot); }
    result
}

/// Keep one draw into `target`, under the scissor `clip`, for the batch open on it.
pub(crate) fn keep(target: u64, width: u32, height: u32, clip: [i32; 4],
    draw: impl FnOnce(&mut Context),
) -> Result<(), i64> {
    run(None, Order::With(target), |device, kept| {
        let context = &mut device.context;
        context.begin(target, width, height);
        let start = context.commands().len();
        // The whole target's scissor too, so that each kept draw sets its own clip.
        context.set_clip(clip);
        draw(context);
        (kept.target, kept.width, kept.height) = (target, width, height);
        kept.segments.push(context.commands()[start..].to_vec());
        context.discard();
        if kept.segments.len() >= KEPT_DRAWS && kept.send(context) {
            return Err(-libbreenix::gpu::abi::errno::ESTALE);
        }
        Ok(())
    })
}

/// Send what the batch open on `target` kept: the fence of its last submission, and the first
/// error of any of them.
pub(crate) fn finish(target: u64) -> (Option<Fence>, Option<i64>) {
    let sent = run(None, Order::AfterKept, |_, kept| {
        Ok(kept.sent.iter().position(|s| s.target == target).map(|at| kept.sent.swap_remove(at)))
    });
    match sent {
        Ok(sent) => sent.map_or((None, None), |s| (s.fence, s.error)),
        Err(e) => (None, Some(e)),
    }
}

/// Send any kept draws: the caller is about to destroy a resource they may sample.
pub(crate) fn settle() {
    let Ok((_held, slot, kept)) = hold() else { return };
    if slot.as_mut().is_some_and(|device| kept.send(&mut device.context)) { give_up(slot); }
}

impl Drop for Device {
    fn drop(&mut self) {
        for table in self.tables.iter_mut().filter_map(Option::take) {
            let _ = libbreenix::gpu::resource_destroy(table.texture);
        }
    }
}

impl Device {
    /// The texture of table `index`, made by `make` (which uploads it) the first time.
    pub(crate) fn table(
        &mut self,
        index: usize,
        make: impl FnOnce(&Context) -> Result<Table, i64>,
    ) -> Result<Table, i64> {
        if let Some(t) = self.tables[index] {
            return Ok(t);
        }
        let t = make(&self.context)?;
        self.tables[index] = Some(t);
        self.declared += t.uploaded;
        Ok(t)
    }
}

/// Keep the process id even while unlocked, so a child discards inherited state
/// before touching it. A lock owned by a different process cannot have a live owner here.
/// Returns whether the state was inherited from another process. Release by storing
/// `pid << 1`.
pub(crate) fn acquire(owner: &AtomicU64, pid: u64) -> bool {
    let mut seen = owner.load(Ordering::Relaxed);
    loop {
        let inherited = seen >> 1 != 0 && seen >> 1 != pid;
        if seen & 1 == 0 || inherited {
            match owner.compare_exchange_weak(seen, pid << 1 | 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return inherited,
                Err(next) => seen = next,
            }
        } else {
            // The holder can be asleep in a GPU syscall, or preempted on this
            // CPU. Let it resume instead of spending our timeslice spinning.
            let _ = libbreenix::process::yield_now();
            seen = owner.load(Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn fork_child_does_not_wait_for_the_parent_lock_owner() {
        unsafe extern "C" {
            fn getpid() -> i32;
            fn fork() -> i32;
            fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
            fn alarm(seconds: u32) -> u32;
            fn _exit(status: i32) -> !;
        }
        let parent = unsafe { getpid() } as u64;
        let owner = AtomicU64::new(parent << 1 | 1);
        let child = unsafe { fork() };
        assert!(child >= 0);
        if child == 0 {
            unsafe { alarm(2); }
            let inherited = acquire(&owner, unsafe { getpid() } as u64);
            unsafe { _exit(if inherited { 0 } else { 1 }); }
        }
        let mut status = -1;
        assert_eq!(unsafe { waitpid(child, &mut status, 0) }, child);
        assert_eq!(status, 0, "child failed or timed out on an inherited lock");
        assert_eq!(owner.load(Ordering::Relaxed), parent << 1 | 1);
    }
    #[test]
    fn child_takes_over_a_locked_parent_slot_before_accessing_device() {
        let owner = AtomicU64::new(41 << 1 | 1);
        assert!(acquire(&owner, 42));
        assert_eq!(owner.load(Ordering::Relaxed), 42 << 1 | 1);
        owner.store(42 << 1, Ordering::Release);
        assert!(!acquire(&owner, 42));
        owner.store(42 << 1, Ordering::Release);
        assert!(acquire(&owner, 43));
    }
}

/// End this process's renderer lifetime after its surfaces and caches are dropped.
pub(crate) fn retire() {
    let me = pid();
    let inherited = acquire(&SLOT.owner, me);
    // SAFETY: the PID-tagged slot lock is held.
    unsafe {
        if inherited { SLOT.device.get().write(None); SLOT.kept.get().write(Kept::new()); }
        drop((&mut *SLOT.device.get()).take());
        *SLOT.kept.get() = Kept::new();
    }
    SLOT.owner.store(me << 1, Ordering::Release);
}
